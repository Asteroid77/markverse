//! Independent extension configuration stored outside MarkVerse's upstream `appearance.conf`
//! to prevent schema migration conflicts when tracking upstream updates.

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

pub const CONFIG_SCHEMA_VERSION: u32 = 1;
pub const DRAWER_WIDTH_DEFAULT: f32 = 520.0;
pub const DRAWER_WIDTH_MIN: f32 = 360.0;
pub const DRAWER_WIDTH_MAX: f32 = 1600.0;
pub const LEFT_DRAWER_HEIGHT_DEFAULT: f32 = 200.0;
pub const LEFT_DRAWER_HEIGHT_MIN: f32 = 96.0;
pub const LEFT_DRAWER_HEIGHT_MAX: f32 = 640.0;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExtConfig {
    pub schema_version: u32,
    /// Remembered floating drawer width in DIP for normal (non-90%) mode.
    pub drawer_width: f32,
    /// When expanded to 90% immersive width, whether the inner editor uses full width
    /// instead of a centered comfortable reading measure.
    pub drawer_expanded_full_width: bool,
    /// Whether unmarked prose words matching the glossary are automatically styled as capsules.
    pub auto_highlight_glossary: bool,
    /// Remembered height in DIP for the left-rail "抽屉区" section below "正文区".
    pub left_drawer_section_height: f32,
    /// Whether the left-rail "抽屉区" section is collapsed to a compact bottom header bar.
    pub left_drawer_section_collapsed: bool,
    /// Whether multi-column tables automatically morph into vertical stacked cards in narrow containers.
    pub responsive_table_cards: bool,
}

impl Default for ExtConfig {
    fn default() -> Self {
        Self {
            schema_version: CONFIG_SCHEMA_VERSION,
            drawer_width: DRAWER_WIDTH_DEFAULT,
            drawer_expanded_full_width: false,
            auto_highlight_glossary: false,
            left_drawer_section_height: LEFT_DRAWER_HEIGHT_DEFAULT,
            left_drawer_section_collapsed: false,
            responsive_table_cards: true,
        }
    }
}

impl ExtConfig {
    /// Normalize and clamp persisted values at the external boundary.
    pub fn normalized(mut self) -> Self {
        self.schema_version = CONFIG_SCHEMA_VERSION;
        if !self.drawer_width.is_finite() {
            self.drawer_width = DRAWER_WIDTH_DEFAULT;
        } else {
            self.drawer_width = self.drawer_width.clamp(DRAWER_WIDTH_MIN, DRAWER_WIDTH_MAX);
        }
        if !self.left_drawer_section_height.is_finite() {
            self.left_drawer_section_height = LEFT_DRAWER_HEIGHT_DEFAULT;
        } else {
            self.left_drawer_section_height = self
                .left_drawer_section_height
                .clamp(LEFT_DRAWER_HEIGHT_MIN, LEFT_DRAWER_HEIGHT_MAX);
        }
        self
    }
}

/// Resolve platform configuration directory for MarkVerse extensions (`~/.config/MarkVerse`).
pub fn default_config_dir() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME")
            .map(|h| PathBuf::from(h).join("Library/Application Support/MarkVerse"))
    }
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("APPDATA").map(|d| PathBuf::from(d).join("MarkVerse"))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME")
            && !xdg.is_empty()
        {
            return Some(PathBuf::from(xdg).join("MarkVerse"));
        }
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config/MarkVerse"))
    }
}

pub fn default_config_path() -> Option<PathBuf> {
    default_config_dir().map(|d| d.join("ext-knowledge.json"))
}

pub fn default_global_glossary_path() -> Option<PathBuf> {
    default_config_dir().map(|d| d.join("ext-glossary.md"))
}

/// Load config from disk; returns defaults if missing, corrupt, or from an unknown future schema.
pub fn load_config(path: &Path) -> ExtConfig {
    let Ok(bytes) = fs::read(path) else {
        return ExtConfig::default();
    };
    let Ok(raw) = serde_json::from_slice::<ExtConfig>(&bytes) else {
        return ExtConfig::default();
    };
    if raw.schema_version > CONFIG_SCHEMA_VERSION {
        return ExtConfig::default();
    }
    raw.normalized()
}

/// Atomically persist config via sibling temporary file + rename.
pub fn save_config(path: &Path, config: &ExtConfig) -> Result<(), String> {
    let normalized = config.clone().normalized();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create config dir failed: {e}"))?;
    }
    let json = serde_json::to_vec_pretty(&normalized)
        .map_err(|e| format!("serialize ext config failed: {e}"))?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, json).map_err(|e| format!("write temp ext config failed: {e}"))?;
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("commit ext config failed: {e}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_roundtrip_and_clamp() {
        let dir = std::env::temp_dir().join(format!(
            "mv-ext-cfg-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = dir.join("ext-knowledge.json");
        let cfg = ExtConfig {
            schema_version: 1,
            drawer_width: 99999.0,
            drawer_expanded_full_width: true,
            auto_highlight_glossary: true,
            left_drawer_section_height: 12.0,
            left_drawer_section_collapsed: true,
            responsive_table_cards: false,
        };
        save_config(&path, &cfg).unwrap();
        let loaded = load_config(&path);
        assert_eq!(loaded.drawer_width, DRAWER_WIDTH_MAX);
        assert!(loaded.drawer_expanded_full_width);
        assert!(loaded.auto_highlight_glossary);
        assert_eq!(loaded.left_drawer_section_height, LEFT_DRAWER_HEIGHT_MIN);
        assert!(loaded.left_drawer_section_collapsed);
        assert!(!loaded.responsive_table_cards);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_config_missing_new_fields_uses_safe_defaults() {
        let dir = std::env::temp_dir().join(format!(
            "mv-ext-cfg-legacy-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("ext-knowledge.json");
        fs::write(&path, r#"{"schema_version": 1, "drawer_width": 560.0}"#).unwrap();
        let loaded = load_config(&path);
        assert_eq!(loaded.drawer_width, 560.0);
        assert_eq!(
            loaded.left_drawer_section_height,
            LEFT_DRAWER_HEIGHT_DEFAULT
        );
        assert!(!loaded.left_drawer_section_collapsed);
        assert!(loaded.responsive_table_cards);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unknown_future_schema_falls_back_safely() {
        let dir = std::env::temp_dir().join(format!(
            "mv-ext-cfg-future-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("ext-knowledge.json");
        fs::write(&path, r#"{"schema_version": 99, "drawer_width": 600.0}"#).unwrap();
        let loaded = load_config(&path);
        assert_eq!(loaded, ExtConfig::default());
        let _ = fs::remove_dir_all(&dir);
    }
}
