//! Sidecar interactive HTML chart storage (`.markverse/charts/`).
//!
//! Keeps Markdown documents 100% clean using standard image-embed syntax
//! `![Chart Title](chart:<id>)`, while storing the HTML chart files and structured
//! metadata (`title`, `caption`, `height`, `file`) inside `.markverse/charts/manifest.json`.

use crate::fs_guard;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

pub const CHART_URI_PREFIX: &str = "chart:";
pub const CHART_MANIFEST_SCHEMA_VERSION: u32 = 1;
pub const MAX_CHARTS_PER_SCOPE: usize = 200;
pub const MAX_CHART_HTML_BYTES: usize = 10 * 1024 * 1024;
pub const MAX_CHART_TITLE_SCAN_BYTES: usize = 64 * 1024;
pub const MAX_CHART_TITLE_CHARS: usize = 160;
pub const MAX_CHART_CAPTION_CHARS: usize = 600;
pub const DEFAULT_CHART_HEIGHT: u32 = 760;
pub const MIN_CHART_HEIGHT: u32 = 240;
pub const MAX_CHART_HEIGHT: u32 = 2400;

fn default_chart_height() -> u32 {
    DEFAULT_CHART_HEIGHT
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChartMeta {
    pub id: String,
    pub title: String,
    pub file: String,
    #[serde(default)]
    pub caption: String,
    #[serde(default = "default_chart_height")]
    pub height: u32,
    #[serde(default)]
    pub updated_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct ChartManifest {
    schema_version: u32,
    charts: Vec<ChartMeta>,
}

/// A resolved chart entry backed by a verified on-disk HTML file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedChart {
    pub meta: ChartMeta,
    pub html_path: PathBuf,
    pub charts_dir: PathBuf,
}

/// In-memory index of reachable sidecar charts for zero-I/O O(1) render-frame lookups.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChartIndex {
    entries: Vec<ResolvedChart>,
    by_id: HashMap<String, usize>,
}

impl ChartIndex {
    pub fn from_entries(entries: Vec<ResolvedChart>) -> Self {
        let mut by_id = HashMap::with_capacity(entries.len());
        for (idx, item) in entries.iter().enumerate() {
            by_id.entry(item.meta.id.clone()).or_insert(idx);
        }
        Self { entries, by_id }
    }

    pub fn load(doc_path: Option<&Path>, workspace_root: Option<&Path>) -> Self {
        Self::from_entries(list_charts(doc_path, workspace_root))
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn all_entries(&self) -> &[ResolvedChart] {
        &self.entries
    }

    pub fn get(&self, id: &str) -> Option<&ResolvedChart> {
        let clean = id.trim().trim_start_matches('#');
        self.by_id.get(clean).map(|&idx| &self.entries[idx])
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Validate a chart id/filename component to prevent path traversal and OS-reserved names.
pub fn is_safe_chart_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 90
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
        && !s.contains("..")
        && !s.starts_with('.')
        && !fs_guard::is_windows_reserved_stem(s)
}

/// Parse a Markdown image/link href to determine if it references a sidecar chart (`chart:<id>`).
pub fn parse_chart_href(href: &str) -> Option<String> {
    let trimmed = href.trim();
    let rest = trimmed
        .strip_prefix(CHART_URI_PREFIX)
        .or_else(|| trimmed.strip_prefix("CHART:"))?
        .trim()
        .trim_start_matches('#');
    is_safe_chart_id(rest).then(|| rest.to_owned())
}

pub fn is_chart_href(href: &str) -> bool {
    parse_chart_href(href).is_some()
}

pub fn normalize_chart_title(raw: &str) -> String {
    let clean: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let compact: String = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    let clipped: String = compact.chars().take(MAX_CHART_TITLE_CHARS).collect();
    if clipped.is_empty() {
        "未命名交互图表".to_owned()
    } else {
        clipped
    }
}

pub fn normalize_chart_caption(raw: &str) -> String {
    let clean: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let compact: String = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    compact.chars().take(MAX_CHART_CAPTION_CHARS).collect()
}

pub fn clamp_chart_height(raw: u32) -> u32 {
    if raw == 0 {
        DEFAULT_CHART_HEIGHT
    } else {
        raw.clamp(MIN_CHART_HEIGHT, MAX_CHART_HEIGHT)
    }
}

/// Extract `<title>...</title>` from an HTML chart string (bounded to the first 64 KiB
/// `<head>` prefix so multi-megabyte inline chart bundles never allocate full lowercased copies).
pub fn extract_html_title(html: &str) -> Option<String> {
    let prefix = if html.len() > MAX_CHART_TITLE_SCAN_BYTES {
        let mut end = MAX_CHART_TITLE_SCAN_BYTES;
        while end > 0 && !html.is_char_boundary(end) {
            end -= 1;
        }
        &html[..end]
    } else {
        html
    };
    let lower = prefix.to_ascii_lowercase();
    let lower_bytes = lower.as_bytes();
    let mut i = 0usize;
    let after_open = loop {
        if i >= lower_bytes.len() {
            return None;
        }
        let rel = lower[i..].find('<')?;
        let pos = i + rel;
        if let Some(after_comment) = lower[pos..].strip_prefix("<!--") {
            let comment_end = after_comment.find("-->")?;
            i = pos + 4 + comment_end + 3;
            continue;
        }
        if lower[pos..].starts_with("<title")
            && matches!(
                lower_bytes.get(pos + 6).copied(),
                Some(b'>' | b' ' | b'\t' | b'\r' | b'\n' | b'/')
            )
        {
            let gt_rel = lower[pos..].find('>')?;
            let open_end = pos + gt_rel;
            let open_inner = lower[pos + 6..open_end].trim_end();
            if open_inner.ends_with('/') {
                // Skip self-closing `<title/>` tags cleanly.
                i = open_end + 1;
                continue;
            }
            break open_end + 1;
        }
        i = pos + 1;
    };
    let end_tag = lower[after_open..].find("</title>")? + after_open;
    let raw = prefix.get(after_open..end_tag)?.trim();
    if raw.is_empty() {
        return None;
    }
    // Decode `&amp;` LAST so `&amp;lt;` becomes `&lt;` rather than `<`.
    let decoded = raw
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&middot;", "·")
        .replace("&nbsp;", " ")
        .replace("&amp;", "&");
    let has_visible = decoded
        .chars()
        .any(|c| !c.is_control() && !c.is_whitespace());
    if !has_visible {
        return None;
    }
    Some(normalize_chart_title(&decoded))
}

/// Extract `<title>...</title>` directly from a file by reading at most 64 KiB (never loads
/// multi-megabyte HTML bundles onto the UI thread).
pub fn extract_html_title_from_file(path: &Path) -> Option<String> {
    let file = File::open(path).ok()?;
    let mut buf = Vec::with_capacity(8192);
    file.take(MAX_CHART_TITLE_SCAN_BYTES as u64)
        .read_to_end(&mut buf)
        .ok()?;
    let text = String::from_utf8_lossy(&buf);
    extract_html_title(&text)
}

/// Generate a clean, collision-free ASCII chart ID from a source HTML path.
pub fn suggest_chart_id(source_path: &Path, existing_ids: &[String]) -> String {
    let raw_stem = source_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "chart".to_owned());
    let stripped = raw_stem
        .strip_prefix("chart_studio_")
        .or_else(|| raw_stem.strip_prefix("chart-studio-"))
        .unwrap_or(&raw_stem);

    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in stripped.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !slug.is_empty() && slug.len() < 56 {
            slug.push('-');
            prev_dash = true;
        }
        if slug.len() >= 56 {
            break;
        }
    }
    let base = slug.trim_matches('-').to_owned();
    let base = if base.is_empty() || !is_safe_chart_id(&base) {
        let mut h = Sha256::new();
        h.update(raw_stem.as_bytes());
        format!("chart-{}", &hex::encode(h.finalize())[..8])
    } else {
        base
    };

    let taken: HashSet<&str> = existing_ids.iter().map(String::as_str).collect();
    if !taken.contains(base.as_str()) {
        return base;
    }
    for n in 2..=999 {
        let candidate = format!("{base}-{n}");
        if !taken.contains(candidate.as_str()) {
            return candidate;
        }
    }
    format!("chart-{}", now_ms())
}

/// Default sidecar charts directory for creating/importing charts.
///
/// Mirrors workspace `.markverse/glossary.md`: if `workspace_root` contains `doc_path`,
/// uses `<workspace_root>/.markverse/charts`; otherwise `<doc_parent>/.markverse/charts`.
pub fn charts_dir_for_doc(doc_path: &Path, workspace_root: Option<&Path>) -> PathBuf {
    if let Some(ws) = workspace_root
        && doc_path.strip_prefix(ws).is_ok()
    {
        return ws.join(".markverse").join("charts");
    }
    let parent = doc_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    parent.join(".markverse").join("charts")
}

/// Collect candidate `.markverse/charts` directories from closest doc directory upward
/// to `workspace_root` (when the document lives inside `workspace_root`), deduplicated in
/// lookup priority order. Outside-workspace documents stay isolated from unrelated workspaces.
pub fn candidate_charts_dirs(
    doc_path: Option<&Path>,
    workspace_root: Option<&Path>,
) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut seen = HashSet::new();
    let mut push_unique = |dir: PathBuf| {
        if seen.insert(dir.clone()) {
            dirs.push(dir);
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
            push_unique(p.join(".markverse").join("charts"));
            if !doc_in_ws {
                // Standalone / outside-workspace documents stay strictly scoped to their own
                // directory rather than climbing up into unrelated parent `.markverse/charts/`.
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
        push_unique(ws.join(".markverse").join("charts"));
    }
    dirs
}

/// Lightweight directory + `manifest.json` `(mtime, size)` stamp across all candidate chart
/// scopes so the UI thread can skip redundant JSON parses and 200-file `lstat` loops on tab
/// switches and window focus regains when nothing on disk changed.
pub type ChartScopeStamp = Vec<(
    PathBuf,
    Option<(SystemTime, u64)>,
    Option<(SystemTime, u64)>,
)>;

fn stat_path_stamp(path: &Path) -> Option<(SystemTime, u64)> {
    let meta = fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?;
    Some((modified, meta.len()))
}

pub fn chart_scope_stamp(
    doc_path: Option<&Path>,
    workspace_root: Option<&Path>,
) -> ChartScopeStamp {
    candidate_charts_dirs(doc_path, workspace_root)
        .into_iter()
        .map(|dir| {
            let dir_stamp = stat_path_stamp(&dir);
            let manifest_stamp = dir_stamp
                .as_ref()
                .and_then(|_| stat_path_stamp(&manifest_path(&dir)));
            (dir, dir_stamp, manifest_stamp)
        })
        .collect()
}

fn manifest_path(dir: &Path) -> PathBuf {
    dir.join("manifest.json")
}

fn is_real_regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|m| m.is_file() && !m.file_type().is_symlink())
        .unwrap_or(false)
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    fs_guard::reject_managed_symlinks(path)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建图表目录失败: {e}"))?;
        fs_guard::reject_managed_symlinks(path)?;
    }
    if let Ok(meta) = fs::symlink_metadata(path)
        && meta.file_type().is_symlink()
    {
        return Err("拒绝覆盖符号链接图表文件".to_owned());
    }
    let pid = std::process::id();
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(
        ".{}.tmp.{}.{}.{}",
        path.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "chart".to_owned()),
        pid,
        now_ms(),
        seq
    );
    let tmp = path.with_file_name(tmp_name);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|e| format!("创建临时图表文件失败: {e}"))?;
    if let Err(e) = file.write_all(bytes).and_then(|_| file.sync_all()) {
        drop(file);
        let _ = fs::remove_file(&tmp);
        return Err(format!("写入临时图表文件失败: {e}"));
    }
    drop(file);
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("提交图表文件失败: {e}")
    })
}

fn load_manifest(dir: &Path) -> Result<Option<ChartManifest>, String> {
    let path = manifest_path(dir);
    fs_guard::reject_managed_symlinks(&path)?;
    let meta = match fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(format!("读取图表清单失败: {err}")),
    };
    if meta.file_type().is_symlink() {
        return Err("拒绝读取符号链接图表清单".to_owned());
    }
    if meta.len() as usize > 2 * 1024 * 1024 {
        return Err("图表清单超出大小上限".to_owned());
    }
    let bytes = fs::read(&path).map_err(|e| format!("读取图表清单失败: {e}"))?;
    let mut manifest: ChartManifest =
        serde_json::from_slice(fs_guard::strip_utf8_bom_bytes(&bytes))
            .map_err(|e| format!("图表清单 JSON 无效: {e}"))?;
    if manifest.schema_version > CHART_MANIFEST_SCHEMA_VERSION {
        return Err(format!("不支持的图表清单版本: {}", manifest.schema_version));
    }
    let mut seen = HashSet::new();
    manifest.charts.retain(|c| {
        is_safe_chart_id(&c.id) && c.file == format!("{}.html", c.id) && seen.insert(c.id.clone())
    });
    for chart in &mut manifest.charts {
        chart.height = clamp_chart_height(chart.height);
    }
    Ok(Some(manifest))
}

fn save_manifest(dir: &Path, manifest: &ChartManifest) -> Result<(), String> {
    let mut bytes =
        serde_json::to_vec_pretty(manifest).map_err(|e| format!("序列化图表清单失败: {e}"))?;
    bytes.push(b'\n');
    atomic_write(&manifest_path(dir), &bytes)
}

fn verify_chart_html_file(dir: &Path, meta: &ChartMeta) -> Option<PathBuf> {
    if !is_safe_chart_id(&meta.id) || meta.file != format!("{}.html", meta.id) {
        return None;
    }
    let html_path = dir.join(&meta.file);
    let stat = fs::symlink_metadata(&html_path).ok()?;
    if !stat.is_file() || stat.file_type().is_symlink() {
        return None;
    }
    (stat.len() as usize <= MAX_CHART_HTML_BYTES).then_some(html_path)
}

/// Locate a chart manifest entry even if its `.html` file was deleted externally,
/// enabling repair (`replace_chart_html`) or cleanup (`delete_chart`) of ghost entries.
fn find_manifest_entry(
    id: &str,
    doc_path: Option<&Path>,
    workspace_root: Option<&Path>,
) -> Option<(ChartMeta, PathBuf)> {
    let clean = id.trim().trim_start_matches('#');
    if !is_safe_chart_id(clean) {
        return None;
    }
    for dir in candidate_charts_dirs(doc_path, workspace_root) {
        if let Ok(Some(manifest)) = load_manifest(&dir)
            && let Some(meta) = manifest.charts.into_iter().find(|c| c.id == clean)
        {
            return Some((meta, dir));
        }
    }
    None
}

/// Resolve a `chart:<id>` entry across doc-local and workspace `.markverse/charts/` dirs.
pub fn resolve_chart(
    id: &str,
    doc_path: Option<&Path>,
    workspace_root: Option<&Path>,
) -> Option<ResolvedChart> {
    let clean = id.trim().trim_start_matches('#');
    if !is_safe_chart_id(clean) {
        return None;
    }
    for dir in candidate_charts_dirs(doc_path, workspace_root) {
        if let Ok(Some(manifest)) = load_manifest(&dir)
            && let Some(meta) = manifest.charts.into_iter().find(|c| c.id == clean)
            && let Some(html_path) = verify_chart_html_file(&dir, &meta)
        {
            return Some(ResolvedChart {
                meta,
                html_path,
                charts_dir: dir,
            });
        }
    }
    None
}

/// List all valid sidecar charts reachable from `doc_path` / `workspace_root`.
pub fn list_charts(doc_path: Option<&Path>, workspace_root: Option<&Path>) -> Vec<ResolvedChart> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for dir in candidate_charts_dirs(doc_path, workspace_root) {
        let Ok(Some(manifest)) = load_manifest(&dir) else {
            continue;
        };
        for meta in manifest.charts {
            if !seen.insert(meta.id.clone()) {
                continue;
            }
            if let Some(html_path) = verify_chart_html_file(&dir, &meta) {
                out.push(ResolvedChart {
                    meta,
                    html_path,
                    charts_dir: dir.clone(),
                });
            }
        }
    }
    out
}

fn read_source_chart_html(source_html: &Path) -> Result<Vec<u8>, String> {
    let ext_ok = source_html
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("html") || e.eq_ignore_ascii_case("htm"));
    if !ext_ok {
        return Err("仅支持导入 .html / .htm 交互图表文件".to_owned());
    }
    let meta = fs::metadata(source_html).map_err(|e| format!("无法读取图表文件: {e}"))?;
    if !meta.is_file() {
        return Err("目标路径不是普通文件".to_owned());
    }
    if meta.len() as usize > MAX_CHART_HTML_BYTES {
        return Err("图表 HTML 文件超过 10 MiB 上限".to_owned());
    }
    fs::read(source_html).map_err(|e| format!("读取图表 HTML 失败: {e}"))
}

fn choose_target_charts_dir(doc_path: &Path, workspace_root: Option<&Path>) -> PathBuf {
    for dir in candidate_charts_dirs(Some(doc_path), workspace_root) {
        if manifest_path(&dir).exists() {
            return dir;
        }
    }
    charts_dir_for_doc(doc_path, workspace_root)
}

/// Import (or overwrite) an external `.html` file into `.markverse/charts/<id>.html`
/// and upsert its metadata into `manifest.json`.
#[allow(clippy::too_many_arguments)]
pub fn import_chart(
    doc_path: &Path,
    workspace_root: Option<&Path>,
    source_html: &Path,
    requested_id: Option<&str>,
    title: &str,
    caption: &str,
    height: u32,
    overwrite_existing: bool,
) -> Result<ResolvedChart, String> {
    let bytes = read_source_chart_html(source_html)?;
    let dir = choose_target_charts_dir(doc_path, workspace_root);
    let mut manifest = load_manifest(&dir)?.unwrap_or(ChartManifest {
        schema_version: CHART_MANIFEST_SCHEMA_VERSION,
        charts: Vec::new(),
    });

    let existing_ids: Vec<String> = manifest.charts.iter().map(|c| c.id.clone()).collect();
    let id = match requested_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(custom) => {
            if !is_safe_chart_id(custom) {
                return Err("图表 ID 仅允许字母、数字、-、_、. 且不能包含 ..".to_owned());
            }
            custom.to_owned()
        }
        None => suggest_chart_id(source_html, &existing_ids),
    };

    let already_exists = manifest.charts.iter().any(|c| c.id == id);
    let case_collision = !already_exists
        && manifest
            .charts
            .iter()
            .any(|c| c.id.eq_ignore_ascii_case(&id));
    if case_collision {
        return Err(format!(
            "图表 ID `{id}` 与已有条目仅大小写不同，为保证跨平台兼容请更换 ID"
        ));
    }
    if !already_exists && manifest.charts.len() >= MAX_CHARTS_PER_SCOPE {
        return Err(format!(
            "当前工作区图表数量已达上限（{MAX_CHARTS_PER_SCOPE}）"
        ));
    }
    if already_exists && !overwrite_existing {
        return Err(format!("图表 ID `{id}` 已存在，请换一个 ID 或启用覆盖"));
    }

    let file_name = format!("{id}.html");
    let dest_html = dir.join(&file_name);
    if !already_exists && dest_html.exists() && !overwrite_existing {
        return Err(format!("目标目录已存在未登记文件 `{file_name}`，拒绝覆盖"));
    }

    let same_file = is_real_regular_file(&dest_html)
        && fs::canonicalize(source_html)
            .ok()
            .zip(fs::canonicalize(&dest_html).ok())
            .is_some_and(|(a, b)| a == b);
    let created_new_file = !already_exists && !same_file;
    if !same_file {
        atomic_write(&dest_html, &bytes)?;
    }

    let inferred_title = if title.trim().is_empty() {
        let scan_end = bytes.len().min(MAX_CHART_TITLE_SCAN_BYTES);
        let text = String::from_utf8_lossy(&bytes[..scan_end]);
        extract_html_title(&text).unwrap_or_else(|| id.clone())
    } else {
        title.to_owned()
    };

    let meta = ChartMeta {
        id: id.clone(),
        title: normalize_chart_title(&inferred_title),
        file: file_name,
        caption: normalize_chart_caption(caption),
        height: clamp_chart_height(height),
        updated_at_ms: now_ms(),
    };

    if let Some(slot) = manifest.charts.iter_mut().find(|c| c.id == id) {
        *slot = meta.clone();
    } else {
        manifest.charts.push(meta.clone());
    }
    if let Err(err) = save_manifest(&dir, &manifest) {
        if created_new_file {
            let _ = fs::remove_file(&dest_html);
        }
        return Err(err);
    }

    Ok(ResolvedChart {
        meta,
        html_path: dest_html,
        charts_dir: dir,
    })
}

/// Update `title`, `caption`, and `height` of an existing chart without touching its HTML bytes.
pub fn update_chart_meta(
    doc_path: &Path,
    workspace_root: Option<&Path>,
    id: &str,
    title: &str,
    caption: &str,
    height: u32,
) -> Result<ResolvedChart, String> {
    let existing = resolve_chart(id, Some(doc_path), workspace_root)
        .ok_or_else(|| format!("未找到图表 `{id}`"))?;
    let mut manifest =
        load_manifest(&existing.charts_dir)?.ok_or_else(|| "图表清单不存在".to_owned())?;
    let slot = manifest
        .charts
        .iter_mut()
        .find(|c| c.id == existing.meta.id)
        .ok_or_else(|| format!("清单中未找到图表 `{id}`"))?;
    slot.title = normalize_chart_title(title);
    slot.caption = normalize_chart_caption(caption);
    slot.height = clamp_chart_height(height);
    slot.updated_at_ms = now_ms();
    let updated = slot.clone();
    save_manifest(&existing.charts_dir, &manifest)?;
    Ok(ResolvedChart {
        meta: updated,
        html_path: existing.html_path,
        charts_dir: existing.charts_dir,
    })
}

/// Replace the underlying HTML file of an existing chart while preserving its `id` and metadata.
/// Also repairs ghost manifest entries whose `.html` file was deleted externally.
pub fn replace_chart_html(
    doc_path: &Path,
    workspace_root: Option<&Path>,
    id: &str,
    source_html: &Path,
) -> Result<ResolvedChart, String> {
    let (existing_meta, charts_dir) = find_manifest_entry(id, Some(doc_path), workspace_root)
        .ok_or_else(|| format!("未找到图表 `{id}`"))?;
    let dest_html = charts_dir.join(&existing_meta.file);
    let bytes = read_source_chart_html(source_html)?;
    let same_file = is_real_regular_file(&dest_html)
        && fs::canonicalize(source_html)
            .ok()
            .zip(fs::canonicalize(&dest_html).ok())
            .is_some_and(|(a, b)| a == b);
    if !same_file {
        atomic_write(&dest_html, &bytes)?;
    }
    let mut manifest = load_manifest(&charts_dir)?.ok_or_else(|| "图表清单不存在".to_owned())?;
    if let Some(slot) = manifest
        .charts
        .iter_mut()
        .find(|c| c.id == existing_meta.id)
    {
        slot.updated_at_ms = now_ms();
        let updated = slot.clone();
        save_manifest(&charts_dir, &manifest)?;
        return Ok(ResolvedChart {
            meta: updated,
            html_path: dest_html,
            charts_dir,
        });
    }
    Err(format!("清单中未找到图表 `{id}`"))
}

/// Remove a chart from `manifest.json` and delete its sidecar `.html` file (including ghost entries).
pub fn delete_chart(
    doc_path: &Path,
    workspace_root: Option<&Path>,
    id: &str,
) -> Result<(), String> {
    let (existing_meta, charts_dir) = find_manifest_entry(id, Some(doc_path), workspace_root)
        .ok_or_else(|| format!("未找到图表 `{id}`"))?;
    let mut manifest = load_manifest(&charts_dir)?.ok_or_else(|| "图表清单不存在".to_owned())?;
    manifest.charts.retain(|c| c.id != existing_meta.id);
    save_manifest(&charts_dir, &manifest)?;
    let html_path = charts_dir.join(&existing_meta.file);
    if fs::symlink_metadata(&html_path).is_ok() {
        let _ = fs::remove_file(&html_path);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "mv-ext-chart-{tag}-{}-{}",
            std::process::id(),
            now_ms()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn parses_chart_uris_and_rejects_traversal() {
        assert_eq!(
            parse_chart_href("chart:300308-dist").as_deref(),
            Some("300308-dist")
        );
        assert_eq!(
            parse_chart_href("CHART:gold_macro").as_deref(),
            Some("gold_macro")
        );
        assert_eq!(parse_chart_href(" chart:#abc-1 ").as_deref(), Some("abc-1"));
        assert!(parse_chart_href("chart:../secret").is_none());
        assert!(parse_chart_href("chart:.hidden").is_none());
        assert!(parse_chart_href("chart:").is_none());
        assert!(parse_chart_href("./charts/foo.html").is_none());
    }

    #[test]
    fn extracts_html_title_and_suggests_clean_ids() {
        let html = "<!doctype html><html><head><TITLE>中际旭创 &amp; 光模块 &middot; 复盘</TITLE></head></html>";
        assert_eq!(
            extract_html_title(html).as_deref(),
            Some("中际旭创 & 光模块 · 复盘")
        );

        let id1 = suggest_chart_id(Path::new("/tmp/chart_studio_300308_distribution.html"), &[]);
        assert_eq!(id1, "300308-distribution");
        let id2 = suggest_chart_id(
            Path::new("/tmp/chart_studio_300308_distribution.html"),
            std::slice::from_ref(&id1),
        );
        assert_eq!(id2, "300308-distribution-2");
    }

    #[test]
    fn chart_crud_replace_and_workspace_resolution() {
        let ws = temp_dir("crud");
        let doc = ws.join("notes/playbook.md");
        fs::create_dir_all(doc.parent().unwrap()).unwrap();
        fs::write(&doc, "# Playbook\n").unwrap();

        let src = ws.join("raw_chart.html");
        fs::write(
            &src,
            "<html><head><title>测试图表</title></head><body>v1</body></html>",
        )
        .unwrap();

        let imported = import_chart(&doc, Some(&ws), &src, None, "", "图注一", 820, false).unwrap();
        assert_eq!(imported.meta.id, "raw-chart");
        assert_eq!(imported.meta.title, "测试图表");
        assert_eq!(imported.meta.caption, "图注一");
        assert_eq!(imported.meta.height, 820);
        assert!(imported.html_path.exists());
        assert_eq!(imported.charts_dir, ws.join(".markverse/charts"));

        // Resolves from workspace & lists properly
        let resolved = resolve_chart("raw-chart", Some(&doc), Some(&ws)).unwrap();
        assert_eq!(resolved.meta.title, "测试图表");
        assert_eq!(list_charts(Some(&doc), Some(&ws)).len(), 1);

        // Update metadata without touching HTML
        let updated =
            update_chart_meta(&doc, Some(&ws), "raw-chart", "更新后标题", "新图注", 960).unwrap();
        assert_eq!(updated.meta.title, "更新后标题");
        assert_eq!(updated.meta.height, 960);

        // Replace HTML file
        let src_v2 = ws.join("raw_chart_v2.html");
        fs::write(&src_v2, "<html><body>v2-updated-content</body></html>").unwrap();
        let replaced = replace_chart_html(&doc, Some(&ws), "raw-chart", &src_v2).unwrap();
        assert!(
            fs::read_to_string(&replaced.html_path)
                .unwrap()
                .contains("v2-updated")
        );

        // In-memory ChartIndex resolves in O(1) without touching disk again
        let index = ChartIndex::load(Some(&doc), Some(&ws));
        assert_eq!(index.len(), 1);
        assert_eq!(index.get("raw-chart").unwrap().meta.title, "更新后标题");

        // Ghost manifest entry (deleted HTML on disk) can still be repaired or deleted
        fs::remove_file(&replaced.html_path).unwrap();
        assert!(resolve_chart("raw-chart", Some(&doc), Some(&ws)).is_none());
        let repaired = replace_chart_html(&doc, Some(&ws), "raw-chart", &src_v2).unwrap();
        assert!(repaired.html_path.exists());

        // Delete removes both manifest entry and html file
        delete_chart(&doc, Some(&ws), "raw-chart").unwrap();
        assert!(resolve_chart("raw-chart", Some(&doc), Some(&ws)).is_none());
        assert!(!repaired.html_path.exists());

        let _ = fs::remove_dir_all(&ws);
    }

    #[test]
    fn outside_workspace_doc_does_not_leak_into_workspace_charts() {
        let root = temp_dir("isolation");
        let ws = root.join("workspace");
        let outside = root.join("outside/solo.md");
        fs::create_dir_all(ws.join(".markverse/charts")).unwrap();
        fs::create_dir_all(outside.parent().unwrap()).unwrap();
        fs::write(
            ws.join(".markverse/charts/manifest.json"),
            r#"{"schema_version":1,"charts":[]}"#,
        )
        .unwrap();
        fs::write(&outside, "# Solo\n").unwrap();
        let src = root.join("sample.html");
        fs::write(&src, "<html><title>&amp;lt;Test&gt;</title></html>").unwrap();

        let imported = import_chart(&outside, Some(&ws), &src, None, "", "", 760, false).unwrap();
        assert_eq!(
            imported.charts_dir,
            outside.parent().unwrap().join(".markverse/charts")
        );
        assert_eq!(imported.meta.title, "&lt;Test>");
        assert!(extract_html_title("<title>&nbsp; </title>").is_none());
        assert!(extract_html_title("<titlebar>Ignored</titlebar>").is_none());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn guards_commented_title_outside_ancestor_reserved_ids_case_collision_and_bom() {
        let root = temp_dir("guards");
        // Commented-out `<title>` and self-closing `<title/>` must be skipped.
        assert_eq!(
            extract_html_title("<!-- <title>Fake</title> --><title/> <title>Real Title</title>")
                .as_deref(),
            Some("Real Title")
        );

        // Windows reserved IDs must be rejected.
        assert!(parse_chart_href("chart:CON").is_none());
        assert!(parse_chart_href("chart:com1.v2").is_none());

        // Document outside workspace must NOT climb up to parent directory's `.markverse/charts`.
        let ws = root.join("workspace");
        let parent_charts = root.join(".markverse/charts");
        fs::create_dir_all(&ws).unwrap();
        fs::create_dir_all(&parent_charts).unwrap();
        fs::write(
            parent_charts.join("manifest.json"),
            r#"{"schema_version":1,"charts":[{"id":"leak","title":"Leak","file":"leak.html","caption":"","height":760,"updated_at_ms":1}]}"#,
        )
        .unwrap();
        fs::write(parent_charts.join("leak.html"), "<html>leak</html>").unwrap();
        let outside_doc = root.join("solo/doc.md");
        fs::create_dir_all(outside_doc.parent().unwrap()).unwrap();
        fs::write(&outside_doc, "# Solo\n").unwrap();
        assert!(resolve_chart("leak", Some(&outside_doc), Some(&ws)).is_none());

        // BOM-prefixed manifest loads cleanly, and case-insensitive ID collision is rejected.
        let src = root.join("chart.html");
        fs::write(&src, "<html><title>Chart</title></html>").unwrap();
        let doc_in_ws = ws.join("note.md");
        fs::write(&doc_in_ws, "# Note\n").unwrap();
        import_chart(
            &doc_in_ws,
            Some(&ws),
            &src,
            Some("AlphaChart"),
            "",
            "",
            760,
            false,
        )
        .unwrap();
        assert!(
            import_chart(
                &doc_in_ws,
                Some(&ws),
                &src,
                Some("alphachart"),
                "",
                "",
                760,
                false,
            )
            .is_err()
        );
        assert!(
            import_chart(&doc_in_ws, Some(&ws), &src, Some("NUL"), "", "", 760, false).is_err()
        );

        let manifest_file = ws.join(".markverse/charts/manifest.json");
        let mut bom_bytes = vec![0xEF, 0xBB, 0xBF];
        bom_bytes.extend(fs::read(&manifest_file).unwrap());
        fs::write(&manifest_file, bom_bytes).unwrap();
        assert!(resolve_chart("AlphaChart", Some(&doc_in_ws), Some(&ws)).is_some());

        let _ = fs::remove_dir_all(&root);
    }
}
