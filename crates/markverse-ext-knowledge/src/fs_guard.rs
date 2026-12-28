//! Shared filesystem safety and normalization helpers for `markverse-ext-knowledge`.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Strip a leading UTF-8 BOM (`EF BB BF`) from raw file bytes before JSON parsing.
pub(crate) fn strip_utf8_bom_bytes(bytes: &[u8]) -> &[u8] {
    bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes)
}

/// Strip a leading UTF-8 BOM (`\u{FEFF}`) from a decoded UTF-8 string.
pub(crate) fn strip_utf8_bom_str(s: &str) -> &str {
    s.strip_prefix('\u{FEFF}').unwrap_or(s)
}

/// Reject Windows reserved device filenames (`CON`, `PRN`, `AUX`, `NUL`, `COM1`–`COM9`,
/// `LPT1`–`LPT9`, with or without extensions) so sidecar IDs stay portable across OSes.
pub(crate) fn is_windows_reserved_stem(id: &str) -> bool {
    let stem = id.split('.').next().unwrap_or(id);
    matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// Verify that `target` and every existing ancestor starting from the extension-managed
/// directory root (e.g. `.markverse` or `MarkVerse`) is not a symlink.
///
/// Deliberately stops above OS/user root directories (like `/var` -> `/private/var` on macOS
/// or symlinked `/home` mounts) while blocking any symlink planted inside sidecar/config folders.
pub(crate) fn reject_managed_symlinks(target: &Path) -> Result<(), String> {
    // Walk up to locate the extension-managed boundary (`.markverse` or `MarkVerse`).
    // If found, validate every path component from that boundary down to `target` (inclusive),
    // stopping above OS/user ancestors (such as `/tmp -> /private/tmp` on macOS).
    // If no managed ancestor exists (e.g. direct temp paths in unit tests), only validate `target`.
    let mut chain: Vec<PathBuf> = Vec::new();
    let mut cur = Some(target);
    let mut hit_managed = false;
    while let Some(p) = cur {
        chain.push(p.to_path_buf());
        if let Some(name) = p.file_name().and_then(|n| n.to_str())
            && (name == ".markverse" || name == "MarkVerse")
        {
            hit_managed = true;
            break;
        }
        cur = p.parent().filter(|parent| !parent.as_os_str().is_empty());
    }
    if !hit_managed {
        chain.truncate(1);
    }
    for p in chain.into_iter().rev() {
        if let Ok(meta) = fs::symlink_metadata(&p)
            && meta.file_type().is_symlink()
        {
            return Err(format!(
                "refusing to traverse symlinked path component '{}'",
                p.display()
            ));
        }
    }
    Ok(())
}
