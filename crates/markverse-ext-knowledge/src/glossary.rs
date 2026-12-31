//! Glossary domain model, multi-tier resolution, Markdown definition codecs,
//! and bounded auto-matching for term capsules.

use crate::fs_guard;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static GLOSSARY_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

pub const TERM_URI_PREFIX: &str = "term:";
pub const MAX_GLOSSARY_TERMS: usize = 2000;
pub const MAX_GLOSSARY_FILE_BYTES: usize = 512 * 1024;
pub const MAX_AUTO_MATCHES_PER_BLOCK: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TermScope {
    Inline,
    Document,
    Workspace,
    Global,
}

impl TermScope {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Inline => "行内定义",
            Self::Document => "本文档",
            Self::Workspace => "工作区术语库",
            Self::Global => "全局术语库",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TermEntry {
    /// Optional slug ID (e.g. `pe`, `ext-atr`) from `:::term{id="..." title="..."}` blocks.
    pub id: Option<String>,
    pub term: String,
    pub definition: String,
    pub scope: TermScope,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TermHref {
    /// `[GPUI](term:Zed 的 GPU 加速框架)` — self-contained inline explanation.
    InlineDef(String),
    /// `[GPUI](term:)` — look up in document -> workspace -> global glossary.
    Lookup,
}

/// Parse a Markdown link href to determine if it represents a term capsule.
pub fn parse_term_href(href: &str) -> Option<TermHref> {
    let trimmed = href.trim();
    let rest = trimmed
        .strip_prefix(TERM_URI_PREFIX)
        .or_else(|| trimmed.strip_prefix("TERM:"))?;
    let decoded = percent_decode(rest.trim());
    let cleaned = decoded.trim();
    if cleaned.is_empty() {
        Some(TermHref::Lookup)
    } else {
        Some(TermHref::InlineDef(cleaned.to_owned()))
    }
}

/// Format a `term:` link href for Markdown insertion.
/// Uses percent-encoding only for whitespace/parentheses/angle brackets so
/// standard Markdown parsers (`pulldown-cmark` / GitHub) always parse it cleanly.
pub fn format_term_href(inline_def: Option<&str>) -> String {
    match inline_def.map(str::trim).filter(|s| !s.is_empty()) {
        None => TERM_URI_PREFIX.to_owned(),
        Some(def) => {
            let mut out = String::from(TERM_URI_PREFIX);
            for ch in def.chars() {
                match ch {
                    ' ' => out.push_str("%20"),
                    '\t' | '\n' | '\r' => out.push_str("%20"),
                    '(' => out.push_str("%28"),
                    ')' => out.push_str("%29"),
                    '<' => out.push_str("%3C"),
                    '>' => out.push_str("%3E"),
                    '\\' => out.push_str("%5C"),
                    '%' => out.push_str("%25"),
                    _ => out.push(ch),
                }
            }
            out
        }
    }
}

fn percent_decode(input: &str) -> Cow<'_, str> {
    let bytes = input.as_bytes();
    if !bytes.contains(&b'%') {
        return Cow::Borrowed(input);
    }
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((h << 4) | l);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    match String::from_utf8(out) {
        Ok(s) => Cow::Owned(s),
        Err(_) => Cow::Borrowed(input),
    }
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn canonical_key(term: &str) -> String {
    term.trim().to_lowercase()
}

/// Parse glossary entries from Markdown text.
///
/// Supported formats (ignoring fenced code blocks):
/// 1. Blog directive blocks: `:::term{id="pe" title="PE（市盈率）"}\n...\n:::`
/// 2. Markdown Extra abbreviation syntax: `*[Term]: Short explanation`
/// 3. Bullet list syntax: `- **Term**: Short explanation` or `- **Term**：Short explanation`
pub fn parse_glossary_markdown(source: &str, scope: TermScope) -> Vec<TermEntry> {
    let source = fs_guard::strip_utf8_bom_str(source);
    let mut out = Vec::new();
    let mut in_fence = false;
    let mut fence_char = b'`';
    let mut fence_len = 0usize;
    let mut active_block: Option<(String, String, Vec<String>)> = None;

    for raw_line in source.lines() {
        let trimmed = raw_line.trim();
        let bytes = trimmed.as_bytes();
        if !in_fence {
            if let Some((fc, fl)) = detect_fence_open(bytes) {
                in_fence = true;
                fence_char = fc;
                fence_len = fl;
                continue;
            }
        } else {
            if is_fence_close(bytes, fence_char, fence_len) {
                in_fence = false;
            }
            continue;
        }

        if let Some((id, title, mut body_lines)) = active_block.take() {
            if trimmed == ":::" {
                let def = body_lines.join("\n").trim().to_owned();
                if !def.is_empty() && out.len() < MAX_GLOSSARY_TERMS {
                    out.push(TermEntry {
                        id: Some(id),
                        term: title,
                        definition: def,
                        scope,
                    });
                }
            } else {
                body_lines.push(raw_line.trim_end().to_owned());
                active_block = Some((id, title, body_lines));
            }
            continue;
        }

        if let Some((id, title)) = parse_term_directive_open(trimmed) {
            active_block = Some((id, title, Vec::new()));
            continue;
        }

        if let Some((term, def)) =
            parse_abbr_line(trimmed).or_else(|| parse_bullet_term_line(trimmed))
        {
            if out.len() >= MAX_GLOSSARY_TERMS {
                break;
            }
            out.push(TermEntry {
                id: None,
                term,
                definition: def,
                scope,
            });
        }
    }
    out
}

fn parse_term_directive_open(line: &str) -> Option<(String, String)> {
    let inner = line.strip_prefix(":::term{")?.strip_suffix('}')?;
    let id = extract_quoted_attr(inner, "id")?;
    let title = extract_quoted_attr(inner, "title").unwrap_or_else(|| id.clone());
    if id.is_empty() || title.is_empty() {
        return None;
    }
    Some((id, title))
}

fn extract_quoted_attr(attrs: &str, key: &str) -> Option<String> {
    let needle = format!("{key}=\"");
    let bytes = attrs.as_bytes();
    let mut search_from = 0usize;
    while let Some(rel) = attrs[search_from..].find(&needle) {
        let match_pos = search_from + rel;
        let boundary_ok = match_pos == 0 || bytes[match_pos - 1].is_ascii_whitespace();
        let value_start = match_pos + needle.len();
        if boundary_ok {
            let rest = &attrs[value_start..];
            let end = rest.find('"')?;
            return Some(rest[..end].trim().to_owned());
        }
        search_from = value_start;
    }
    None
}

fn detect_fence_open(bytes: &[u8]) -> Option<(u8, usize)> {
    let first = *bytes.first()?;
    if first != b'`' && first != b'~' {
        return None;
    }
    let count = bytes.iter().take_while(|&&b| b == first).count();
    if count < 3 {
        return None;
    }
    // CommonMark §4.5: backtick fence info strings may not contain backticks (prevents
    // inline triple-backtick code spans like ```` ```code``` ```` from opening a fence).
    if first == b'`' && bytes[count..].contains(&b'`') {
        return None;
    }
    Some((first, count))
}

fn is_fence_close(bytes: &[u8], fence_char: u8, min_len: usize) -> bool {
    let count = bytes.iter().take_while(|&&b| b == fence_char).count();
    count >= min_len && bytes[count..].iter().all(|b| b.is_ascii_whitespace())
}

pub fn parse_abbr_line(line: &str) -> Option<(String, String)> {
    let rest = line.strip_prefix("*[")?;
    let end = rest.find("]:")?;
    let term = rest[..end].trim();
    let def = rest[end + 2..].trim();
    if term.is_empty() || def.is_empty() {
        return None;
    }
    Some((term.to_owned(), def.to_owned()))
}

fn parse_bullet_term_line(line: &str) -> Option<(String, String)> {
    let rest = line
        .strip_prefix("- **")
        .or_else(|| line.strip_prefix("* **"))?;
    let end = rest.find("**")?;
    let term = rest[..end].trim();
    let after = rest[end + 2..].trim_start();
    let def = after
        .strip_prefix(':')
        .or_else(|| after.strip_prefix('：'))?
        .trim();
    if term.is_empty() || def.is_empty() {
        return None;
    }
    Some((term.to_owned(), def.to_owned()))
}

/// Workspace glossary file path (`<workspace>/.markverse/glossary.md`).
pub fn workspace_glossary_path(workspace_root: &Path) -> PathBuf {
    workspace_root.join(".markverse").join("glossary.md")
}

/// Collect candidate `.markverse/glossary.md` paths in lookup priority order
/// (closest document directory upward to `workspace_root`), mirroring
/// `chart_store::candidate_charts_dirs`.
///
/// - When `doc_path` lives inside `workspace_root`, walks upward from `doc_parent`
///   to `workspace_root` (up to 8 levels) so subfolder glossaries take precedence
///   while inheriting parent workspace terms.
/// - When `doc_path` is standalone or outside `workspace_root` (e.g. opened directly
///   from the OS file manager while an unrelated sidebar folder is open), resolves
///   strictly to `<doc_parent>/.markverse/glossary.md` so it neither misses its own
///   glossary nor leaks terms from an unrelated workspace.
/// - When `doc_path` is `None` (unsaved scratch tab), falls back to
///   `<workspace_root>/.markverse/glossary.md`.
pub fn candidate_glossary_paths(
    doc_path: Option<&Path>,
    workspace_root: Option<&Path>,
) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let mut seen = HashSet::new();
    let mut push_unique = |path: PathBuf| {
        if seen.insert(path.clone()) {
            paths.push(path);
        }
    };

    let doc_in_ws = match (doc_path, workspace_root) {
        (Some(doc), Some(ws)) => doc.strip_prefix(ws).is_ok(),
        _ => false,
    };

    if let Some(doc) = doc_path {
        let initial = doc
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let mut cur = Some(initial);
        for _ in 0..8 {
            let Some(p) = cur else { break };
            if p.as_os_str().is_empty() {
                break;
            }
            push_unique(workspace_glossary_path(p));
            if !doc_in_ws {
                break;
            }
            if let Some(ws) = workspace_root
                && p == ws
            {
                break;
            }
            cur = p.parent().filter(|parent| !parent.as_os_str().is_empty());
        }
    }
    if let Some(ws) = workspace_root
        && (doc_path.is_none() || doc_in_ws)
    {
        push_unique(workspace_glossary_path(ws));
    }
    paths
}

/// Resolve the target `.markverse/glossary.md` path for creating/updating a
/// `TermScope::Workspace` term for the active document.
///
/// - Inside `workspace_root`: prefers the nearest existing glossary file along
///   `doc_parent..=workspace_root` (so editing a subfolder glossary updates it
///   in-place), otherwise targets `<workspace_root>/.markverse/glossary.md`.
/// - Standalone / outside `workspace_root`: targets `<doc_parent>/.markverse/glossary.md`.
/// - Unsaved document (`doc_path = None`): targets `<workspace_root>/.markverse/glossary.md`.
pub fn glossary_path_for_doc(
    doc_path: Option<&Path>,
    workspace_root: Option<&Path>,
) -> Option<PathBuf> {
    let candidates = candidate_glossary_paths(doc_path, workspace_root);
    if candidates.is_empty() {
        return None;
    }
    if let Some(existing) = candidates.iter().find(|p| p.is_file()) {
        return Some(existing.clone());
    }
    if let (Some(doc), Some(ws)) = (doc_path, workspace_root)
        && doc.strip_prefix(ws).is_ok()
    {
        return Some(workspace_glossary_path(ws));
    }
    candidates.into_iter().next()
}

/// Load a glossary Markdown file safely with symlink and size guards.
pub fn load_glossary_file(path: &Path, scope: TermScope) -> Vec<TermEntry> {
    if fs_guard::reject_managed_symlinks(path).is_err() {
        return Vec::new();
    }
    let Ok(meta) = fs::symlink_metadata(path) else {
        return Vec::new();
    };
    if meta.file_type().is_symlink() || meta.len() as usize > MAX_GLOSSARY_FILE_BYTES {
        return Vec::new();
    }
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    parse_glossary_markdown(&text, scope)
}

/// Load and concatenate glossary entries across candidate paths in priority order.
pub fn load_glossary_files(paths: &[PathBuf], scope: TermScope) -> Vec<TermEntry> {
    let mut out = Vec::new();
    for path in paths {
        out.extend(load_glossary_file(path, scope));
    }
    out
}

fn is_valid_glossary_term(term: &str) -> bool {
    !term.is_empty() && !term.chars().any(char::is_control) && !term.contains("]:")
}

/// Upsert a glossary entry in a Markdown source string while preserving
/// existing content, fenced code blocks, `:::term{...}` blocks, and line-ending style.
pub fn upsert_term_in_markdown(source: &str, term: &str, definition: &str) -> String {
    let source = fs_guard::strip_utf8_bom_str(source);
    let clean_term = term.trim();
    let clean_def = definition
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if !is_valid_glossary_term(clean_term) || clean_def.is_empty() {
        return source.to_owned();
    }
    let eol = if source.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let target_key = canonical_key(clean_term);
    let formatted_line = format!("*[{clean_term}]: {clean_def}");

    let mut lines: Vec<String> = source
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l).to_owned())
        .collect();
    let had_trailing_newline = source.ends_with('\n');
    if had_trailing_newline && lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }

    let mut replaced = false;
    let mut in_fence = false;
    let mut fence_char = b'`';
    let mut fence_len = 0usize;
    let mut i = 0usize;

    while i < lines.len() {
        let trimmed = lines[i].trim();
        let bytes = trimmed.as_bytes();
        if !in_fence {
            if let Some((fc, fl)) = detect_fence_open(bytes) {
                in_fence = true;
                fence_char = fc;
                fence_len = fl;
                i += 1;
                continue;
            }
        } else {
            if is_fence_close(bytes, fence_char, fence_len) {
                in_fence = false;
            }
            i += 1;
            continue;
        }

        if let Some((id, title)) = parse_term_directive_open(trimmed)
            && let Some(close_rel) = lines[i + 1..].iter().position(|l| l.trim() == ":::")
        {
            let close_idx = i + 1 + close_rel;
            if canonical_key(&id) == target_key || canonical_key(&title) == target_key {
                let safe_title = clean_term.replace('"', "'");
                let replacement = vec![
                    format!(":::term{{id=\"{id}\" title=\"{safe_title}\"}}"),
                    clean_def.clone(),
                    ":::".to_owned(),
                ];
                lines.splice(i..=close_idx, replacement);
                replaced = true;
                break;
            }
            i = close_idx + 1;
            continue;
        }

        if let Some((existing_term, _)) =
            parse_abbr_line(trimmed).or_else(|| parse_bullet_term_line(trimmed))
            && canonical_key(&existing_term) == target_key
        {
            lines[i] = formatted_line.clone();
            replaced = true;
            break;
        }
        i += 1;
    }

    if !replaced {
        if lines.is_empty() || (lines.len() == 1 && lines[0].is_empty()) {
            lines = vec![formatted_line];
        } else {
            let last_is_abbr = lines
                .last()
                .is_some_and(|l| parse_abbr_line(l.trim()).is_some());
            if !last_is_abbr && !lines.last().is_some_and(|l| l.trim().is_empty()) {
                lines.push(String::new());
            }
            lines.push(formatted_line);
        }
    }

    let mut out = lines.join(eol);
    if had_trailing_newline || source.is_empty() {
        out.push_str(eol);
    }
    out
}

/// Remove a term definition (`:::term{...}`, `*[Term]: ...`, or `- **Term**: ...`)
/// from Markdown source while strictly skipping fenced code blocks.
pub fn remove_term_from_markdown(source: &str, term: &str) -> String {
    let source = fs_guard::strip_utf8_bom_str(source);
    let target_key = canonical_key(term);
    if target_key.is_empty() {
        return source.to_owned();
    }
    let eol = if source.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let had_trailing_newline = source.ends_with('\n');
    let lines: Vec<String> = source
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l).to_owned())
        .collect();
    let effective_len = if had_trailing_newline && lines.last().is_some_and(String::is_empty) {
        lines.len().saturating_sub(1)
    } else {
        lines.len()
    };

    let mut out_lines: Vec<String> = Vec::with_capacity(effective_len);
    let mut in_fence = false;
    let mut fence_char = b'`';
    let mut fence_len = 0usize;
    let mut i = 0usize;

    while i < effective_len {
        let trimmed = lines[i].trim();
        let bytes = trimmed.as_bytes();
        if !in_fence {
            if let Some((fc, fl)) = detect_fence_open(bytes) {
                in_fence = true;
                fence_char = fc;
                fence_len = fl;
                out_lines.push(lines[i].clone());
                i += 1;
                continue;
            }
        } else {
            if is_fence_close(bytes, fence_char, fence_len) {
                in_fence = false;
            }
            out_lines.push(lines[i].clone());
            i += 1;
            continue;
        }

        if let Some((id, title)) = parse_term_directive_open(trimmed)
            && let Some(close_rel) = lines[i + 1..effective_len]
                .iter()
                .position(|l| l.trim() == ":::")
        {
            let close_idx = i + 1 + close_rel;
            if canonical_key(&id) == target_key || canonical_key(&title) == target_key {
                i = close_idx + 1;
                if i < effective_len && lines[i].trim().is_empty() {
                    i += 1;
                }
                continue;
            }
            // Non-matching `:::term{...}` block: copy verbatim so nested bullet lines inside
            // unrelated definitions are never accidentally deleted.
            out_lines.extend(lines[i..=close_idx].iter().cloned());
            i = close_idx + 1;
            continue;
        }

        if let Some((existing_term, _)) =
            parse_abbr_line(trimmed).or_else(|| parse_bullet_term_line(trimmed))
            && canonical_key(&existing_term) == target_key
        {
            i += 1;
            continue;
        }

        out_lines.push(lines[i].clone());
        i += 1;
    }

    let mut out = out_lines.join(eol);
    if had_trailing_newline && !out.is_empty() {
        out.push_str(eol);
    }
    out
}

fn atomic_write_glossary(path: &Path, content: &str) -> Result<(), String> {
    fs_guard::reject_managed_symlinks(path)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create glossary dir failed: {e}"))?;
        fs_guard::reject_managed_symlinks(path)?;
    }
    if let Ok(meta) = fs::symlink_metadata(path)
        && meta.file_type().is_symlink()
    {
        return Err("refusing to write through symlinked glossary file".to_owned());
    }
    let pid = std::process::id();
    let seq = GLOSSARY_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(
        ".{}.tmp.{}.{}.{}",
        path.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "glossary.md".to_owned()),
        pid,
        fs_guard::now_ms(),
        seq
    );
    let tmp = path.with_file_name(tmp_name);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|e| format!("create temp glossary failed: {e}"))?;
    if let Err(e) = file
        .write_all(content.as_bytes())
        .and_then(|_| file.sync_all())
    {
        drop(file);
        let _ = fs::remove_file(&tmp);
        return Err(format!("write temp glossary failed: {e}"));
    }
    drop(file);
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("commit glossary file failed: {e}")
    })
}

/// Persist an upserted custom term into a standalone glossary file (`.markverse/glossary.md` or global).
pub fn save_term_to_file(path: &Path, term: &str, definition: &str) -> Result<(), String> {
    let clean_term = term.trim();
    if !is_valid_glossary_term(clean_term) {
        return Err("术语名称不能为空，且不能包含换行、控制字符或 `]:`".to_owned());
    }
    if definition.trim().is_empty() {
        return Err("术语解释不能为空".to_owned());
    }
    fs_guard::reject_managed_symlinks(path)?;
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err("refusing to write through symlinked glossary file".to_owned());
        }
        if meta.len() as usize > MAX_GLOSSARY_FILE_BYTES {
            return Err("glossary file exceeds size limit".to_owned());
        }
    }
    let existing = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == ErrorKind::NotFound => String::new(),
        Err(err) => return Err(format!("read existing glossary failed: {err}")),
    };
    let updated = upsert_term_in_markdown(&existing, clean_term, definition);
    atomic_write_glossary(path, &updated)
}

/// Remove a custom term from a standalone glossary file.
pub fn delete_term_from_file(path: &Path, term: &str) -> Result<(), String> {
    fs_guard::reject_managed_symlinks(path)?;
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err("refusing to modify symlinked glossary file".to_owned());
            }
            if meta.len() as usize > MAX_GLOSSARY_FILE_BYTES {
                return Err("glossary file exceeds size limit".to_owned());
            }
        }
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(format!("stat glossary failed: {err}")),
    }
    let existing = fs::read_to_string(path).map_err(|e| format!("read glossary failed: {e}"))?;
    let updated = remove_term_from_markdown(&existing, term);
    if updated == existing {
        return Ok(());
    }
    atomic_write_glossary(path, &updated)
}

fn scope_priority(scope: TermScope) -> u8 {
    match scope {
        TermScope::Document => 3,
        TermScope::Workspace => 2,
        TermScope::Global => 1,
        TermScope::Inline => 0,
    }
}

/// Merged, bounded glossary index supporting priority lookup (`Document > Workspace > Global`)
/// and first-character bucketed, longest-first auto-matching without hot-path deep clones.
#[derive(Clone, Debug, Default)]
pub struct GlossaryIndex {
    /// All entries stored once, sorted longest-term-first for deterministic auto-matching.
    ordered: Vec<TermEntry>,
    /// Canonical term key -> index in `ordered`.
    entries: HashMap<String, usize>,
    /// Secondary lookup map from slug `id` (e.g. `ext-atr`, `pe`) -> index in `ordered`.
    by_id: HashMap<String, usize>,
    /// First-char index (`term.chars().next()`) -> indices in `ordered` (preserving longest-first order).
    first_char_buckets: HashMap<char, Vec<usize>>,
    /// 128-bit bitmask of ASCII leading characters present in `first_char_buckets` (O(1) fast reject).
    ascii_first_mask: u128,
    /// Whether any entry in `first_char_buckets` starts with a non-ASCII character.
    has_non_ascii_first: bool,
    /// Maximum UTF-8 byte length of any term in `ordered`.
    max_term_len: usize,
}

impl PartialEq for GlossaryIndex {
    fn eq(&self, other: &Self) -> bool {
        self.ordered == other.ordered
    }
}

impl Eq for GlossaryIndex {}

impl GlossaryIndex {
    /// Build a merged index with priority: `doc_entries > workspace_entries > global_entries`.
    /// Highest-priority tiers are inserted first so global entries can never crowd out document entries.
    pub fn build(
        doc_entries: Vec<TermEntry>,
        workspace_entries: Vec<TermEntry>,
        global_entries: Vec<TermEntry>,
    ) -> Self {
        let mut dedup: HashMap<String, TermEntry> = HashMap::new();
        for batch in [doc_entries, workspace_entries, global_entries] {
            for entry in batch {
                let key = canonical_key(&entry.term);
                if key.is_empty() || dedup.contains_key(&key) {
                    continue;
                }
                if dedup.len() >= MAX_GLOSSARY_TERMS {
                    break;
                }
                dedup.insert(key, entry);
            }
        }
        let mut ordered: Vec<TermEntry> = dedup.into_values().collect();
        ordered.sort_by(|a, b| {
            b.term
                .len()
                .cmp(&a.term.len())
                .then_with(|| a.term.cmp(&b.term))
        });

        let mut entries = HashMap::with_capacity(ordered.len());
        let mut by_id: HashMap<String, usize> = HashMap::new();
        let mut first_char_buckets: HashMap<char, Vec<usize>> = HashMap::new();
        let mut ascii_first_mask: u128 = 0;
        let mut has_non_ascii_first = false;
        let mut max_term_len = 0usize;

        for (idx, entry) in ordered.iter().enumerate() {
            let key = canonical_key(&entry.term);
            entries.insert(key, idx);
            if let Some(ref id) = entry.id {
                let id_key = canonical_key(id);
                if !id_key.is_empty() {
                    by_id
                        .entry(id_key)
                        .and_modify(|existing_idx| {
                            if scope_priority(entry.scope)
                                > scope_priority(ordered[*existing_idx].scope)
                            {
                                *existing_idx = idx;
                            }
                        })
                        .or_insert(idx);
                }
            }
            if let Some(first_ch) = entry.term.chars().next() {
                if first_ch.is_ascii() {
                    ascii_first_mask |= 1u128 << (first_ch as u32);
                } else {
                    has_non_ascii_first = true;
                }
                first_char_buckets.entry(first_ch).or_default().push(idx);
            }
            max_term_len = max_term_len.max(entry.term.len());
        }

        Self {
            ordered,
            entries,
            by_id,
            first_char_buckets,
            ascii_first_mask,
            has_non_ascii_first,
            max_term_len,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.ordered.is_empty()
    }

    pub fn len(&self) -> usize {
        self.ordered.len()
    }

    pub fn max_term_len(&self) -> usize {
        self.max_term_len
    }

    pub fn all_entries(&self) -> &[TermEntry] {
        &self.ordered
    }

    pub fn lookup(&self, term_or_id: &str) -> Option<&TermEntry> {
        let k = canonical_key(term_or_id);
        let direct = self.entries.get(&k).map(|&i| &self.ordered[i]);
        let via_id = self.by_id.get(&k).map(|&i| &self.ordered[i]);
        match (direct, via_id) {
            (Some(a), Some(b)) => {
                if scope_priority(b.scope) > scope_priority(a.scope) {
                    Some(b)
                } else {
                    Some(a)
                }
            }
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    /// Zero-allocation check used on render hot paths to determine whether an explicit
    /// `[label](term:...)` link resolves to a known definition or inline explanation.
    pub fn is_explicit_resolved(&self, label: &str, href: &str) -> bool {
        let trimmed = href.trim();
        let Some(rest) = trimmed
            .strip_prefix(TERM_URI_PREFIX)
            .or_else(|| trimmed.strip_prefix("TERM:"))
        else {
            return false;
        };
        let decoded = percent_decode(rest.trim());
        let cleaned = decoded.trim();
        if cleaned.is_empty() {
            return self.lookup(label).is_some();
        }
        if self.lookup(cleaned).is_some() {
            return true;
        }
        if is_slug_like(cleaned) {
            return self.lookup(label).is_some();
        }
        true
    }

    /// Resolve an explicit `[label](term:...)` capsule.
    ///
    /// Supports both:
    /// - Slug reference `[PE](term:pe)` / `[EXT_ATR](term:ext-atr)` -> looks up by slug ID first, then label
    /// - Empty reference `[GPUI](term:)` -> looks up by label
    /// - Self-contained inline explanation `[ACL](term:防腐层，隔离外部数据)` -> inline scope
    pub fn resolve_explicit(&self, label: &str, href: &str) -> Option<ResolvedTerm> {
        let parsed = parse_term_href(href)?;
        match parsed {
            TermHref::InlineDef(val) => {
                if let Some(entry) = self.lookup(&val) {
                    return Some(ResolvedTerm {
                        term: entry.term.clone(),
                        definition: Some(entry.definition.clone()),
                        scope: entry.scope,
                        explicit: true,
                    });
                }
                if is_slug_like(&val) {
                    if let Some(entry) = self.lookup(label) {
                        return Some(ResolvedTerm {
                            term: entry.term.clone(),
                            definition: Some(entry.definition.clone()),
                            scope: entry.scope,
                            explicit: true,
                        });
                    }
                    return Some(ResolvedTerm {
                        term: label.trim().to_owned(),
                        definition: None,
                        scope: TermScope::Workspace,
                        explicit: true,
                    });
                }
                Some(ResolvedTerm {
                    term: label.trim().to_owned(),
                    definition: Some(val),
                    scope: TermScope::Inline,
                    explicit: true,
                })
            }
            TermHref::Lookup => {
                if let Some(entry) = self.lookup(label) {
                    Some(ResolvedTerm {
                        term: entry.term.clone(),
                        definition: Some(entry.definition.clone()),
                        scope: entry.scope,
                        explicit: true,
                    })
                } else {
                    Some(ResolvedTerm {
                        term: label.trim().to_owned(),
                        definition: None,
                        scope: TermScope::Document,
                        explicit: true,
                    })
                }
            }
        }
    }
}

fn is_slug_like(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedTerm {
    pub term: String,
    pub definition: Option<String>,
    pub scope: TermScope,
    pub explicit: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutoTermMatch {
    pub byte_range: Range<usize>,
    pub entry: TermEntry,
}

fn is_ascii_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn has_valid_boundaries(text: &str, start: usize, end: usize) -> bool {
    let bytes = text.as_bytes();
    let first_ascii = bytes.get(start).is_some_and(|&b| is_ascii_word_byte(b));
    let last_ascii = end > start && bytes.get(end - 1).is_some_and(|&b| is_ascii_word_byte(b));
    if first_ascii && start > 0 && is_ascii_word_byte(bytes[start - 1]) {
        return false;
    }
    if last_ascii && end < bytes.len() && is_ascii_word_byte(bytes[end]) {
        return false;
    }
    true
}

/// Zero-clone, zero-temp-alloc linear left-to-right greedy longest-at-position matcher
/// returning `(byte_range, entry_idx)` strictly sorted by `byte_range.start`.
///
/// Uses an O(1) ASCII leading-character bitmask + pre-sorted `first_char_buckets` so
/// non-matching spans incur zero heap allocations and render/hover matching stay 100%
/// consistent without 64-match global starvation of earlier terms.
pub fn find_auto_term_ranges(
    text: &str,
    occupied: &[Range<usize>],
    index: &GlossaryIndex,
) -> Vec<(Range<usize>, usize)> {
    if text.is_empty() || index.is_empty() {
        return Vec::new();
    }
    // Avoid matching glossary definition lines themselves (`*[Term]: Def`).
    if parse_abbr_line(text.trim()).is_some() {
        return Vec::new();
    }

    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut matches: Vec<(Range<usize>, usize)> = Vec::new();
    let mut i = 0usize;

    while i < len && matches.len() < MAX_AUTO_MATCHES_PER_BLOCK {
        if !occupied.is_empty()
            && let Some(occ) = occupied.iter().find(|r| r.start <= i && i < r.end)
        {
            i = occ.end.max(i + 1);
            continue;
        }
        let b = bytes[i];
        let (ch, ch_len) = if b < 128 {
            if (index.ascii_first_mask & (1u128 << b)) == 0 {
                i += 1;
                continue;
            }
            (b as char, 1)
        } else {
            let Some(c) = text[i..].chars().next() else {
                break;
            };
            let clen = c.len_utf8();
            if !index.has_non_ascii_first {
                i += clen;
                continue;
            }
            (c, clen)
        };

        if let Some(bucket) = index.first_char_buckets.get(&ch) {
            let rest = &text[i..];
            let mut matched_end = None;
            for &entry_idx in bucket {
                let needle = index.ordered[entry_idx].term.as_str();
                let end = i + needle.len();
                if end <= len
                    && rest.starts_with(needle)
                    && has_valid_boundaries(text, i, end)
                    && (occupied.is_empty() || !occupied.iter().any(|r| r.start < end && i < r.end))
                {
                    matches.push((i..end, entry_idx));
                    matched_end = Some(end);
                    break;
                }
            }
            if let Some(end) = matched_end {
                i = end;
                continue;
            }
        }
        i += ch_len;
    }

    matches
}

/// Find non-overlapping auto-matched glossary terms in `text`, skipping any `occupied`
/// byte ranges (such as inline code, links, math, or explicit term capsules).
pub fn find_auto_terms(
    text: &str,
    occupied: &[Range<usize>],
    index: &GlossaryIndex,
) -> Vec<AutoTermMatch> {
    find_auto_term_ranges(text, occupied, index)
        .into_iter()
        .map(|(byte_range, idx)| AutoTermMatch {
            byte_range,
            entry: index.ordered[idx].clone(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn term_href_roundtrip() {
        let href = format_term_href(Some("GPU 加速 (Rust UI) 100%"));
        assert!(href.starts_with("term:"));
        assert!(!href.contains(' '));
        assert!(!href.contains('('));
        assert_eq!(
            parse_term_href(&href),
            Some(TermHref::InlineDef("GPU 加速 (Rust UI) 100%".to_owned()))
        );
        assert_eq!(parse_term_href("term:"), Some(TermHref::Lookup));
        assert_eq!(parse_term_href("https://example.com"), None);
    }

    #[test]
    fn parses_abbr_bullet_and_directive_glossary_ignoring_code_fences() {
        let src = r#"
# 文档

```markdown
*[Fake]: Should be ignored
```

:::term{id="pe" title="PE（市盈率）"}
股价除以每股收益。
:::

*[GPUI]: Zed 团队的 GPU UI 框架
- **ACL**：防腐层，隔离外部数据与内部领域
"#;
        let parsed = parse_glossary_markdown(src, TermScope::Document);
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].id.as_deref(), Some("pe"));
        assert_eq!(parsed[0].term, "PE（市盈率）");
        assert_eq!(parsed[1].term, "GPUI");
        assert_eq!(parsed[2].term, "ACL");

        let idx = GlossaryIndex::build(parsed, vec![], vec![]);
        let resolved = idx.resolve_explicit("PE", "term:pe").unwrap();
        assert_eq!(resolved.term, "PE（市盈率）");
        assert_eq!(resolved.definition.as_deref(), Some("股价除以每股收益。"));
        let unresolved = idx.resolve_explicit("EXT_ATR", "term:ext-atr").unwrap();
        assert_eq!(unresolved.definition, None);
    }

    #[test]
    fn priority_and_auto_matching_respects_boundaries() {
        let global = vec![TermEntry {
            id: None,
            term: "ACL".into(),
            definition: "Global ACL".into(),
            scope: TermScope::Global,
        }];
        let ws = vec![
            TermEntry {
                id: None,
                term: "ACL".into(),
                definition: "Workspace ACL".into(),
                scope: TermScope::Workspace,
            },
            TermEntry {
                id: None,
                term: "API".into(),
                definition: "Application Programming Interface".into(),
                scope: TermScope::Workspace,
            },
            TermEntry {
                id: None,
                term: "防腐层".into(),
                definition: "隔离外部契约".into(),
                scope: TermScope::Workspace,
            },
        ];
        let doc = vec![TermEntry {
            id: None,
            term: "ACL".into(),
            definition: "Document ACL".into(),
            scope: TermScope::Document,
        }];
        let idx = GlossaryIndex::build(doc, ws, global);
        assert_eq!(idx.lookup("acl").unwrap().definition, "Document ACL");
        assert_eq!(idx.lookup("acl").unwrap().scope, TermScope::Document);

        let line = "使用 ACL 和防腐层隔离 capital 中的 API 接口";
        let hits = find_auto_terms(line, &[], &idx);
        let matched_terms: Vec<&str> = hits.iter().map(|h| h.entry.term.as_str()).collect();
        assert_eq!(matched_terms, vec!["ACL", "防腐层", "API"]);
    }

    #[test]
    fn upsert_and_remove_preserves_document_and_crlf() {
        let src = "# Title\r\n\r\nBody.\r\n";
        let added = upsert_term_in_markdown(src, "GPUI", "Rust UI");
        assert_eq!(added, "# Title\r\n\r\nBody.\r\n\r\n*[GPUI]: Rust UI\r\n");
        let updated = upsert_term_in_markdown(&added, "GPUI", "Rust GPU UI");
        assert_eq!(
            updated,
            "# Title\r\n\r\nBody.\r\n\r\n*[GPUI]: Rust GPU UI\r\n"
        );
        let removed = remove_term_from_markdown(&updated, "GPUI");
        assert_eq!(removed, "# Title\r\n\r\nBody.\r\n\r\n");
    }

    #[test]
    fn upsert_and_remove_skip_fenced_code_and_handle_directive_blocks() {
        let src = "```markdown\n*[GPUI]: Example inside fence\n```\n\n:::term{id=\"pe\" title=\"PE（市盈率）\"}\n旧释义\n:::\n\n*[GPUI]: 真实定义\n";
        let updated_gpui = upsert_term_in_markdown(src, "GPUI", "更新后的真实定义");
        assert!(updated_gpui.contains("*[GPUI]: Example inside fence"));
        assert!(updated_gpui.contains("*[GPUI]: 更新后的真实定义"));
        assert!(!updated_gpui.contains("*[GPUI]: 真实定义"));

        let updated_pe = upsert_term_in_markdown(&updated_gpui, "pe", "市值除以净利润");
        assert!(updated_pe.contains(":::term{id=\"pe\" title=\"pe\"}\n市值除以净利润\n:::"));
        assert!(!updated_pe.contains("旧释义"));

        let removed = remove_term_from_markdown(&updated_pe, "GPUI");
        assert!(removed.contains("*[GPUI]: Example inside fence"));
        assert!(!removed.contains("更新后的真实定义"));

        let removed_pe = remove_term_from_markdown(&removed, "pe");
        assert!(!removed_pe.contains(":::term{id=\"pe\""));
    }

    #[test]
    fn document_terms_survive_when_global_glossary_hits_capacity() {
        let global: Vec<TermEntry> = (0..MAX_GLOSSARY_TERMS)
            .map(|i| TermEntry {
                id: None,
                term: format!("GTERM{i}"),
                definition: format!("def {i}"),
                scope: TermScope::Global,
            })
            .collect();
        let doc = vec![TermEntry {
            id: None,
            term: "LOCAL_VIP".into(),
            definition: "Must not be crowded out".into(),
            scope: TermScope::Document,
        }];
        let idx = GlossaryIndex::build(doc, Vec::new(), global);
        assert_eq!(idx.len(), MAX_GLOSSARY_TERMS);
        assert_eq!(
            idx.lookup("LOCAL_VIP").unwrap().definition,
            "Must not be crowded out"
        );
    }

    #[test]
    fn save_term_to_file_refuses_to_wipe_invalid_utf8() {
        let path = std::env::temp_dir().join(format!("mv-bad-utf8-{}.md", std::process::id()));
        let bad = vec![0xff, 0xfe, 0x00, 0x80];
        fs::write(&path, &bad).unwrap();
        assert!(save_term_to_file(&path, "GPUI", "Rust").is_err());
        assert_eq!(fs::read(&path).unwrap(), bad);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn doc_directive_id_beats_global_exact_term_and_remove_preserves_other_blocks() {
        let doc = parse_glossary_markdown(
            ":::term{id=\"pe\" title=\"PE（市盈率）\"}\n文档定义\n:::\n\n:::term{id=\"roe\" title=\"ROE\"}\n- **PE**：不该被误删\n:::\n",
            TermScope::Document,
        );
        let global = vec![TermEntry {
            id: None,
            term: "PE".into(),
            definition: "全局 PE".into(),
            scope: TermScope::Global,
        }];
        let idx = GlossaryIndex::build(doc, vec![], global);
        let hit = idx.lookup("pe").unwrap();
        assert_eq!(hit.scope, TermScope::Document);
        assert_eq!(hit.definition, "文档定义");
        assert!(idx.is_explicit_resolved("PE", "term:pe"));
        assert!(!idx.is_explicit_resolved("NONE", "term:missing-slug"));

        let src = ":::term{id=\"roe\" title=\"ROE\"}\n- **PE**：属于ROE块内部，绝不能误删\n:::\n\n*[PE]: 顶层待删定义\n";
        let removed = remove_term_from_markdown(src, "PE");
        assert!(removed.contains("- **PE**：属于ROE块内部，绝不能误删"));
        assert!(!removed.contains("*[PE]: 顶层待删定义"));

        // Inline triple-backtick code span must not open a fenced code block.
        let inline_code_src = "```inline```\n*[EV]: 企业价值\n";
        let parsed = parse_glossary_markdown(inline_code_src, TermScope::Document);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].term, "EV");

        // Backslash in inline term definition roundtrips safely.
        let escaped = format_term_href(Some(r"a\b (c)"));
        assert!(!escaped.contains('\\'));
        assert_eq!(
            parse_term_href(&escaped),
            Some(TermHref::InlineDef(r"a\b (c)".to_owned()))
        );
    }

    #[test]
    fn auto_match_steps_one_char_on_overlap_and_boundary_rejection() {
        let idx = GlossaryIndex::build(
            vec![TermEntry {
                id: None,
                term: "AB".into(),
                definition: "def".into(),
                scope: TermScope::Document,
            }],
            vec![],
            vec![],
        );
        // "AAB AB": first "AB" at 1..3 is rejected by ASCII word boundary, next "AB" at 4..6 must still match.
        let hits = find_auto_term_ranges("AAB AB", &[], &idx);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].0, 4..6);
    }

    #[test]
    fn auto_match_left_to_right_longest_prevents_early_term_starvation() {
        let idx = GlossaryIndex::build(
            vec![
                TermEntry {
                    id: None,
                    term: "PE".into(),
                    definition: "市盈率".into(),
                    scope: TermScope::Document,
                },
                TermEntry {
                    id: None,
                    term: "PE-TTM".into(),
                    definition: "滚动市盈率".into(),
                    scope: TermScope::Document,
                },
                TermEntry {
                    id: None,
                    term: "LONG_GLOSSARY_TERM".into(),
                    definition: "长术语".into(),
                    scope: TermScope::Document,
                },
            ],
            vec![],
            vec![],
        );
        // Earlier short term `PE` and longer prefix `PE-TTM` at the start must NEVER be starved
        // by > MAX_AUTO_MATCHES_PER_BLOCK occurrences of a longer term later in the same block.
        let mut line = String::from("PE 和 PE-TTM 以及 ");
        for _ in 0..(MAX_AUTO_MATCHES_PER_BLOCK + 10) {
            line.push_str("LONG_GLOSSARY_TERM ");
        }
        let hits = find_auto_term_ranges(&line, &[], &idx);
        assert_eq!(hits.len(), MAX_AUTO_MATCHES_PER_BLOCK);
        assert_eq!(&line[hits[0].0.clone()], "PE");
        assert_eq!(&line[hits[1].0.clone()], "PE-TTM");
        assert_eq!(&line[hits[2].0.clone()], "LONG_GLOSSARY_TERM");
    }

    #[test]
    fn bom_glossary_parses_cleanly_and_invalid_terms_are_rejected() {
        let bom_src = "\u{FEFF}*[PE]: 市盈率\n";
        let parsed = parse_glossary_markdown(bom_src, TermScope::Document);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].term, "PE");
        assert_eq!(parsed[0].definition, "市盈率");

        let updated = upsert_term_in_markdown(bom_src, "PE", "更新后的市盈率");
        assert_eq!(updated, "*[PE]: 更新后的市盈率\n");

        let removed = remove_term_from_markdown(bom_src, "PE");
        assert!(removed.is_empty());

        let dir = std::env::temp_dir().join(format!(
            "mv-ext-glossary-guard-{}-{}",
            std::process::id(),
            fs_guard::now_ms()
        ));
        let path = dir.join(".markverse").join("glossary.md");
        assert!(save_term_to_file(&path, "bad\nterm", "desc").is_err());
        assert!(save_term_to_file(&path, "bad]:term", "desc").is_err());
        assert!(save_term_to_file(&path, "ok", "   ").is_err());
        save_term_to_file(&path, "ROE", "净资产收益率").unwrap();
        let loaded = load_glossary_file(&path, TermScope::Workspace);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].term, "ROE");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn candidate_glossary_paths_resolves_standalone_and_nested_docs_cleanly() {
        let base = std::env::temp_dir().join(format!(
            "mv-ext-glossary-scope-{}-{}",
            std::process::id(),
            fs_guard::now_ms()
        ));
        let blog_ws = base.join("blog");
        let docs_root = base.join("docs");
        let finance_dir = docs_root.join("06_Finance");
        let finance_doc = finance_dir.join("note.md");
        fs::create_dir_all(&blog_ws).unwrap();
        fs::create_dir_all(&finance_dir).unwrap();

        // 1. Standalone / double-clicked file outside an unrelated open workspace folder:
        //    must resolve ONLY to `<doc_parent>/.markverse/glossary.md`, never to `blog_ws`.
        let standalone_paths = candidate_glossary_paths(Some(&finance_doc), Some(&blog_ws));
        assert_eq!(
            standalone_paths,
            vec![workspace_glossary_path(&finance_dir)]
        );
        assert_eq!(
            glossary_path_for_doc(Some(&finance_doc), Some(&blog_ws)),
            Some(workspace_glossary_path(&finance_dir))
        );

        // 2. Document inside a subfolder of the open workspace folder:
        //    checks subfolder first, then workspace root.
        let nested_paths = candidate_glossary_paths(Some(&finance_doc), Some(&docs_root));
        assert_eq!(
            nested_paths,
            vec![
                workspace_glossary_path(&finance_dir),
                workspace_glossary_path(&docs_root),
            ]
        );
        // When neither file exists yet, new terms default to workspace root.
        assert_eq!(
            glossary_path_for_doc(Some(&finance_doc), Some(&docs_root)),
            Some(workspace_glossary_path(&docs_root))
        );
        // Once a subfolder glossary exists, edits/saves update that nearest glossary in-place
        // and subfolder definitions override parent workspace definitions.
        save_term_to_file(&workspace_glossary_path(&docs_root), "PE", "Parent def").unwrap();
        save_term_to_file(&workspace_glossary_path(&docs_root), "PB", "Book ratio").unwrap();
        save_term_to_file(&workspace_glossary_path(&finance_dir), "PE", "Finance def").unwrap();
        assert_eq!(
            glossary_path_for_doc(Some(&finance_doc), Some(&docs_root)),
            Some(workspace_glossary_path(&finance_dir))
        );
        let merged_entries = load_glossary_files(&nested_paths, TermScope::Workspace);
        let idx = GlossaryIndex::build(Vec::new(), merged_entries, Vec::new());
        assert_eq!(idx.lookup("PE").unwrap().definition, "Finance def");
        assert_eq!(idx.lookup("PB").unwrap().definition, "Book ratio");

        // 3. Unsaved scratch tab with open workspace uses workspace glossary.
        assert_eq!(
            candidate_glossary_paths(None, Some(&blog_ws)),
            vec![workspace_glossary_path(&blog_ws)]
        );
        assert_eq!(
            glossary_path_for_doc(None, Some(&blog_ws)),
            Some(workspace_glossary_path(&blog_ws))
        );
        assert_eq!(glossary_path_for_doc(None, None), None);

        let _ = fs::remove_dir_all(&base);
    }
}
