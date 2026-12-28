//! Sidecar Markdown drawer storage (`.markverse/drawers/<doc-key>/`).
//!
//! Keeps main `.md` files 100% byte-clean while storing each drawer as an independent
//! UTF-8 Markdown file alongside a bounded ordered `manifest.json`.

use crate::fs_guard;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

pub const DRAWER_URI_PREFIX: &str = "drawer:";
pub const MANIFEST_SCHEMA_VERSION: u32 = 1;
pub const MAX_DRAWERS_PER_DOC: usize = 200;
pub const MAX_DRAWER_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_DRAWER_TITLE_CHARS: usize = 120;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DrawerMeta {
    pub id: String,
    pub title: String,
    pub file: String,
    pub updated_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct DrawerManifest {
    schema_version: u32,
    doc_name: String,
    drawers: Vec<DrawerMeta>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Sanitize a drawer title to a clean, bounded single-line display string.
pub fn normalize_drawer_title(raw: &str) -> String {
    let trimmed = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>();
    let compact: String = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
    let clipped: String = compact.chars().take(MAX_DRAWER_TITLE_CHARS).collect();
    if clipped.is_empty() {
        "未命名抽屉".to_owned()
    } else {
        clipped
    }
}

/// Parse a Markdown link href to determine if it references a sidecar drawer (`drawer:<id>`).
pub fn parse_drawer_href(href: &str) -> Option<String> {
    let trimmed = href.trim();
    let rest = trimmed
        .strip_prefix(DRAWER_URI_PREFIX)
        .or_else(|| trimmed.strip_prefix("DRAWER:"))?
        .trim();
    is_safe_component(rest).then(|| rest.to_owned())
}

/// Validate a drawer id/filename component to prevent path traversal and OS-reserved names.
/// Max length is 90 bytes so `{id}.md` is always <= 93 bytes.
fn is_safe_component(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 90
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
        && !s.contains("..")
        && !s.starts_with('.')
        && !fs_guard::is_windows_reserved_stem(s)
}

fn slugify_stem(stem: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in stem.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() && out.len() < 32 {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= 32 {
            break;
        }
    }
    let trimmed = out.trim_matches('-').to_owned();
    if trimmed.is_empty() {
        "doc".to_owned()
    } else {
        trimmed
    }
}

/// Compute the deterministic sidecar directory for `doc_path`.
///
/// If `workspace_root` contains `doc_path`, drawers live under
/// `<workspace_root>/.markverse/drawers/<slug>-<hash8>/` where `<hash8>` is derived
/// from the workspace-relative normalized path. Otherwise they live under
/// `<doc_parent>/.markverse/drawers/<slug>-<hash8>/`.
pub fn doc_drawer_dir(doc_path: &Path, workspace_root: Option<&Path>) -> PathBuf {
    let (base_root, key_str) = if let Some(ws) = workspace_root
        && let Ok(rel) = doc_path.strip_prefix(ws)
    {
        (ws.to_path_buf(), rel.to_string_lossy().replace('\\', "/"))
    } else {
        let parent = doc_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let name = doc_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "document.md".to_owned());
        (parent.to_path_buf(), name)
    };

    let stem = doc_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "doc".to_owned());
    let slug = slugify_stem(&stem);

    let mut hasher = Sha256::new();
    hasher.update(key_str.as_bytes());
    let digest = hex::encode(hasher.finalize());
    let short_hash = &digest[..8];

    base_root
        .join(".markverse")
        .join("drawers")
        .join(format!("{slug}-{short_hash}"))
}

/// Resolve the effective sidecar drawer directory for `doc_path`.
///
/// Checks both workspace-scoped and document-local sidecar locations so switching
/// whether a parent folder is opened never makes existing drawers disappear.
pub fn resolve_doc_drawer_dir(doc_path: &Path, workspace_root: Option<&Path>) -> PathBuf {
    let preferred = doc_drawer_dir(doc_path, workspace_root);
    if manifest_path(&preferred).exists() {
        return preferred;
    }
    if workspace_root.is_some() {
        let local = doc_drawer_dir(doc_path, None);
        if local != preferred && manifest_path(&local).exists() {
            return local;
        }
    }
    preferred
}

fn manifest_path(dir: &Path) -> PathBuf {
    dir.join("manifest.json")
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    fs_guard::reject_managed_symlinks(path)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create drawer directory failed: {e}"))?;
        fs_guard::reject_managed_symlinks(path)?;
    }
    if let Ok(meta) = fs::symlink_metadata(path)
        && meta.file_type().is_symlink()
    {
        return Err("refusing to write through symlinked drawer file".to_owned());
    }
    let pid = std::process::id();
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(
        ".{}.tmp.{}.{}.{}",
        path.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "drawer".to_owned()),
        pid,
        now_ms(),
        seq
    );
    let tmp = path.with_file_name(tmp_name);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|e| format!("create temp drawer file failed: {e}"))?;
    if let Err(e) = file.write_all(bytes).and_then(|_| file.sync_all()) {
        drop(file);
        let _ = fs::remove_file(&tmp);
        return Err(format!("write temp drawer file failed: {e}"));
    }
    drop(file);
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("commit drawer file failed: {e}")
    })
}

fn load_manifest(dir: &Path) -> Result<Option<DrawerManifest>, String> {
    let path = manifest_path(dir);
    fs_guard::reject_managed_symlinks(&path)?;
    let meta = match fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(format!("stat manifest failed: {err}")),
    };
    if meta.file_type().is_symlink() {
        return Err("refusing to read symlinked drawer manifest".to_owned());
    }
    if meta.len() as usize > MAX_DRAWER_BYTES {
        return Err("drawer manifest exceeds size limit".to_owned());
    }
    let bytes = fs::read(&path).map_err(|e| format!("read manifest failed: {e}"))?;
    let mut manifest: DrawerManifest =
        serde_json::from_slice(fs_guard::strip_utf8_bom_bytes(&bytes))
            .map_err(|e| format!("invalid drawer manifest: {e}"))?;
    if manifest.schema_version > MANIFEST_SCHEMA_VERSION {
        return Err(format!(
            "unsupported drawer manifest schema version {}",
            manifest.schema_version
        ));
    }
    let mut seen = std::collections::HashSet::new();
    manifest.drawers.retain(|d| {
        is_safe_component(&d.id) && d.file == format!("{}.md", d.id) && seen.insert(d.id.clone())
    });
    Ok(Some(manifest))
}

fn save_manifest(dir: &Path, manifest: &DrawerManifest) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(manifest)
        .map_err(|e| format!("serialize drawer manifest failed: {e}"))?;
    atomic_write(&manifest_path(dir), &bytes)
}

/// List all drawers associated with `doc_path`. Returns empty list if no sidecar exists yet.
pub fn list_drawers(
    doc_path: &Path,
    workspace_root: Option<&Path>,
) -> Result<Vec<DrawerMeta>, String> {
    let dir = resolve_doc_drawer_dir(doc_path, workspace_root);
    match load_manifest(&dir)? {
        Some(m) => Ok(m.drawers),
        None => Ok(Vec::new()),
    }
}

/// Generate a unique safe drawer ID based on timestamp + counter/hash.
pub fn generate_drawer_id(existing: &[DrawerMeta]) -> String {
    let base = now_ms();
    for seq in 0u32..10_000 {
        let candidate = if seq == 0 {
            format!("d-{base:x}")
        } else {
            format!("d-{base:x}-{seq}")
        };
        if !existing.iter().any(|d| d.id == candidate) {
            return candidate;
        }
    }
    format!("d-{base:x}-extra")
}

/// Create a new sidecar drawer file and register it in `manifest.json`.
pub fn create_drawer(
    doc_path: &Path,
    workspace_root: Option<&Path>,
    title: &str,
    initial_markdown: &str,
) -> Result<DrawerMeta, String> {
    create_drawer_with_id(doc_path, workspace_root, None, title, initial_markdown)
}

/// Create a new sidecar drawer with an optional caller-specified semantic ID (e.g. `val-assess`).
pub fn create_drawer_with_id(
    doc_path: &Path,
    workspace_root: Option<&Path>,
    preferred_id: Option<&str>,
    title: &str,
    initial_markdown: &str,
) -> Result<DrawerMeta, String> {
    if initial_markdown.len() > MAX_DRAWER_BYTES {
        return Err("drawer content exceeds 2 MiB limit".to_owned());
    }
    let dir = resolve_doc_drawer_dir(doc_path, workspace_root);
    let mut manifest = load_manifest(&dir)?.unwrap_or_else(|| DrawerManifest {
        schema_version: MANIFEST_SCHEMA_VERSION,
        doc_name: doc_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "document.md".to_owned()),
        drawers: Vec::new(),
    });
    if manifest.drawers.len() >= MAX_DRAWERS_PER_DOC {
        return Err(format!(
            "maximum drawer count ({MAX_DRAWERS_PER_DOC}) reached for this document"
        ));
    }
    let id = match preferred_id {
        Some(raw) if !is_safe_component(raw) => return Err("invalid drawer id".to_owned()),
        Some(raw)
            if manifest
                .drawers
                .iter()
                .any(|d| d.id.eq_ignore_ascii_case(raw)) =>
        {
            return Err(format!("drawer id '{raw}' already exists"));
        }
        Some(raw) if fs::symlink_metadata(dir.join(format!("{raw}.md"))).is_ok() => {
            return Err(format!(
                "drawer file '{raw}.md' already exists on disk; refusing to overwrite"
            ));
        }
        Some(raw) => raw.to_owned(),
        None => {
            let mut candidate = generate_drawer_id(&manifest.drawers);
            let mut bump = 1u32;
            while manifest
                .drawers
                .iter()
                .any(|d| d.id.eq_ignore_ascii_case(&candidate))
                || fs::symlink_metadata(dir.join(format!("{candidate}.md"))).is_ok()
            {
                if bump >= 10_000 {
                    return Err("failed to allocate unique drawer id".to_owned());
                }
                candidate = format!("d-{:x}-{bump}", now_ms());
                bump += 1;
            }
            candidate
        }
    };
    let file = format!("{id}.md");
    let meta = DrawerMeta {
        id,
        title: normalize_drawer_title(title),
        file: file.clone(),
        updated_at_ms: now_ms(),
    };
    let drawer_file = dir.join(&file);
    atomic_write(&drawer_file, initial_markdown.as_bytes())?;
    manifest.drawers.push(meta.clone());
    if let Err(err) = save_manifest(&dir, &manifest) {
        let _ = fs::remove_file(&drawer_file);
        return Err(err);
    }
    Ok(meta)
}

/// Read the UTF-8 Markdown content of a specific drawer.
pub fn read_drawer_content(
    doc_path: &Path,
    workspace_root: Option<&Path>,
    drawer_id: &str,
) -> Result<String, String> {
    if !is_safe_component(drawer_id) {
        return Err("invalid drawer id".to_owned());
    }
    let dir = resolve_doc_drawer_dir(doc_path, workspace_root);
    let manifest = load_manifest(&dir)?.ok_or_else(|| "drawer manifest not found".to_owned())?;
    let entry = manifest
        .drawers
        .iter()
        .find(|d| d.id == drawer_id)
        .ok_or_else(|| format!("drawer '{drawer_id}' not found"))?;
    let path = dir.join(&entry.file);
    let meta = fs::symlink_metadata(&path).map_err(|e| format!("stat drawer failed: {e}"))?;
    if meta.file_type().is_symlink() {
        return Err("refusing to read symlinked drawer file".to_owned());
    }
    if meta.len() as usize > MAX_DRAWER_BYTES {
        return Err("drawer file exceeds 2 MiB limit".to_owned());
    }
    fs::read_to_string(&path).map_err(|e| format!("read drawer failed: {e}"))
}

/// Save updated Markdown content for an existing drawer and refresh its timestamp.
pub fn save_drawer_content(
    doc_path: &Path,
    workspace_root: Option<&Path>,
    drawer_id: &str,
    content: &str,
) -> Result<DrawerMeta, String> {
    if !is_safe_component(drawer_id) {
        return Err("invalid drawer id".to_owned());
    }
    if content.len() > MAX_DRAWER_BYTES {
        return Err("drawer content exceeds 2 MiB limit".to_owned());
    }
    let dir = resolve_doc_drawer_dir(doc_path, workspace_root);
    let mut manifest =
        load_manifest(&dir)?.ok_or_else(|| "drawer manifest not found".to_owned())?;
    let entry = manifest
        .drawers
        .iter_mut()
        .find(|d| d.id == drawer_id)
        .ok_or_else(|| format!("drawer '{drawer_id}' not found"))?;
    let file = entry.file.clone();
    atomic_write(&dir.join(&file), content.as_bytes())?;
    entry.updated_at_ms = now_ms();
    let updated = entry.clone();
    save_manifest(&dir, &manifest)?;
    Ok(updated)
}

/// Rename a drawer's display title without changing its file or content.
pub fn rename_drawer(
    doc_path: &Path,
    workspace_root: Option<&Path>,
    drawer_id: &str,
    new_title: &str,
) -> Result<DrawerMeta, String> {
    if !is_safe_component(drawer_id) {
        return Err("invalid drawer id".to_owned());
    }
    let dir = resolve_doc_drawer_dir(doc_path, workspace_root);
    let mut manifest =
        load_manifest(&dir)?.ok_or_else(|| "drawer manifest not found".to_owned())?;
    let entry = manifest
        .drawers
        .iter_mut()
        .find(|d| d.id == drawer_id)
        .ok_or_else(|| format!("drawer '{drawer_id}' not found"))?;
    entry.title = normalize_drawer_title(new_title);
    entry.updated_at_ms = now_ms();
    let updated = entry.clone();
    save_manifest(&dir, &manifest)?;
    Ok(updated)
}

/// Delete a drawer file and remove it from `manifest.json`.
pub fn delete_drawer(
    doc_path: &Path,
    workspace_root: Option<&Path>,
    drawer_id: &str,
) -> Result<(), String> {
    if !is_safe_component(drawer_id) {
        return Err("invalid drawer id".to_owned());
    }
    let dir = resolve_doc_drawer_dir(doc_path, workspace_root);
    let Some(mut manifest) = load_manifest(&dir)? else {
        return Ok(());
    };
    let Some(idx) = manifest.drawers.iter().position(|d| d.id == drawer_id) else {
        return Ok(());
    };
    let removed = manifest.drawers.remove(idx);
    // Commit manifest update/removal FIRST so a manifest I/O error never orphans a deleted `.md`.
    if manifest.drawers.is_empty() {
        if let Err(err) = fs::remove_file(manifest_path(&dir))
            && err.kind() != std::io::ErrorKind::NotFound
        {
            return Err(format!("remove drawer manifest failed: {err}"));
        }
    } else {
        save_manifest(&dir, &manifest)?;
    }
    let file_path = dir.join(&removed.file);
    if fs::symlink_metadata(&file_path).is_ok() {
        let _ = fs::remove_file(&file_path);
    }
    if manifest.drawers.is_empty() {
        let _ = fs::remove_dir(&dir);
    }
    Ok(())
}

/// Migrate sidecar drawer directory when a Markdown document is renamed/moved inside MarkVerse.
pub fn migrate_doc_drawers(
    old_doc_path: &Path,
    new_doc_path: &Path,
    workspace_root: Option<&Path>,
) -> Result<(), String> {
    let old_dir = resolve_doc_drawer_dir(old_doc_path, workspace_root);
    let new_dir = doc_drawer_dir(new_doc_path, workspace_root);
    if old_dir == new_dir || !old_dir.exists() {
        return Ok(());
    }
    if let Some(parent) = new_dir.parent() {
        fs_guard::reject_managed_symlinks(parent)?;
        fs::create_dir_all(parent)
            .map_err(|e| format!("create target drawer parent failed: {e}"))?;
    }
    fs_guard::reject_managed_symlinks(&old_dir)?;
    fs_guard::reject_managed_symlinks(&new_dir)?;
    if new_dir.exists() {
        return Err("target sidecar drawer directory already exists".to_owned());
    }
    if let Err(err) = fs::rename(&old_dir, &new_dir) {
        // Cross-filesystem move fallback (e.g. EXDEV): copy regular files then remove source dir.
        let is_cross_dev =
            err.kind() == std::io::ErrorKind::CrossesDevices || err.raw_os_error() == Some(18);
        if !is_cross_dev {
            return Err(format!("migrate drawer directory failed: {err}"));
        }
        fs::create_dir_all(&new_dir)
            .map_err(|e| format!("create cross-fs drawer directory failed: {e}"))?;
        let entries = fs::read_dir(&old_dir)
            .map_err(|e| format!("read source drawer directory failed: {e}"))?;
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_file() && !ft.is_symlink() {
                let dst = new_dir.join(entry.file_name());
                if let Err(copy_err) = fs::copy(entry.path(), &dst) {
                    let _ = fs::remove_dir_all(&new_dir);
                    return Err(format!("copy drawer file failed: {copy_err}"));
                }
            }
        }
        let _ = fs::remove_dir_all(&old_dir);
    }
    if let Ok(Some(mut manifest)) = load_manifest(&new_dir) {
        manifest.doc_name = new_doc_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or(manifest.doc_name);
        let _ = save_manifest(&new_dir, &manifest);
    }
    Ok(())
}

/// Migrate sidecar drawer directories for all Markdown files inside a renamed folder.
/// Caller invokes this after `fs::rename(old_folder, new_folder)` has succeeded.
pub fn migrate_folder_drawers(
    old_folder: &Path,
    new_folder: &Path,
    workspace_root: Option<&Path>,
) -> Result<(), String> {
    fn walk(
        cur_new_dir: &Path,
        old_folder: &Path,
        new_folder: &Path,
        workspace_root: Option<&Path>,
        depth: usize,
        first_err: &mut Option<String>,
    ) {
        if depth > 32 {
            return;
        }
        let Ok(entries) = fs::read_dir(cur_new_dir) else {
            return;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            let name = entry.file_name();
            if name.to_string_lossy().starts_with('.') {
                continue;
            }
            let path = entry.path();
            if ft.is_dir() {
                walk(
                    &path,
                    old_folder,
                    new_folder,
                    workspace_root,
                    depth + 1,
                    first_err,
                );
            } else if ft.is_file() {
                let is_md = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|ext| {
                        ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("markdown")
                    });
                if !is_md {
                    continue;
                }
                if let Ok(rel) = path.strip_prefix(new_folder) {
                    let old_doc = old_folder.join(rel);
                    if let Err(err) = migrate_doc_drawers(&old_doc, &path, workspace_root)
                        && first_err.is_none()
                    {
                        *first_err = Some(err);
                    }
                }
            }
        }
    }

    if old_folder == new_folder || !new_folder.is_dir() {
        return Ok(());
    }
    let mut first_err = None;
    walk(
        new_folder,
        old_folder,
        new_folder,
        workspace_root,
        0,
        &mut first_err,
    );
    match first_err {
        Some(err) => Err(err),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_workspace(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "mv-ext-drawer-{tag}-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn drawer_crud_and_rename_migration() {
        let ws = temp_workspace("crud");
        let doc = ws.join("notes/guide.md");
        fs::create_dir_all(doc.parent().unwrap()).unwrap();
        fs::write(&doc, "# Guide\n\nClean body.\n").unwrap();

        assert!(list_drawers(&doc, Some(&ws)).unwrap().is_empty());

        let d1 = create_drawer(&doc, Some(&ws), "架构推导", "## 细节\n\n第一版").unwrap();
        let d2 = create_drawer(&doc, Some(&ws), "性能压测", "QPS 10k").unwrap();
        let listed = list_drawers(&doc, Some(&ws)).unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].id, d1.id);
        assert_eq!(listed[1].id, d2.id);

        assert_eq!(
            read_drawer_content(&doc, Some(&ws), &d1.id).unwrap(),
            "## 细节\n\n第一版"
        );
        save_drawer_content(&doc, Some(&ws), &d1.id, "## 细节\n\n第二版").unwrap();
        assert_eq!(
            read_drawer_content(&doc, Some(&ws), &d1.id).unwrap(),
            "## 细节\n\n第二版"
        );

        let renamed = rename_drawer(&doc, Some(&ws), &d1.id, "  核心架构推导  ").unwrap();
        assert_eq!(renamed.title, "核心架构推导");

        // Ensure main document remained untouched byte-for-byte.
        assert_eq!(
            fs::read_to_string(&doc).unwrap(),
            "# Guide\n\nClean body.\n"
        );

        // Rename main document and migrate sidecars.
        let moved = ws.join("notes/guide-v2.md");
        migrate_doc_drawers(&doc, &moved, Some(&ws)).unwrap();
        assert!(list_drawers(&doc, Some(&ws)).unwrap().is_empty());
        assert_eq!(list_drawers(&moved, Some(&ws)).unwrap().len(), 2);

        delete_drawer(&moved, Some(&ws), &d1.id).unwrap();
        delete_drawer(&moved, Some(&ws), &d2.id).unwrap();
        assert!(list_drawers(&moved, Some(&ws)).unwrap().is_empty());

        let _ = fs::remove_dir_all(&ws);
    }

    #[test]
    fn rejects_traversal_ids() {
        let ws = temp_workspace("sec");
        let doc = ws.join("a.md");
        assert!(read_drawer_content(&doc, Some(&ws), "../etc/passwd").is_err());
        assert!(save_drawer_content(&doc, Some(&ws), "..", "x").is_err());
        let _ = fs::remove_dir_all(&ws);
    }

    #[test]
    fn enforces_manifest_file_invariant_and_no_orphan_overwrite() {
        let ws = temp_workspace("inv");
        let doc = ws.join("note.md");
        fs::write(&doc, "# Note\n").unwrap();
        let d = create_drawer_with_id(&doc, Some(&ws), Some("alpha"), "Alpha", "body").unwrap();
        assert_eq!(d.file, "alpha.md");

        let dir = resolve_doc_drawer_dir(&doc, Some(&ws));
        let evil_json = r#"{"schema_version":1,"doc_name":"note.md","drawers":[{"id":"bad","title":"Bad","file":"manifest.json","updated_at_ms":1},{"id":"alpha","title":"Alpha","file":"alpha.md","updated_at_ms":1}]}"#;
        fs::write(dir.join("manifest.json"), evil_json).unwrap();
        let listed = list_drawers(&doc, Some(&ws)).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "alpha");

        fs::write(dir.join("orphan.md"), "precious").unwrap();
        assert!(create_drawer_with_id(&doc, Some(&ws), Some("orphan"), "Orphan", "new").is_err());
        assert_eq!(
            fs::read_to_string(dir.join("orphan.md")).unwrap(),
            "precious"
        );

        let parent_ws = ws.parent().unwrap();
        let local_doc = ws.join("local.md");
        fs::write(&local_doc, "# Local\n").unwrap();
        create_drawer_with_id(&local_doc, None, Some("k1"), "K1", "v1").unwrap();
        let found = list_drawers(&local_doc, Some(parent_ws)).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, "k1");

        let _ = fs::remove_dir_all(&ws);
    }

    #[test]
    fn migrate_folder_drawers_moves_nested_doc_sidecars() {
        let ws = temp_workspace("folder-migrate");
        let old_dir = ws.join("finance");
        let nested_dir = old_dir.join("deep");
        fs::create_dir_all(&nested_dir).unwrap();
        let doc_a = old_dir.join("a.md");
        let doc_b = nested_dir.join("b.markdown");
        fs::write(&doc_a, "# A\n").unwrap();
        fs::write(&doc_b, "# B\n").unwrap();

        create_drawer_with_id(&doc_a, Some(&ws), Some("da"), "A详情", "内容A").unwrap();
        create_drawer_with_id(&doc_b, Some(&ws), Some("db"), "B详情", "内容B").unwrap();

        let new_dir = ws.join("invest");
        fs::rename(&old_dir, &new_dir).unwrap();
        migrate_folder_drawers(&old_dir, &new_dir, Some(&ws)).unwrap();

        let new_a = new_dir.join("a.md");
        let new_b = new_dir.join("deep/b.markdown");
        assert!(list_drawers(&doc_a, Some(&ws)).unwrap().is_empty());
        assert!(list_drawers(&doc_b, Some(&ws)).unwrap().is_empty());
        assert_eq!(
            read_drawer_content(&new_a, Some(&ws), "da").unwrap(),
            "内容A"
        );
        assert_eq!(
            read_drawer_content(&new_b, Some(&ws), "db").unwrap(),
            "内容B"
        );

        let _ = fs::remove_dir_all(&ws);
    }

    #[test]
    fn guards_reserved_ids_case_collisions_bom_and_managed_symlinks() {
        let ws = temp_workspace("guards");
        let doc = ws.join("note.md");
        fs::write(&doc, "# Note\n").unwrap();

        assert!(create_drawer_with_id(&doc, Some(&ws), Some("CON"), "Bad", "x").is_err());
        assert!(create_drawer_with_id(&doc, Some(&ws), Some("nul.md"), "Bad", "x").is_err());
        assert!(parse_drawer_href("drawer:LPT1").is_none());

        create_drawer_with_id(&doc, Some(&ws), Some("MyDrawer"), "Title", "body").unwrap();
        assert!(create_drawer_with_id(&doc, Some(&ws), Some("mydrawer"), "Dup", "body2").is_err());

        // BOM-prefixed manifest still loads cleanly.
        let dir = resolve_doc_drawer_dir(&doc, Some(&ws));
        let manifest_file = dir.join("manifest.json");
        let mut bom_bytes = vec![0xEF, 0xBB, 0xBF];
        bom_bytes.extend(fs::read(&manifest_file).unwrap());
        fs::write(&manifest_file, bom_bytes).unwrap();
        let listed = list_drawers(&doc, Some(&ws)).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "MyDrawer");

        #[cfg(unix)]
        {
            let ws_sym = temp_workspace("symlink-guard");
            let outside = temp_workspace("symlink-target");
            let doc_sym = ws_sym.join("s.md");
            fs::write(&doc_sym, "# S\n").unwrap();
            std::os::unix::fs::symlink(&outside, ws_sym.join(".markverse")).unwrap();
            assert!(create_drawer(&doc_sym, Some(&ws_sym), "Evil", "body").is_err());
            let _ = fs::remove_dir_all(&ws_sym);
            let _ = fs::remove_dir_all(&outside);
        }

        let _ = fs::remove_dir_all(&ws);
    }
}
