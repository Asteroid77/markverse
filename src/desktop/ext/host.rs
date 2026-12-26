//! `ExtHost`: unified state coordinator for sidecar drawers, floating editor overlay,
//! glossary index cache, term hover/pin popover, and custom glossary management modal.

use super::TermHit;
use crate::desktop::workbench::Workbench;
use crate::desktop::writer::{COLUMN_FULL_SENTINEL, Changed, Writer};
use gpui_kit::{
    component::input::{InputEvent, InputState},
    *,
};
use markverse_ext_knowledge::{
    config::{
        DRAWER_WIDTH_DEFAULT, DRAWER_WIDTH_MAX, DRAWER_WIDTH_MIN, ExtConfig,
        LEFT_DRAWER_HEIGHT_DEFAULT, LEFT_DRAWER_HEIGHT_MAX, LEFT_DRAWER_HEIGHT_MIN,
        default_config_path, default_global_glossary_path, load_config, save_config,
    },
    drawer_store::{
        DrawerMeta, create_drawer, create_drawer_with_id, delete_drawer, generate_drawer_id,
        list_drawers, migrate_doc_drawers, normalize_drawer_title, read_drawer_content,
        rename_drawer, save_drawer_content,
    },
    glossary::{
        GlossaryIndex, ResolvedTerm, TermEntry, TermScope, delete_term_from_file, format_term_href,
        load_glossary_file, parse_glossary_markdown, remove_term_from_markdown, save_term_to_file,
        upsert_term_in_markdown, workspace_glossary_path,
    },
};
use std::{
    collections::HashMap,
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

const DRAWER_SAVE_DEBOUNCE_MS: u64 = 350;
const GLOSSARY_DOC_DEBOUNCE_MS: u64 = 600;
const TERM_HOVER_DELAY_MS: u64 = 160;
const TERM_LEAVE_GRACE_MS: u64 = 140;

#[derive(Clone, Debug)]
pub(super) struct TermPopoverState {
    pub hit: TermHit,
    pub from_drawer: bool,
    pub visible: bool,
    pub pinned: bool,
    pub pointer_inside_popover: bool,
    pub copied: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ActiveDocKey {
    tab_id: usize,
    doc_path: Option<PathBuf>,
    workspace_root: Option<PathBuf>,
}

pub(crate) struct ExtHost {
    pub(super) config: ExtConfig,
    config_path: Option<PathBuf>,
    global_glossary_path: Option<PathBuf>,

    // Active document context for sidecar drawers.
    active_doc: Option<ActiveDocKey>,
    pub(super) drawers: Vec<DrawerMeta>,
    /// In-memory sidecar drawers for unsaved draft tabs until they receive a disk path.
    memory_drawers: HashMap<usize, Vec<(DrawerMeta, String)>>,

    // Floating right-side drawer editor state.
    pub(super) open_drawer_id: Option<String>,
    pub(super) drawer_writer: Option<Entity<Writer>>,
    _drawer_writer_sub: Option<Subscription>,
    pub(super) drawer_title_input: Entity<InputState>,
    _drawer_title_sub: Subscription,
    pub(super) drawer_expanded_90: bool,
    pub(super) drawer_resizing: bool,
    pub(super) drawer_resize_hover: bool,
    pub(super) drawer_resize_anchor: Option<(f32, f32)>,
    pub(super) left_split_resizing: bool,
    pub(super) left_split_hover: bool,
    pub(super) left_split_anchor: Option<(f32, f32)>,
    pub(crate) last_viewport_h: f32,
    pub(super) drawer_dirty: bool,
    pub(super) drawer_last_saved_rev: u64,
    pub(super) drawer_save_gen: u64,
    pub(super) drawer_status_text: Option<SharedString>,
    pub(super) drawer_delete_confirm: Option<(String, String)>,
    pub(super) drawer_last_outside_closed: Option<(String, std::time::Instant)>,
    pub(super) drawer_list_scroll: ScrollHandle,
    pub(super) drawer_focus: FocusHandle,

    // Glossary & term capsule state.
    pub(super) glossary: Arc<GlossaryIndex>,
    cached_ws_terms: Vec<TermEntry>,
    cached_global_terms: Vec<TermEntry>,
    glossary_debounce_gen: u64,
    pub(super) term_popover: Option<TermPopoverState>,
    hover_gen: u64,

    // Custom glossary management / "Set as Term" modal state.
    pub(super) glossary_modal_open: bool,
    pub(super) glossary_modal_focus: FocusHandle,
    pub(super) glossary_search_input: Entity<InputState>,
    pub(super) glossary_term_input: Entity<InputState>,
    pub(super) glossary_def_input: Entity<InputState>,
    pub(super) glossary_list_scroll: ScrollHandle,
    pub(super) glossary_target_scope: TermScope,
    pub(super) glossary_editing_original: Option<(String, TermScope)>,
    pub(super) glossary_apply_selection: Option<Range<usize>>,
    pub(super) glossary_from_drawer: bool,
    pub(super) glossary_delete_confirm: Option<(String, TermScope)>,
    pub(super) glossary_error: Option<SharedString>,
    pub(super) glossary_modal_tab_id: Option<usize>,
}

impl ExtHost {
    pub(crate) fn new(ephemeral: bool, window: &mut Window, cx: &mut Context<Workbench>) -> Self {
        let config_path = (!ephemeral).then(default_config_path).flatten();
        let global_glossary_path = (!ephemeral).then(default_global_glossary_path).flatten();
        let config = config_path.as_deref().map(load_config).unwrap_or_default();

        let drawer_title_input = cx.new(|cx| InputState::new(window, cx).placeholder("抽屉标题"));
        let drawer_title_sub =
            cx.subscribe_in(&drawer_title_input, window, |wb, _, ev, w, c| match ev {
                InputEvent::PressEnter { .. } | InputEvent::Blur => {
                    wb.ext_commit_drawer_title(w, c);
                }
                _ => {}
            });

        let glossary_search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("搜索术语或解释…"));
        let glossary_term_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("例如：GPUI"));
        let glossary_def_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("输入精简解释…"));

        let global_entries = global_glossary_path
            .as_deref()
            .map(|p| load_glossary_file(p, TermScope::Global))
            .unwrap_or_default();
        let glossary = Arc::new(GlossaryIndex::build(
            Vec::new(),
            Vec::new(),
            global_entries.clone(),
        ));

        Self {
            config,
            config_path,
            global_glossary_path,
            active_doc: None,
            drawers: Vec::new(),
            memory_drawers: HashMap::new(),
            open_drawer_id: None,
            drawer_writer: None,
            _drawer_writer_sub: None,
            drawer_title_input,
            _drawer_title_sub: drawer_title_sub,
            drawer_expanded_90: false,
            drawer_resizing: false,
            drawer_resize_hover: false,
            drawer_resize_anchor: None,
            left_split_resizing: false,
            left_split_hover: false,
            left_split_anchor: None,
            last_viewport_h: 760.0,
            drawer_dirty: false,
            drawer_last_saved_rev: 0,
            drawer_save_gen: 0,
            drawer_status_text: None,
            drawer_delete_confirm: None,
            drawer_last_outside_closed: None,
            drawer_list_scroll: ScrollHandle::new(),
            drawer_focus: cx.focus_handle(),
            glossary,
            cached_ws_terms: Vec::new(),
            cached_global_terms: global_entries,
            glossary_debounce_gen: 0,
            term_popover: None,
            hover_gen: 0,
            glossary_modal_open: false,
            glossary_modal_focus: cx.focus_handle(),
            glossary_search_input,
            glossary_term_input,
            glossary_def_input,
            glossary_list_scroll: ScrollHandle::new(),
            glossary_target_scope: TermScope::Document,
            glossary_editing_original: None,
            glossary_apply_selection: None,
            glossary_from_drawer: false,
            glossary_delete_confirm: None,
            glossary_error: None,
            glossary_modal_tab_id: None,
        }
    }

    pub(crate) fn is_resizing(&self) -> bool {
        self.drawer_resizing
    }

    pub(crate) fn is_split_resizing(&self) -> bool {
        self.left_split_resizing
    }

    pub(crate) fn max_left_drawer_height(&self, viewport_h: f32) -> f32 {
        let avail_rail_h = (viewport_h - 120.0).max(200.0);
        (avail_rail_h * 0.65).clamp(LEFT_DRAWER_HEIGHT_MIN, LEFT_DRAWER_HEIGHT_MAX)
    }

    pub(crate) fn effective_left_drawer_height(&self, is_empty: bool) -> f32 {
        let max_h = self.max_left_drawer_height(self.last_viewport_h);
        if is_empty {
            self.config
                .left_drawer_section_height
                .min(132.0)
                .clamp(LEFT_DRAWER_HEIGHT_MIN, max_h)
        } else {
            self.config
                .left_drawer_section_height
                .clamp(LEFT_DRAWER_HEIGHT_MIN, max_h)
        }
    }

    pub(crate) fn glossary(&self) -> Arc<GlossaryIndex> {
        Arc::clone(&self.glossary)
    }

    pub(crate) fn auto_highlight_glossary(&self) -> bool {
        self.config.auto_highlight_glossary
    }

    pub(crate) fn responsive_table_cards(&self) -> bool {
        self.config.responsive_table_cards
    }

    fn persist_config(&self) {
        if let Some(ref path) = self.config_path {
            let _ = save_config(path, &self.config);
        }
    }

    pub(crate) fn effective_drawer_width(&self, viewport_w: f32) -> f32 {
        if self.drawer_expanded_90 {
            (viewport_w * 0.90).clamp(DRAWER_WIDTH_MIN, (viewport_w - 32.0).max(DRAWER_WIDTH_MIN))
        } else {
            let max_normal = (viewport_w * 0.78).clamp(DRAWER_WIDTH_MIN, DRAWER_WIDTH_MAX);
            self.config.drawer_width.clamp(DRAWER_WIDTH_MIN, max_normal)
        }
    }
}

/// Extension host methods attached to `Workbench` so all upstream hooks remain 1-line calls.
impl Workbench {
    /// Whether the given untitled tab holds any in-memory draft drawers.
    pub(in crate::desktop) fn ext_tab_has_memory_drawers(&self, tab_id: usize) -> bool {
        self.ext_host
            .memory_drawers
            .get(&tab_id)
            .is_some_and(|v| !v.is_empty())
    }

    /// Update only the open drawer Writer's palette when theme/dark-mode changes.
    pub(in crate::desktop) fn ext_sync_drawer_palette(&mut self, cx: &mut Context<Self>) {
        let p = self.p();
        if let Some(ref dw) = self.ext_host.drawer_writer {
            dw.update(cx, |wr, c| {
                wr.palette = p;
                c.notify();
            });
        }
    }

    /// Migrate in-memory draft drawers for `tab_id` when that tab is saved to disk for the first time.
    /// Works even if the user switched to another tab while the save was in flight, preserves original IDs,
    /// and retains any failed items in memory for safe retry.
    pub(in crate::desktop) fn ext_on_tab_saved(
        &mut self,
        tab_id: usize,
        prev_path: Option<&Path>,
        new_path: &Path,
        cx: &mut Context<Self>,
    ) {
        if prev_path.is_none() {
            // Flush current drawer into memory first if it belongs to this tab.
            if self
                .ext_host
                .active_doc
                .as_ref()
                .is_some_and(|k| k.tab_id == tab_id)
            {
                let _ = self.ext_flush_drawer_now(cx);
            }
            if let Some(mem_list) = self.ext_host.memory_drawers.get(&tab_id).cloned()
                && !mem_list.is_empty()
            {
                let ws = self.folder.as_deref();
                let mut remaining = Vec::new();
                let mut first_err: Option<String> = None;
                for (meta, content) in mem_list {
                    match create_drawer_with_id(new_path, ws, Some(&meta.id), &meta.title, &content)
                    {
                        Ok(_) => {}
                        Err(err) => {
                            if first_err.is_none() {
                                first_err = Some(err);
                            }
                            remaining.push((meta, content));
                        }
                    }
                }
                if remaining.is_empty() {
                    self.ext_host.memory_drawers.remove(&tab_id);
                } else {
                    self.ext_host.memory_drawers.insert(tab_id, remaining);
                    if let Some(err) = first_err {
                        self.notice =
                            Some(format!("部分草稿抽屉落盘失败（已保留在内存中）：{err}"));
                    }
                }
                // Keep active drawer open seamlessly bound by exact ID on the new disk path.
                if let Some(ref mut cur) = self.ext_host.active_doc
                    && cur.tab_id == tab_id
                {
                    cur.doc_path = Some(new_path.to_path_buf());
                    cur.workspace_root = self.folder.clone();
                    self.ext_reload_drawers_list();
                }
            }
        }
        self.ext_sync_active_context(cx);
    }

    /// Synchronize extension context whenever active tab, document path, or workspace changes.
    pub(in crate::desktop) fn ext_sync_active_context(&mut self, cx: &mut Context<Self>) {
        let next_key = self.active_tab().map(|t| ActiveDocKey {
            tab_id: t.id,
            doc_path: t.path.clone(),
            workspace_root: self.folder.clone(),
        });

        let key_changed = self.ext_host.active_doc != next_key;
        if key_changed {
            // Flush any unsaved edits in the currently open drawer before switching documents.
            let flush_ok = self.ext_flush_drawer_now(cx).is_ok();
            self.ext_clear_term_popover(cx);
            self.ext_host.glossary_modal_open = false;
            self.ext_host.glossary_delete_confirm = None;
            self.ext_host.glossary_apply_selection = None;

            let same_tab_rebound = match (&self.ext_host.active_doc, &next_key) {
                (Some(prev), Some(next)) => prev.tab_id == next.tab_id,
                _ => false,
            };

            if !flush_ok {
                // Save failed: keep drawer_writer & dirty flag alive so edits are never silently discarded.
                self.ext_host.active_doc = next_key;
                self.ext_reload_drawers_list();
            } else if same_tab_rebound {
                // Same tab path/workspace updated (e.g. saved or renamed): preserve open drawer by exact ID.
                self.ext_host.active_doc = next_key;
                self.ext_reload_drawers_list();
                if let Some(ref open_id) = self.ext_host.open_drawer_id
                    && !self.ext_host.drawers.iter().any(|d| &d.id == open_id)
                {
                    self.ext_host.open_drawer_id = None;
                    self.ext_host.drawer_writer = None;
                    self.ext_host._drawer_writer_sub = None;
                    self.ext_host.drawer_expanded_90 = false;
                    self.ext_host.drawer_dirty = false;
                }
            } else {
                // Switched to a different tab or document: close floating drawer cleanly.
                self.ext_host.open_drawer_id = None;
                self.ext_host.drawer_writer = None;
                self.ext_host._drawer_writer_sub = None;
                self.ext_host.drawer_expanded_90 = false;
                self.ext_host.drawer_dirty = false;
                self.ext_host.drawer_status_text = None;
                self.ext_host.drawer_delete_confirm = None;
                self.ext_host.active_doc = next_key;
                self.ext_reload_drawers_list();
            }
        }

        self.ext_refresh_glossary(cx);
    }

    /// Clean up in-memory draft drawers when a tab is closed (flushes before discarding).
    pub(in crate::desktop) fn ext_on_tab_closed(&mut self, tab_id: usize, cx: &mut Context<Self>) {
        if self
            .ext_host
            .active_doc
            .as_ref()
            .is_some_and(|k| k.tab_id == tab_id)
        {
            let _ = self.ext_flush_drawer_now(cx);
        }
        self.ext_host.memory_drawers.remove(&tab_id);
        self.ext_sync_active_context(cx);
    }

    /// Migrate sidecar drawer directory when a file is renamed inside MarkVerse.
    /// Caller should flush any pending drawer edits before mutating `tab.path`.
    pub(in crate::desktop) fn ext_on_file_renamed(
        &mut self,
        old_path: &Path,
        new_path: &Path,
        cx: &mut Context<Self>,
    ) {
        if let Err(err) = migrate_doc_drawers(old_path, new_path, self.folder.as_deref()) {
            self.notice = Some(format!("抽屉伴生目录迁移失败：{err}"));
        }
        self.ext_sync_active_context(cx);
    }

    /// Reload workspace & global glossary files from disk into memory cache (cold path).
    fn ext_reload_external_glossaries(&mut self) -> bool {
        let next_ws = self
            .folder
            .as_deref()
            .map(|f| load_glossary_file(&workspace_glossary_path(f), TermScope::Workspace))
            .unwrap_or_default();
        let next_global = self
            .ext_host
            .global_glossary_path
            .as_deref()
            .map(|p| load_glossary_file(p, TermScope::Global))
            .unwrap_or_default();
        let changed = self.ext_host.cached_ws_terms != next_ws
            || self.ext_host.cached_global_terms != next_global;
        if changed {
            self.ext_host.cached_ws_terms = next_ws;
            self.ext_host.cached_global_terms = next_global;
        }
        changed
    }

    /// Schedule a debounced document-only glossary rebuild (0 disk I/O) on text edits.
    pub(in crate::desktop) fn ext_schedule_doc_glossary_refresh(&mut self, cx: &mut Context<Self>) {
        self.ext_host.glossary_debounce_gen = self.ext_host.glossary_debounce_gen.wrapping_add(1);
        let epoch = self.ext_host.glossary_debounce_gen;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(GLOSSARY_DOC_DEBOUNCE_MS))
                .await;
            let _ = this.update(cx, |wb, c| {
                if wb.ext_host.glossary_debounce_gen == epoch {
                    wb.ext_rebuild_glossary_from_cache(c);
                }
            });
        })
        .detach();
    }

    /// Re-parse merged glossary (`Document > Workspace > Global`) reloading external files first.
    pub(in crate::desktop) fn ext_refresh_glossary(&mut self, cx: &mut Context<Self>) {
        self.ext_reload_external_glossaries();
        self.ext_rebuild_glossary_from_cache(cx);
    }

    /// Rebuild merged glossary using cached workspace/global terms (zero disk I/O).
    fn ext_rebuild_glossary_from_cache(&mut self, cx: &mut Context<Self>) {
        let doc_entries = self
            .active_writer()
            .map(|w| {
                let raw = w.update(cx, |wr, _| wr.source_text());
                if raw.contains("*[") || raw.contains(":::term{") || raw.contains("- **") {
                    parse_glossary_markdown(&raw, TermScope::Document)
                } else {
                    Vec::new()
                }
            })
            .unwrap_or_default();

        let next = Arc::new(GlossaryIndex::build(
            doc_entries,
            self.ext_host.cached_ws_terms.clone(),
            self.ext_host.cached_global_terms.clone(),
        ));
        let changed = *self.ext_host.glossary != *next;
        if changed {
            self.ext_host.glossary = next;
        }

        let auto = self.ext_host.config.auto_highlight_glossary;
        let idx = Arc::clone(&self.ext_host.glossary);
        for tab in &self.tabs {
            let needs_update = {
                let r = tab.writer.read(cx);
                changed
                    || r.ext_auto_highlight_glossary != auto
                    || !Arc::ptr_eq(&r.ext_glossary, &idx)
            };
            if needs_update {
                tab.writer.update(cx, |w, c| {
                    w.ext_glossary = Arc::clone(&idx);
                    w.ext_auto_highlight_glossary = auto;
                    c.notify();
                });
            }
        }
        if let Some(ref dw) = self.ext_host.drawer_writer {
            let needs_update = {
                let r = dw.read(cx);
                changed
                    || r.ext_auto_highlight_glossary != auto
                    || !Arc::ptr_eq(&r.ext_glossary, &idx)
            };
            if needs_update {
                dw.update(cx, |w, c| {
                    w.ext_glossary = Arc::clone(&idx);
                    w.ext_auto_highlight_glossary = auto;
                    c.notify();
                });
            }
        }
    }

    /// Sync MarkVerse theme/font/typography preferences into the embedded drawer `Writer`.
    pub(in crate::desktop) fn ext_sync_drawer_writer_prefs(&mut self, cx: &mut Context<Self>) {
        let Some(ref dw) = self.ext_host.drawer_writer else {
            return;
        };
        let p = self.p();
        let lh = f32::from(self.prefs.line_height_x100) / 100.;
        let code_size = f32::from(self.prefs.code_size);
        let code_ligatures = self.prefs.code_ligatures;
        let prose_font = self.prefs.prose_font;
        let prose_font_family = self.prefs.prose_font_family.clone();
        let code_font_family = self.prefs.code_font_family.clone();
        let auto_pairs = self.prefs.auto_pairs;
        let tab_size = self.prefs.tab_size;
        let load_remote_images = self.prefs.media.load_remote_images;
        let language = self.prefs.language;
        let drawer_col = if self.ext_host.drawer_expanded_90 {
            if self.ext_host.config.drawer_expanded_full_width {
                COLUMN_FULL_SENTINEL
            } else {
                720.0
            }
        } else {
            COLUMN_FULL_SENTINEL
        };
        let idx = Arc::clone(&self.ext_host.glossary);
        let auto = self.ext_host.config.auto_highlight_glossary;
        let responsive_tables = self.ext_host.config.responsive_table_cards;
        let est_drawer_w = self
            .ext_host
            .effective_drawer_width(self.last_viewport_w.max(640.0));
        dw.update(cx, |writer, c| {
            writer.palette = p;
            writer.prose_size = self.prose;
            writer.line_height_ratio = lh;
            writer.code_size = code_size;
            writer.code_ligatures = code_ligatures;
            writer.ai_enabled = false;
            writer.ai_speech_enabled = false;
            writer.language = language;
            writer.column = drawer_col;
            writer.table_auto_width = self.prefs.table_auto_width;
            writer.serif = self.serif;
            writer.prose_font = prose_font;
            writer.prose_font_family = prose_font_family;
            writer.code_font_family = code_font_family;
            writer.auto_pairs = auto_pairs;
            writer.prose.set_auto_pairs(auto_pairs);
            writer.tab_size = tab_size;
            writer.paragraph_focus = false;
            writer.typewriter = false;
            writer.load_remote_images = load_remote_images;
            writer.ext_glossary = idx;
            writer.ext_auto_highlight_glossary = auto;
            writer.ext_responsive_table_cards = responsive_tables;
            writer.ext_container_width_hint = Some(est_drawer_w);
            c.notify();
        });
    }

    /// Refresh sidecar drawers & glossary from disk when the window regains focus
    /// (skipped if the open drawer currently has unsaved in-memory edits).
    pub(in crate::desktop) fn ext_reload_from_disk_if_idle(&mut self, cx: &mut Context<Self>) {
        let mut any_changed = false;
        if !self.ext_host.drawer_dirty {
            let prev = self.ext_host.drawers.clone();
            self.ext_reload_drawers_list();
            if self.ext_host.drawers != prev {
                any_changed = true;
            }
        }
        if self.ext_reload_external_glossaries() {
            self.ext_rebuild_glossary_from_cache(cx);
            any_changed = true;
        }
        if any_changed {
            cx.notify();
        }
    }

    fn ext_reload_drawers_list(&mut self) {
        let Some(ref key) = self.ext_host.active_doc else {
            self.ext_host.drawers.clear();
            return;
        };
        if let Some(ref doc_path) = key.doc_path {
            match list_drawers(doc_path, key.workspace_root.as_deref()) {
                Ok(list) => self.ext_host.drawers = list,
                Err(err) => {
                    self.ext_host.drawers.clear();
                    self.notice = Some(format!("读取抽屉列表失败：{err}"));
                }
            }
        } else {
            self.ext_host.drawers = self
                .ext_host
                .memory_drawers
                .get(&key.tab_id)
                .map(|v| v.iter().map(|(m, _)| m.clone()).collect())
                .unwrap_or_default();
        }
    }

    pub(in crate::desktop) fn ext_create_and_open_drawer(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ext_sync_active_context(cx);
        let Some(key) = self.ext_host.active_doc.clone() else {
            return;
        };
        let next_num = self.ext_host.drawers.len() + 1;
        let default_title = format!("详细说明 {next_num}");
        let created = if let Some(ref doc_path) = key.doc_path {
            match create_drawer(doc_path, key.workspace_root.as_deref(), &default_title, "") {
                Ok(meta) => meta,
                Err(err) => {
                    self.notice = Some(format!("新建抽屉失败：{err}"));
                    cx.notify();
                    return;
                }
            }
        } else {
            let list = self.ext_host.memory_drawers.entry(key.tab_id).or_default();
            let existing: Vec<DrawerMeta> = list.iter().map(|(m, _)| m.clone()).collect();
            let id = generate_drawer_id(&existing);
            let meta = DrawerMeta {
                id: id.clone(),
                title: default_title,
                file: format!("{id}.md"),
                updated_at_ms: 0,
            };
            list.push((meta.clone(), String::new()));
            meta
        };
        self.ext_reload_drawers_list();
        self.ext_open_drawer(&created.id, w, cx);
    }

    /// Open an existing drawer by semantic `id` (from `[text](drawer:<id>)`), or create it on demand.
    pub(in crate::desktop) fn ext_open_or_create_drawer_by_id(
        &mut self,
        drawer_id: &str,
        fallback_title: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ext_sync_active_context(cx);
        if self.ext_host.drawers.iter().any(|d| d.id == drawer_id) {
            self.ext_open_drawer(drawer_id, w, cx);
            return;
        }
        let Some(key) = self.ext_host.active_doc.clone() else {
            return;
        };
        let title = if fallback_title.trim().is_empty() {
            drawer_id
        } else {
            fallback_title
        };
        let created = if let Some(ref doc_path) = key.doc_path {
            match create_drawer_with_id(
                doc_path,
                key.workspace_root.as_deref(),
                Some(drawer_id),
                title,
                "",
            ) {
                Ok(meta) => meta,
                Err(err) => {
                    self.notice = Some(format!("创建抽屉失败：{err}"));
                    cx.notify();
                    return;
                }
            }
        } else {
            let list = self.ext_host.memory_drawers.entry(key.tab_id).or_default();
            let meta = DrawerMeta {
                id: drawer_id.to_owned(),
                title: normalize_drawer_title(title),
                file: format!("{drawer_id}.md"),
                updated_at_ms: 0,
            };
            list.push((meta.clone(), String::new()));
            meta
        };
        self.ext_reload_drawers_list();
        self.ext_open_drawer(&created.id, w, cx);
    }

    pub(in crate::desktop) fn ext_open_drawer(
        &mut self,
        drawer_id: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ext_host.drawer_last_outside_closed = None;
        if self.ext_host.open_drawer_id.as_deref() == Some(drawer_id)
            && let Some(ref dw) = self.ext_host.drawer_writer
        {
            dw.update(cx, |wr, c| wr.focus(w, c));
            return;
        }
        if self.ext_flush_drawer_now(cx).is_err() {
            return;
        }
        self.ext_clear_term_popover(cx);
        let Some(key) = self.ext_host.active_doc.clone() else {
            return;
        };
        let Some(meta) = self
            .ext_host
            .drawers
            .iter()
            .find(|d| d.id == drawer_id)
            .cloned()
        else {
            return;
        };

        let content = if let Some(ref doc_path) = key.doc_path {
            match read_drawer_content(doc_path, key.workspace_root.as_deref(), drawer_id) {
                Ok(text) => text,
                Err(err) => {
                    self.notice = Some(format!("打开抽屉失败：{err}"));
                    cx.notify();
                    return;
                }
            }
        } else {
            self.ext_host
                .memory_drawers
                .get(&key.tab_id)
                .and_then(|v| v.iter().find(|(m, _)| m.id == drawer_id))
                .map(|(_, body)| body.clone())
                .unwrap_or_default()
        };

        let p = self.p();
        let base_dir = key
            .doc_path
            .as_ref()
            .and_then(|dp| dp.parent().map(PathBuf::from))
            .or_else(|| self.folder.clone());
        let image_cache = self.image_cache.clone();

        let writer = cx.new(|c| Writer::new(content, p, c));
        writer.update(cx, |wr, _| {
            wr.read_only = false;
            wr.base_dir = base_dir;
            wr.image_cache = image_cache;
        });

        let initial_rev = writer.read(cx).editor.document.revision();
        let sub = cx.subscribe_in(&writer, w, |wb, entity, ev, w, c| match ev {
            Changed::Text => {
                let rev = entity.read(c).editor.document.revision();
                if rev != wb.ext_host.drawer_last_saved_rev {
                    wb.ext_schedule_drawer_save(c);
                }
            }
            Changed::HoverTerm(hit) => {
                wb.ext_on_term_hover_from(hit.clone(), true, c);
            }
            Changed::ClickTerm(hit) => {
                wb.ext_on_term_click_from(hit.clone(), true, c);
            }
            Changed::OpenDrawerLink { id, title } => {
                wb.ext_open_or_create_drawer_by_id(id, title, w, c);
            }
            Changed::CreateTermFromSelection => {
                wb.ext_open_glossary_modal_for_selection_from(true, w, c);
            }
            _ => {}
        });

        self.ext_host.open_drawer_id = Some(meta.id.clone());
        self.ext_host.drawer_writer = Some(writer.clone());
        self.ext_host._drawer_writer_sub = Some(sub);
        self.ext_host.drawer_dirty = false;
        self.ext_host.drawer_last_saved_rev = initial_rev;
        self.ext_host.drawer_status_text = Some(if key.doc_path.is_some() {
            "已同步".into()
        } else {
            "草稿内存态（主文档保存后落盘）".into()
        });
        self.ext_host
            .drawer_title_input
            .update(cx, |s, c| s.set_value(meta.title.clone(), w, c));
        self.ext_sync_drawer_writer_prefs(cx);
        writer.update(cx, |wr, c| wr.focus(w, c));
        cx.notify();
    }

    /// Handle clicking a row in the left-rail "抽屉区": if the click targeted the
    /// drawer that was just auto-dismissed in the capture phase of this same click,
    /// treat it as a clean toggle-close without reloading the file from disk.
    pub(in crate::desktop) fn ext_toggle_or_open_drawer_from_list(
        &mut self,
        drawer_id: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((closed_id, closed_at)) = self.ext_host.drawer_last_outside_closed.take()
            && closed_id == drawer_id
            && closed_at.elapsed() < std::time::Duration::from_millis(80)
        {
            return;
        }
        self.ext_open_drawer(drawer_id, w, cx);
    }

    pub(in crate::desktop) fn ext_close_drawer(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.ext_close_drawer_internal(true, false, w, cx);
    }

    /// Close the open drawer when the user clicks outside `#ext-drawer-sheet`.
    /// When `restore_main_focus` is false (normal non-modal width), we leave focus
    /// untouched so the bubble phase of the outside click can focus whatever the user clicked.
    pub(in crate::desktop) fn ext_close_drawer_on_outside_click(
        &mut self,
        restore_main_focus: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ext_close_drawer_internal(restore_main_focus, true, w, cx);
    }

    fn ext_close_drawer_internal(
        &mut self,
        restore_main_focus: bool,
        record_outside_close: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.ext_host.open_drawer_id.is_none() {
            return;
        }
        if self.ext_flush_drawer_now(cx).is_err() {
            return;
        }
        let prev_id = self.ext_host.open_drawer_id.take();
        self.ext_host.drawer_last_outside_closed = if record_outside_close {
            prev_id.map(|id| (id, std::time::Instant::now()))
        } else {
            None
        };
        self.ext_clear_term_popover(cx);
        self.ext_host.drawer_writer = None;
        self.ext_host._drawer_writer_sub = None;
        self.ext_host.drawer_expanded_90 = false;
        self.ext_host.drawer_dirty = false;
        self.ext_host.drawer_resizing = false;
        self.ext_host.drawer_resize_anchor = None;
        self.ext_host.drawer_delete_confirm = None;
        if restore_main_focus {
            self.focus_writer(w, cx);
        }
        cx.notify();
    }

    pub(in crate::desktop) fn ext_toggle_drawer_90(
        &mut self,
        _w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ext_host.drawer_expanded_90 = !self.ext_host.drawer_expanded_90;
        self.ext_sync_drawer_writer_prefs(cx);
        cx.notify();
    }

    pub(in crate::desktop) fn ext_toggle_drawer_90_full_width(&mut self, cx: &mut Context<Self>) {
        self.ext_host.config.drawer_expanded_full_width =
            !self.ext_host.config.drawer_expanded_full_width;
        self.ext_host.persist_config();
        self.ext_sync_drawer_writer_prefs(cx);
        cx.notify();
    }

    pub(in crate::desktop) fn ext_toggle_drawer_source_mode(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ref dw) = self.ext_host.drawer_writer else {
            return;
        };
        dw.update(cx, |wr, c| {
            let next_source = wr.is_prose_mode();
            wr.mode(next_source, false, w, c);
        });
        cx.notify();
    }

    pub(in crate::desktop) fn ext_commit_drawer_title(
        &mut self,
        _w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(drawer_id) = self.ext_host.open_drawer_id.clone() else {
            return;
        };
        let Some(key) = self.ext_host.active_doc.clone() else {
            return;
        };
        let raw_title = self
            .ext_host
            .drawer_title_input
            .read(cx)
            .value()
            .to_string();
        let clean = normalize_drawer_title(&raw_title);
        let unchanged = self
            .ext_host
            .drawers
            .iter()
            .find(|d| d.id == drawer_id)
            .is_some_and(|d| d.title == clean);
        if unchanged {
            return;
        }
        if let Some(ref doc_path) = key.doc_path {
            if let Err(err) =
                rename_drawer(doc_path, key.workspace_root.as_deref(), &drawer_id, &clean)
            {
                self.notice = Some(format!("重命名抽屉失败：{err}"));
            }
        } else if let Some(list) = self.ext_host.memory_drawers.get_mut(&key.tab_id)
            && let Some((meta, _)) = list.iter_mut().find(|(m, _)| m.id == drawer_id)
        {
            meta.title = clean;
        }
        self.ext_reload_drawers_list();
        cx.notify();
    }

    fn ext_schedule_drawer_save(&mut self, cx: &mut Context<Self>) {
        self.ext_host.drawer_dirty = true;
        self.ext_host.drawer_status_text = Some("正在保存…".into());
        self.ext_host.drawer_save_gen = self.ext_host.drawer_save_gen.wrapping_add(1);
        let epoch = self.ext_host.drawer_save_gen;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(DRAWER_SAVE_DEBOUNCE_MS))
                .await;
            let _ = this.update(cx, |wb, c| {
                if wb.ext_host.drawer_save_gen == epoch && wb.ext_host.drawer_dirty {
                    let _ = wb.ext_flush_drawer_now(c);
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(in crate::desktop) fn ext_flush_drawer_now(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let (Some(drawer_id), Some(dw), Some(key)) = (
            self.ext_host.open_drawer_id.clone(),
            self.ext_host.drawer_writer.clone(),
            self.ext_host.active_doc.clone(),
        ) else {
            return Ok(());
        };
        if !self.ext_host.drawer_dirty {
            return Ok(());
        }
        let (text, rev) = dw.update(cx, |wr, _| {
            (wr.source_text(), wr.editor.document.revision())
        });
        let result = if let Some(ref doc_path) = key.doc_path {
            save_drawer_content(doc_path, key.workspace_root.as_deref(), &drawer_id, &text)
                .map(|_| ())
        } else {
            if let Some(list) = self.ext_host.memory_drawers.get_mut(&key.tab_id)
                && let Some((_, body)) = list.iter_mut().find(|(m, _)| m.id == drawer_id)
            {
                *body = text;
            }
            Ok(())
        };
        match result {
            Ok(()) => {
                self.ext_host.drawer_dirty = false;
                self.ext_host.drawer_last_saved_rev = rev;
                self.ext_host.drawer_status_text = Some(if key.doc_path.is_some() {
                    "已自动保存".into()
                } else {
                    "草稿已暂存".into()
                });
                self.ext_reload_drawers_list();
                cx.notify();
                Ok(())
            }
            Err(err) => {
                self.ext_host.drawer_status_text = Some("保存失败（未关闭以防丢数据）".into());
                self.notice = Some(format!("抽屉保存失败：{err}"));
                cx.notify();
                Err(err)
            }
        }
    }

    pub(in crate::desktop) fn ext_request_delete_drawer(
        &mut self,
        drawer_id: String,
        title: String,
        cx: &mut Context<Self>,
    ) {
        self.ext_host.drawer_delete_confirm = Some((drawer_id, title));
        cx.notify();
    }

    pub(in crate::desktop) fn ext_confirm_delete_drawer(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((drawer_id, _)) = self.ext_host.drawer_delete_confirm.take() else {
            return;
        };
        let Some(key) = self.ext_host.active_doc.clone() else {
            return;
        };
        if let Some(ref doc_path) = key.doc_path {
            if let Err(err) = delete_drawer(doc_path, key.workspace_root.as_deref(), &drawer_id) {
                self.notice = Some(format!("删除抽屉失败：{err}"));
                cx.notify();
                return;
            }
        } else if let Some(list) = self.ext_host.memory_drawers.get_mut(&key.tab_id) {
            list.retain(|(m, _)| m.id != drawer_id);
        }
        if self.ext_host.open_drawer_id.as_deref() == Some(drawer_id.as_str()) {
            self.ext_host.drawer_dirty = false;
            self.ext_close_drawer(w, cx);
        }
        self.ext_reload_drawers_list();
        self.notice = Some("已删除抽屉".into());
        cx.notify();
    }

    pub(in crate::desktop) fn ext_handle_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        viewport: Size<Pixels>,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.ext_host.drawer_resizing {
            if event.pressed_button != Some(MouseButton::Left) {
                self.ext_finish_drawer_resize(cx);
                return true;
            }
            if let Some((start_x, start_w)) = self.ext_host.drawer_resize_anchor {
                let viewport_w = f32::from(viewport.width);
                let max_w = (viewport_w * 0.78).clamp(DRAWER_WIDTH_MIN, DRAWER_WIDTH_MAX);
                let next = (start_w + (start_x - f32::from(event.position.x)))
                    .clamp(DRAWER_WIDTH_MIN, max_w);
                if (next - self.ext_host.config.drawer_width).abs() >= 0.5 {
                    self.ext_host.config.drawer_width = next;
                    self.ext_host.drawer_expanded_90 = false;
                    if let Some(ref dw) = self.ext_host.drawer_writer {
                        dw.update(cx, |wr, c| {
                            wr.ext_container_width_hint = Some(next);
                            c.notify();
                        });
                    }
                    cx.notify();
                }
            }
            return true;
        }
        if self.ext_host.left_split_resizing {
            if event.pressed_button != Some(MouseButton::Left) {
                self.ext_finish_drawer_resize(cx);
                return true;
            }
            if let Some((start_y, start_h)) = self.ext_host.left_split_anchor {
                let vh = f32::from(viewport.height);
                self.ext_host.last_viewport_h = vh;
                let max_h = self.ext_host.max_left_drawer_height(vh);
                let next = (start_h + (start_y - f32::from(event.position.y)))
                    .clamp(LEFT_DRAWER_HEIGHT_MIN, max_h)
                    .round();
                if (next - self.ext_host.config.left_drawer_section_height).abs() >= 0.5 {
                    self.ext_host.config.left_drawer_section_height = next;
                    cx.notify();
                }
            }
            return true;
        }
        false
    }

    pub(in crate::desktop) fn ext_finish_drawer_resize(&mut self, cx: &mut Context<Self>) {
        let mut changed = false;
        if self.ext_host.drawer_resizing {
            self.ext_host.drawer_resizing = false;
            self.ext_host.drawer_resize_anchor = None;
            changed = true;
        }
        if self.ext_host.left_split_resizing {
            self.ext_host.left_split_resizing = false;
            self.ext_host.left_split_anchor = None;
            changed = true;
        }
        if !changed {
            return;
        }
        self.ext_host.persist_config();
        cx.notify();
    }

    pub(in crate::desktop) fn ext_reset_left_drawer_section_height(
        &mut self,
        cx: &mut Context<Self>,
    ) {
        self.ext_host.left_split_resizing = false;
        self.ext_host.left_split_anchor = None;
        self.ext_host.config.left_drawer_section_height = LEFT_DRAWER_HEIGHT_DEFAULT;
        self.ext_host.persist_config();
        cx.notify();
    }

    pub(in crate::desktop) fn ext_toggle_left_drawer_section_collapsed(
        &mut self,
        cx: &mut Context<Self>,
    ) {
        self.ext_host.left_split_resizing = false;
        self.ext_host.left_split_anchor = None;
        self.ext_host.config.left_drawer_section_collapsed =
            !self.ext_host.config.left_drawer_section_collapsed;
        self.ext_host.persist_config();
        cx.notify();
    }

    pub(in crate::desktop) fn ext_reset_drawer_width(&mut self, cx: &mut Context<Self>) {
        self.ext_host.drawer_resizing = false;
        self.ext_host.drawer_resize_anchor = None;
        self.ext_host.drawer_expanded_90 = false;
        self.ext_host.config.drawer_width = DRAWER_WIDTH_DEFAULT;
        self.ext_host.persist_config();
        self.ext_sync_drawer_writer_prefs(cx);
        cx.notify();
    }

    // ── Term capsule hover / pin / custom glossary management ──

    pub(in crate::desktop) fn ext_clear_term_popover(&mut self, cx: &mut Context<Self>) {
        if self.ext_host.term_popover.take().is_some() {
            self.ext_host.hover_gen = self.ext_host.hover_gen.wrapping_add(1);
            cx.notify();
        }
    }

    pub(in crate::desktop) fn ext_on_term_hover(
        &mut self,
        hit: Option<TermHit>,
        cx: &mut Context<Self>,
    ) {
        self.ext_on_term_hover_from(hit, false, cx);
    }

    pub(in crate::desktop) fn ext_on_term_hover_from(
        &mut self,
        hit: Option<TermHit>,
        from_drawer: bool,
        cx: &mut Context<Self>,
    ) {
        if self.ext_host.glossary_modal_open {
            return;
        }
        match hit {
            Some(term_hit) => {
                // If already pinned on another or same term, leave pinned state alone until dismissed/clicked.
                if self
                    .ext_host
                    .term_popover
                    .as_ref()
                    .is_some_and(|p| p.pinned)
                {
                    return;
                }
                let same_term = self.ext_host.term_popover.as_ref().is_some_and(|p| {
                    p.hit.resolved == term_hit.resolved && p.from_drawer == from_drawer && p.visible
                });
                if same_term {
                    self.ext_host.hover_gen = self.ext_host.hover_gen.wrapping_add(1);
                    return;
                }
                self.ext_host.hover_gen = self.ext_host.hover_gen.wrapping_add(1);
                let epoch = self.ext_host.hover_gen;
                self.ext_host.term_popover = Some(TermPopoverState {
                    hit: term_hit,
                    from_drawer,
                    visible: false,
                    pinned: false,
                    pointer_inside_popover: false,
                    copied: false,
                });
                cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(TERM_HOVER_DELAY_MS))
                        .await;
                    let _ = this.update(cx, |wb, c| {
                        if wb.ext_host.hover_gen == epoch
                            && let Some(ref mut pop) = wb.ext_host.term_popover
                        {
                            pop.visible = true;
                            c.notify();
                        }
                    });
                })
                .detach();
            }
            None => {
                let Some(ref pop) = self.ext_host.term_popover else {
                    return;
                };
                if pop.pinned || pop.pointer_inside_popover {
                    return;
                }
                self.ext_host.hover_gen = self.ext_host.hover_gen.wrapping_add(1);
                let epoch = self.ext_host.hover_gen;
                cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(TERM_LEAVE_GRACE_MS))
                        .await;
                    let _ = this.update(cx, |wb, c| {
                        if wb.ext_host.hover_gen == epoch
                            && wb
                                .ext_host
                                .term_popover
                                .as_ref()
                                .is_some_and(|p| !p.pinned && !p.pointer_inside_popover)
                        {
                            wb.ext_host.term_popover = None;
                            c.notify();
                        }
                    });
                })
                .detach();
            }
        }
    }

    pub(in crate::desktop) fn ext_on_term_click(&mut self, hit: TermHit, cx: &mut Context<Self>) {
        self.ext_on_term_click_from(hit, false, cx);
    }

    pub(in crate::desktop) fn ext_on_term_click_from(
        &mut self,
        hit: TermHit,
        from_drawer: bool,
        cx: &mut Context<Self>,
    ) {
        if self.ext_host.glossary_modal_open {
            return;
        }
        self.ext_host.hover_gen = self.ext_host.hover_gen.wrapping_add(1);
        let toggle_off = self.ext_host.term_popover.as_ref().is_some_and(|p| {
            p.pinned
                && p.visible
                && p.from_drawer == from_drawer
                && p.hit.resolved.term == hit.resolved.term
        });
        if toggle_off {
            self.ext_host.term_popover = None;
        } else {
            self.ext_host.term_popover = Some(TermPopoverState {
                hit,
                from_drawer,
                visible: true,
                pinned: true,
                pointer_inside_popover: false,
                copied: false,
            });
        }
        cx.notify();
    }

    pub(in crate::desktop) fn ext_set_term_popover_hover(
        &mut self,
        inside: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(ref mut pop) = self.ext_host.term_popover {
            pop.pointer_inside_popover = inside;
        }
        if !inside {
            self.ext_on_term_hover(None, cx);
        }
    }

    pub(in crate::desktop) fn ext_open_glossary_modal(
        &mut self,
        prefill_term: Option<(String, Option<String>, TermScope)>,
        apply_selection: Option<Range<usize>>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ext_open_glossary_modal_from(prefill_term, apply_selection, false, w, cx);
    }

    pub(in crate::desktop) fn ext_open_glossary_modal_from(
        &mut self,
        prefill_term: Option<(String, Option<String>, TermScope)>,
        apply_selection: Option<Range<usize>>,
        from_drawer: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ext_clear_term_popover(cx);
        self.ext_refresh_glossary(cx);
        self.ext_host.glossary_error = None;
        self.ext_host.glossary_delete_confirm = None;
        self.ext_host.glossary_apply_selection = apply_selection;
        self.ext_host.glossary_from_drawer = from_drawer;
        self.ext_host.glossary_modal_tab_id = self.active_tab().map(|t| t.id);

        if let Some((term, def, scope)) = prefill_term {
            let resolved_def = def.or_else(|| {
                self.ext_host
                    .glossary
                    .lookup(&term)
                    .map(|e| e.definition.clone())
            });
            self.ext_host.glossary_editing_original = Some((term.clone(), scope));
            self.ext_host.glossary_target_scope =
                if scope == TermScope::Workspace && self.folder.is_none() {
                    TermScope::Document
                } else {
                    scope
                };
            self.ext_host
                .glossary_term_input
                .update(cx, |s, c| s.set_value(term, w, c));
            self.ext_host.glossary_def_input.update(cx, |s, c| {
                s.set_value(resolved_def.unwrap_or_default(), w, c)
            });
        } else {
            self.ext_host.glossary_editing_original = None;
            self.ext_host.glossary_target_scope = if self.folder.is_some() {
                TermScope::Workspace
            } else {
                TermScope::Document
            };
            self.ext_host
                .glossary_term_input
                .update(cx, |s, c| s.set_value(String::new(), w, c));
            self.ext_host
                .glossary_def_input
                .update(cx, |s, c| s.set_value(String::new(), w, c));
        }

        self.ext_host.glossary_modal_open = true;
        if self
            .ext_host
            .glossary_term_input
            .read(cx)
            .value()
            .is_empty()
        {
            w.focus(&self.ext_host.glossary_term_input.focus_handle(cx), cx);
        } else {
            w.focus(&self.ext_host.glossary_def_input.focus_handle(cx), cx);
        }
        cx.notify();
    }

    pub(in crate::desktop) fn ext_open_glossary_modal_for_selection(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ext_open_glossary_modal_for_selection_from(false, w, cx);
    }

    pub(in crate::desktop) fn ext_open_glossary_modal_for_selection_from(
        &mut self,
        from_drawer: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entity) = self.ext_target_writer(from_drawer) else {
            self.ext_open_glossary_modal_from(None, None, from_drawer, w, cx);
            return;
        };
        let writer = entity.read(cx);
        if writer.read_only || !writer.is_prose_mode() {
            self.ext_open_glossary_modal_from(None, None, from_drawer, w, cx);
            return;
        }
        let sel = writer.prose.selection();
        if sel.empty() {
            self.ext_open_glossary_modal_from(None, None, from_drawer, w, cx);
            return;
        }
        let selected = writer.prose.selected_text().trim().to_owned();
        if selected.is_empty() || selected.contains('\n') {
            self.ext_open_glossary_modal_from(None, None, from_drawer, w, cx);
            return;
        }
        let range = sel.from()..sel.to();
        let existing = self.ext_host.glossary.lookup(&selected).cloned();
        let (def, scope) = match existing {
            Some(e) => (Some(e.definition), e.scope),
            None => (None, TermScope::Inline),
        };
        self.ext_open_glossary_modal_from(
            Some((selected, def, scope)),
            Some(range),
            from_drawer,
            w,
            cx,
        );
    }

    pub(in crate::desktop) fn ext_close_glossary_modal(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let from_drawer = self.ext_host.glossary_from_drawer;
        self.ext_host.glossary_modal_open = false;
        self.ext_host.glossary_error = None;
        self.ext_host.glossary_delete_confirm = None;
        self.ext_host.glossary_apply_selection = None;
        self.ext_host.glossary_from_drawer = false;
        if from_drawer && let Some(ref dw) = self.ext_host.drawer_writer {
            dw.update(cx, |wr, c| wr.focus(w, c));
        } else {
            self.focus_writer(w, cx);
        }
        cx.notify();
    }

    pub(in crate::desktop) fn ext_toggle_auto_highlight_glossary(
        &mut self,
        cx: &mut Context<Self>,
    ) {
        self.ext_host.config.auto_highlight_glossary =
            !self.ext_host.config.auto_highlight_glossary;
        self.ext_host.persist_config();
        self.ext_refresh_glossary(cx);
        cx.notify();
    }

    pub(in crate::desktop) fn ext_save_custom_term(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let term = self
            .ext_host
            .glossary_term_input
            .read(cx)
            .value()
            .trim()
            .to_owned();
        let definition = self
            .ext_host
            .glossary_def_input
            .read(cx)
            .value()
            .trim()
            .to_owned();

        if term.is_empty() || term.contains(['\n', '\r']) || term.chars().count() > 120 {
            self.ext_host.glossary_error =
                Some("请输入有效的术语名称（单行，不超过 120 字符）".into());
            cx.notify();
            return;
        }
        if definition.is_empty() || definition.chars().count() > 600 {
            self.ext_host.glossary_error = Some("请输入精简解释内容（1～600 字符）".into());
            cx.notify();
            return;
        }
        if let Some(modal_tab) = self.ext_host.glossary_modal_tab_id
            && self.active_tab().map(|t| t.id) != Some(modal_tab)
        {
            self.ext_host.glossary_error = Some("文档已切换，请重新打开术语弹窗".into());
            cx.notify();
            return;
        }

        let scope = self.ext_host.glossary_target_scope;
        let apply_range = self.ext_host.glossary_apply_selection.clone();
        let from_drawer = self.ext_host.glossary_from_drawer;

        match scope {
            TermScope::Inline => {
                // Insert or update inline `[term](term:def)` directly in originating writer.
                let href = format_term_href(Some(&definition));
                self.ext_apply_term_link_to_writer(from_drawer, &term, &href, apply_range, w, cx);
            }
            TermScope::Document => {
                let Some(main_entity) = self.active_writer() else {
                    return;
                };
                if main_entity.read(cx).read_only {
                    self.ext_host.glossary_error = Some(
                        "当前主文档为只读预览，请切换编辑态或改存到「工作区 / 全局库」".into(),
                    );
                    cx.notify();
                    return;
                }
                if let Some(range) = apply_range {
                    let href = format_term_href(None);
                    self.ext_apply_term_link_to_writer(
                        from_drawer,
                        &term,
                        &href,
                        Some(range),
                        w,
                        cx,
                    );
                }
                let cur = main_entity.update(cx, |wr, _| wr.source_text());
                let next = upsert_term_in_markdown(&cur, &term, &definition);
                if next != cur {
                    main_entity.update(cx, |wr, c| {
                        wr.replace_document_source(&next, w, c);
                    });
                }
            }
            TermScope::Workspace => {
                let Some(ref ws) = self.folder else {
                    self.ext_host.glossary_error =
                        Some("当前未打开文件夹，请先打开工作区或改存到「本文档 / 全局库」".into());
                    cx.notify();
                    return;
                };
                let path = workspace_glossary_path(ws);
                if let Err(err) = save_term_to_file(&path, &term, &definition) {
                    self.ext_host.glossary_error =
                        Some(format!("写入工作区术语库失败：{err}").into());
                    cx.notify();
                    return;
                }
                if let Some(range) = apply_range {
                    let href = format_term_href(None);
                    self.ext_apply_term_link_to_writer(
                        from_drawer,
                        &term,
                        &href,
                        Some(range),
                        w,
                        cx,
                    );
                }
            }
            TermScope::Global => {
                let Some(ref path) = self.ext_host.global_glossary_path else {
                    self.ext_host.glossary_error =
                        Some("预览模式下不支持写入全局术语库，请改存到「本文档」".into());
                    cx.notify();
                    return;
                };
                if let Err(err) = save_term_to_file(path, &term, &definition) {
                    self.ext_host.glossary_error =
                        Some(format!("写入全局术语库失败：{err}").into());
                    cx.notify();
                    return;
                }
                if let Some(range) = apply_range {
                    let href = format_term_href(None);
                    self.ext_apply_term_link_to_writer(
                        from_drawer,
                        &term,
                        &href,
                        Some(range),
                        w,
                        cx,
                    );
                }
            }
        }

        self.ext_host.glossary_error = None;
        self.ext_host.glossary_delete_confirm = None;
        self.ext_host.glossary_editing_original = None;
        self.ext_host.glossary_apply_selection = None;
        self.ext_host
            .glossary_term_input
            .update(cx, |s, c| s.set_value(String::new(), w, c));
        self.ext_host
            .glossary_def_input
            .update(cx, |s, c| s.set_value(String::new(), w, c));
        self.ext_refresh_glossary(cx);
        self.notice = Some(format!("已保存术语「{term}」"));
        if scope == TermScope::Inline {
            self.ext_close_glossary_modal(w, cx);
        } else {
            cx.notify();
        }
    }

    pub(in crate::desktop) fn ext_delete_custom_term(
        &mut self,
        term: &str,
        scope: TermScope,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ext_host.glossary_delete_confirm = None;
        let res: Result<(), String> = match scope {
            TermScope::Document => {
                if let Some(entity) = self.active_writer() {
                    if entity.read(cx).read_only {
                        Err("当前主文档为只读预览，无法删除文档内术语".to_owned())
                    } else {
                        let cur = entity.update(cx, |wr, _| wr.source_text());
                        let next = remove_term_from_markdown(&cur, term);
                        if next != cur {
                            entity.update(cx, |wr, c| wr.replace_document_source(&next, w, c));
                        }
                        Ok(())
                    }
                } else {
                    Ok(())
                }
            }
            TermScope::Workspace => {
                if let Some(ref ws) = self.folder {
                    delete_term_from_file(&workspace_glossary_path(ws), term)
                } else {
                    Err("未打开工作区文件夹".to_owned())
                }
            }
            TermScope::Global => {
                if let Some(ref path) = self.ext_host.global_glossary_path {
                    delete_term_from_file(path, term)
                } else {
                    Err("当前未配置全局术语库路径".to_owned())
                }
            }
            TermScope::Inline => Ok(()),
        };
        match res {
            Ok(()) => {
                self.ext_host.glossary_error = None;
                self.ext_refresh_glossary(cx);
                self.notice = Some(format!("已删除术语「{term}」"));
            }
            Err(err) => {
                self.ext_host.glossary_error = Some(format!("删除术语失败：{err}").into());
            }
        }
        cx.notify();
    }

    pub(in crate::desktop) fn ext_insert_term_into_active_doc(
        &mut self,
        term: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let from_drawer = self.ext_host.glossary_from_drawer;
        let href = format_term_href(None);
        self.ext_apply_term_link_to_writer(from_drawer, term, &href, None, w, cx);
        self.ext_close_glossary_modal(w, cx);
    }

    pub(in crate::desktop) fn ext_unlink_term_hit_from(
        &mut self,
        range: Range<usize>,
        from_drawer: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(entity) = self.ext_target_writer(from_drawer) {
            entity.update(cx, |wr, c| {
                if !wr.read_only && wr.is_prose_mode() {
                    wr.prose.set_text_selection(range.start, range.end);
                    wr.prose.run_command("unsetLink", serde_json::Value::Null);
                    wr.after_prose_edit(w, c);
                }
            });
        }
        self.ext_clear_term_popover(cx);
    }

    pub(super) fn ext_target_writer(&self, from_drawer: bool) -> Option<Entity<Writer>> {
        if from_drawer {
            self.ext_host.drawer_writer.clone()
        } else {
            self.active_writer()
        }
    }

    fn ext_apply_term_link_to_writer(
        &mut self,
        from_drawer: bool,
        label: &str,
        href: &str,
        range: Option<Range<usize>>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entity) = self.ext_target_writer(from_drawer) else {
            return;
        };
        entity.update(cx, |wr, c| {
            if wr.read_only {
                return;
            }
            if wr.is_prose_mode() {
                if let Some(r) = range {
                    wr.prose.set_text_selection(r.start, r.end);
                    if wr.prose.selected_text() != label {
                        let start = r.start;
                        wr.prose.insert_text(label);
                        let end = start + label.encode_utf16().count();
                        wr.prose.set_text_selection(start, end);
                    }
                } else {
                    let sel = wr.prose.selection();
                    let start = sel.from();
                    wr.prose.insert_text(label);
                    let end = start + label.encode_utf16().count();
                    wr.prose.set_text_selection(start, end);
                }
                wr.prose
                    .run_command("setLink", serde_json::json!({ "href": href }));
                wr.after_prose_edit(w, c);
            }
        });
    }

    /// Handle Escape key in strict top-of-stack overlay priority before upstream panels.
    pub(in crate::desktop) fn ext_handle_escape(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.ext_host.drawer_delete_confirm.take().is_some() {
            cx.notify();
            return true;
        }
        if self.ext_host.glossary_modal_open {
            self.ext_close_glossary_modal(w, cx);
            return true;
        }
        if self
            .ext_host
            .term_popover
            .as_ref()
            .is_some_and(|p| p.visible)
        {
            self.ext_clear_term_popover(cx);
            return true;
        }
        if self.ext_host.open_drawer_id.is_some() {
            if self.ext_host.drawer_expanded_90 {
                self.ext_host.drawer_expanded_90 = false;
                self.ext_sync_drawer_writer_prefs(cx);
                cx.notify();
            } else {
                self.ext_close_drawer(w, cx);
            }
            return true;
        }
        false
    }
}

/// Resolve an explicit `[label](term:...)` or auto-matched term at `pos` inside `Writer`.
pub(crate) fn resolve_term_at_pos(
    prose: &crate::prose_engine::ProseEngine,
    pos: usize,
    glossary: &GlossaryIndex,
    auto_highlight: bool,
) -> Option<(ResolvedTerm, Option<Range<usize>>)> {
    // 1. Check explicit `[label](term:...)` link mark covering `pos`.
    if let Some((start, end, label, href)) = prose.link_info_at(pos)
        && let Some(resolved) = glossary.resolve_explicit(&label, &href)
    {
        return Some((resolved, Some(start..end)));
    }
    // 2. If auto-highlight is enabled, check unmarked glossary match at `pos`.
    if !auto_highlight || glossary.is_empty() {
        return None;
    }
    let doc = prose.doc();
    let rpos = doc.resolve(pos).ok()?;
    let parent = rpos.parent();
    if !parent.inline_content() || parent.ty().name() == "codeBlock" {
        return None;
    }
    let block_start = rpos.start(rpos.depth);
    let offset_u16 = pos.saturating_sub(block_start);
    let mut text = String::new();
    let mut occupied: Vec<Range<usize>> = Vec::new();
    let mut target_byte: Option<usize> = None;
    let mut cur_u16 = 0usize;

    for i in 0..parent.child_count() {
        let child = parent.child(i);
        if child.is_text() {
            let s = child.text().unwrap_or("");
            let byte_start = text.len();
            let u16_len = s.encode_utf16().count();
            if target_byte.is_none() && offset_u16 >= cur_u16 && offset_u16 <= cur_u16 + u16_len {
                let rel_u16 = offset_u16 - cur_u16;
                let mut acc = 0usize;
                let mut rel_b = s.len();
                for (b_idx, ch) in s.char_indices() {
                    if acc >= rel_u16 {
                        rel_b = b_idx;
                        break;
                    }
                    acc += ch.len_utf16();
                }
                target_byte = Some(byte_start + rel_b);
            }
            let blocked = child
                .marks()
                .iter()
                .any(|m| matches!(m.ty().name(), "code" | "link" | "raw"));
            text.push_str(s);
            if blocked {
                occupied.push(byte_start..text.len());
            }
            cur_u16 += u16_len;
        } else if child.ty().name() == "hardBreak" {
            let b = text.len();
            text.push('\n');
            occupied.push(b..b + 1);
            cur_u16 += 1;
        }
    }

    let tb = target_byte?;
    let hits = markverse_ext_knowledge::glossary::find_auto_terms(&text, &occupied, glossary);
    hits.into_iter()
        .find(|m| tb >= m.byte_range.start && tb < m.byte_range.end)
        .map(|m| {
            (
                ResolvedTerm {
                    term: m.entry.term,
                    definition: Some(m.entry.definition),
                    scope: m.entry.scope,
                    explicit: false,
                },
                None,
            )
        })
}
