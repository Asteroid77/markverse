//! Glossary domain model, multi-tier resolution, Markdown definition codecs,
//! and bounded auto-matching for term capsules.

use std::collections::HashMap;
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
                    '%' => out.push_str("%25"),
                    _ => out.push(ch),
                }
            }
            out
        }
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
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
    String::from_utf8(out).unwrap_or_else(|_| input.to_owned())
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
    let start = attrs.find(&needle)? + needle.len();
    let rest = &attrs[start..];
    let end = rest.find('"')?;
    Some(rest[..end].trim().to_owned())
}

fn detect_fence_open(bytes: &[u8]) -> Option<(u8, usize)> {
    let first = *bytes.first()?;
    if first != b'`' && first != b'~' {
        return None;
    }
    let count = bytes.iter().take_while(|&&b| b == first).count();
    if count >= 3 {
        Some((first, count))
    } else {
        None
    }
}

fn is_fence_close(bytes: &[u8], fence_char: u8, min_len: usize) -> bool {
    let count = bytes.iter().take_while(|&&b| b == fence_char).count();
    count >= min_len && bytes[count..].iter().all(|b| b.is_ascii_whitespace())
}

fn parse_abbr_line(line: &str) -> Option<(String, String)> {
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

/// Load a glossary Markdown file safely with symlink and size guards.
pub fn load_glossary_file(path: &Path, scope: TermScope) -> Vec<TermEntry> {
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

/// Upsert a glossary entry in a Markdown source string while preserving
/// existing content, fenced code blocks, `:::term{...}` blocks, and line-ending style.
pub fn upsert_term_in_markdown(source: &str, term: &str, definition: &str) -> String {
    let clean_term = term.trim();
    let clean_def = definition
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if clean_term.is_empty() || clean_def.is_empty() {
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
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create glossary dir failed: {e}"))?;
    }
    if let Ok(meta) = fs::symlink_metadata(path)
        && meta.file_type().is_symlink()
    {
        return Err("refusing to write through symlinked glossary file".to_owned());
    }
    let pid = std::process::id();
    let seq = GLOSSARY_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(
        ".{}.tmp.{}.{}",
        path.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "glossary.md".to_owned()),
        pid,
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
    let updated = upsert_term_in_markdown(&existing, term, definition);
    atomic_write_glossary(path, &updated)
}

/// Remove a custom term from a standalone glossary file.
pub fn delete_term_from_file(path: &Path, term: &str) -> Result<(), String> {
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

/// Merged, bounded glossary index supporting priority lookup (`Document > Workspace > Global`)
/// and longest-first auto-matching.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GlossaryIndex {
    entries: HashMap<String, TermEntry>,
    /// Secondary lookup map from slug `id` (e.g. `ext-atr`, `pe`) to canonical `entries` key.
    by_id: HashMap<String, String>,
    /// All entries sorted longest-term-first for deterministic auto-matching.
    ordered: Vec<TermEntry>,
}

impl GlossaryIndex {
    /// Build a merged index with priority: `doc_entries > workspace_entries > global_entries`.
    /// Highest-priority tiers are inserted first so global entries can never crowd out document entries.
    pub fn build(
        doc_entries: Vec<TermEntry>,
        workspace_entries: Vec<TermEntry>,
        global_entries: Vec<TermEntry>,
    ) -> Self {
        let mut entries = HashMap::new();
        let mut by_id = HashMap::new();
        for batch in [doc_entries, workspace_entries, global_entries] {
            for entry in batch {
                let key = canonical_key(&entry.term);
                if key.is_empty() || entries.contains_key(&key) {
                    continue;
                }
                if entries.len() >= MAX_GLOSSARY_TERMS {
                    break;
                }
                if let Some(ref id) = entry.id {
                    let id_key = canonical_key(id);
                    if !id_key.is_empty() {
                        by_id.entry(id_key).or_insert_with(|| key.clone());
                    }
                }
                entries.insert(key, entry);
            }
        }
        let mut ordered: Vec<TermEntry> = entries.values().cloned().collect();
        ordered.sort_by(|a, b| {
            b.term
                .len()
                .cmp(&a.term.len())
                .then_with(|| a.term.cmp(&b.term))
        });
        Self {
            entries,
            by_id,
            ordered,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn all_entries(&self) -> &[TermEntry] {
        &self.ordered
    }

    pub fn lookup(&self, term_or_id: &str) -> Option<&TermEntry> {
        let k = canonical_key(term_or_id);
        if let Some(entry) = self.entries.get(&k) {
            return Some(entry);
        }
        self.by_id.get(&k).and_then(|tk| self.entries.get(tk))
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

/// Find non-overlapping auto-matched glossary terms in `text`, skipping any `occupied`
/// byte ranges (such as inline code, links, math, or explicit term capsules).
pub fn find_auto_terms(
    text: &str,
    occupied: &[Range<usize>],
    index: &GlossaryIndex,
) -> Vec<AutoTermMatch> {
    if text.is_empty() || index.is_empty() {
        return Vec::new();
    }
    // Avoid matching glossary definition lines themselves (`*[Term]: Def`).
    if parse_abbr_line(text.trim()).is_some() {
        return Vec::new();
    }

    let mut used: Vec<Range<usize>> = occupied.to_vec();
    let mut matches = Vec::new();

    for entry in index.all_entries() {
        if matches.len() >= MAX_AUTO_MATCHES_PER_BLOCK {
            break;
        }
        let needle = entry.term.as_str();
        if needle.is_empty() {
            continue;
        }
        let mut search_from = 0usize;
        while search_from < text.len() && matches.len() < MAX_AUTO_MATCHES_PER_BLOCK {
            let Some(rel) = text[search_from..].find(needle) else {
                break;
            };
            let start = search_from + rel;
            let end = start + needle.len();
            search_from = end;

            if !has_valid_boundaries(text, start, end) {
                continue;
            }
            if used.iter().any(|r| r.start < end && start < r.end) {
                continue;
            }
            used.push(start..end);
            matches.push(AutoTermMatch {
                byte_range: start..end,
                entry: entry.clone(),
            });
        }
    }

    matches.sort_by_key(|m| m.byte_range.start);
    matches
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
}
