//! `ExtHost`: unified state coordinator for sidecar drawers, floating editor overlay,
//! glossary index cache, term hover/pin popover, custom glossary modal, and sidecar charts.

use super::TermHit;
use crate::desktop::workbench::{EntryTarget, Workbench};
use crate::desktop::writer::{COLUMN_FULL_SENTINEL, Changed, Writer};
use gpui_kit::{
    component::input::{InputEvent, InputState},
    *,
};
use markverse_ext_knowledge::{
    chart_store::{
        ChartIndex, ChartScopeStamp, DEFAULT_CHART_HEIGHT, ResolvedChart, chart_scope_stamp,
        clamp_chart_height, extract_html_title_from_file, import_chart, parse_chart_href,
        replace_chart_html, resolve_chart, suggest_chart_id, update_chart_meta,
    },
    config::{
        DRAWER_WIDTH_DEFAULT, DRAWER_WIDTH_MAX, DRAWER_WIDTH_MIN, ExtConfig,
        LEFT_DRAWER_HEIGHT_DEFAULT, LEFT_DRAWER_HEIGHT_MAX, LEFT_DRAWER_HEIGHT_MIN,
        default_config_path, default_global_glossary_path, load_config, save_config,
    },
    drawer_store::{
        DrawerMeta, create_drawer, create_drawer_with_id, delete_drawer, generate_drawer_id,
        list_drawers, migrate_doc_drawers, migrate_folder_drawers, normalize_drawer_title,
        parse_drawer_href, read_drawer_content, rename_drawer, save_drawer_content,
    },
    glossary::{
        GlossaryIndex, ResolvedTerm, TermEntry, TermScope, candidate_glossary_paths,
        delete_term_from_file, find_auto_term_ranges, format_term_href, glossary_path_for_doc,
        load_glossary_file, load_glossary_files, parse_glossary_markdown, parse_term_href,
        remove_term_from_markdown, save_term_to_file, upsert_term_in_markdown,
    },
};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    ops::Range,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime},
};

const DRAWER_SAVE_DEBOUNCE_MS: u64 = 350;
const GLOSSARY_DOC_DEBOUNCE_MS: u64 = 600;
const TERM_HOVER_DELAY_MS: u64 = 160;
const TERM_LEAVE_GRACE_MS: u64 = 140;

pub(super) type FileStamp = Option<(SystemTime, u64)>;

fn stat_file_stamp(path: &Path) -> FileStamp {
    let meta = std::fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?;
    Some((modified, meta.len()))
}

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
pub(super) struct ActiveDocKey {
    pub(super) tab_id: usize,
    pub(super) doc_path: Option<PathBuf>,
    pub(super) workspace_root: Option<PathBuf>,
}

pub(crate) struct ExtHost {
    pub(super) config: ExtConfig,
    config_path: Option<PathBuf>,
    config_save_seq: Arc<AtomicU64>,
    config_write_lock: Arc<Mutex<()>>,
    global_glossary_path: Option<PathBuf>,

    // Active document context for sidecar drawers.
    pub(super) active_doc: Option<ActiveDocKey>,
    pub(super) drawers: Vec<DrawerMeta>,
    /// In-memory sidecar drawers for unsaved draft tabs (or failed partial migrations).
    pub(super) memory_drawers: HashMap<usize, Vec<(DrawerMeta, String)>>,
    pub(crate) drawer_search: super::drawer_search::DrawerSearchState,

    // Floating right-side drawer editor state.
    pub(super) open_drawer_id: Option<String>,
    /// Exact document key that owns `open_drawer_id` (prevents cross-doc overwrite on failed flush).
    open_drawer_doc: Option<ActiveDocKey>,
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
    drawer_last_scheduled_revs: (u64, u64),
    pub(super) drawer_save_gen: u64,
    drawer_write_seq: Arc<AtomicU64>,
    drawer_write_lock: Arc<Mutex<()>>,
    pub(super) drawer_status_text: Option<SharedString>,
    pub(super) drawer_delete_confirm: Option<(String, String, ActiveDocKey)>,
    pub(super) drawer_last_outside_closed: Option<(String, std::time::Instant)>,
    drawer_word_count_cache: Cell<Option<(u64, u64, usize)>>,
    pub(super) drawer_list_scroll: ScrollHandle,
    pub(super) drawer_focus: FocusHandle,

    // Glossary & term capsule state.
    pub(super) glossary: Arc<GlossaryIndex>,
    glossary_version: u64,
    glossary_filter_cache: RefCell<(u64, String, Vec<usize>)>,
    cached_ws_terms: Vec<TermEntry>,
    cached_ws_glossary_stamp: Vec<(PathBuf, FileStamp)>,
    cached_global_terms: Vec<TermEntry>,
    cached_global_glossary_stamp: Option<(PathBuf, FileStamp)>,
    cached_doc_terms: Vec<TermEntry>,
    cached_doc_glossary_stamp: Option<(usize, u64, u64)>,
    glossary_debounce_gen: u64,
    pub(super) term_popover: Option<TermPopoverState>,
    hover_gen: u64,

    // Custom glossary management / "Set as Term" modal state.
    pub(super) glossary_modal_open: bool,
    pub(super) glossary_modal_focus: FocusHandle,
    pub(super) glossary_search_input: Entity<InputState>,
    _glossary_search_sub: Subscription,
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

    // Sidecar interactive HTML charts cache & modal state.
    pub(super) charts: Arc<ChartIndex>,
    cached_charts_stamp: Option<(Option<PathBuf>, Option<PathBuf>, ChartScopeStamp)>,
    chart_write_lock: Arc<Mutex<()>>,
    pub(super) chart_modal_open: bool,
    pub(super) chart_modal_submitting: bool,
    pub(super) chart_modal_gen: u64,
    pub(super) chart_modal_focus: FocusHandle,
    pub(super) chart_id_input: Entity<InputState>,
    pub(super) chart_title_input: Entity<InputState>,
    pub(super) chart_caption_input: Entity<InputState>,
    pub(super) chart_height_input: Entity<InputState>,
    pub(super) chart_list_scroll: ScrollHandle,
    pub(super) chart_modal_source_path: Option<PathBuf>,
    pub(super) chart_modal_editing_id: Option<String>,
    pub(super) chart_modal_edit_delete_target: Option<(usize, String)>,
    pub(super) chart_modal_relocating: bool,
    pub(super) chart_modal_existing: Vec<ResolvedChart>,
    pub(super) chart_modal_from_drawer: bool,
    pub(super) chart_modal_error: Option<SharedString>,
    pub(super) chart_modal_tab_id: Option<usize>,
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
        let glossary_search_sub =
            cx.subscribe_in(&glossary_search_input, window, |wb, _, ev, _, c| {
                if matches!(ev, InputEvent::Change) && wb.ext_host.glossary_modal_open {
                    c.notify();
                }
            });
        let glossary_term_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("例如：GPUI"));
        let glossary_def_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("输入精简解释…"));
        let chart_id_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("例如：300308-distribution"));
        let chart_title_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("例如：中际旭创 18 个月复盘"));
        let chart_caption_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("可选：图注说明（悬停指标、时间区间等）")
        });
        let chart_height_input = cx.new(|cx| InputState::new(window, cx).placeholder("760"));

        let (global_entries, global_stamp) = match global_glossary_path.as_ref() {
            Some(path) => (
                load_glossary_file(path, TermScope::Global),
                Some((path.clone(), stat_file_stamp(path))),
            ),
            None => (Vec::new(), None),
        };
        let glossary = Arc::new(GlossaryIndex::build(
            Vec::new(),
            Vec::new(),
            global_entries.clone(),
        ));

        Self {
            config,
            config_path,
            config_save_seq: Arc::new(AtomicU64::new(0)),
            config_write_lock: Arc::new(Mutex::new(())),
            global_glossary_path,
            active_doc: None,
            drawers: Vec::new(),
            memory_drawers: HashMap::new(),
            drawer_search: super::drawer_search::DrawerSearchState::default(),
            open_drawer_id: None,
            open_drawer_doc: None,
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
            drawer_last_scheduled_revs: (0, 0),
            drawer_save_gen: 0,
            drawer_write_seq: Arc::new(AtomicU64::new(0)),
            drawer_write_lock: Arc::new(Mutex::new(())),
            drawer_status_text: None,
            drawer_delete_confirm: None,
            drawer_last_outside_closed: None,
            drawer_word_count_cache: Cell::new(None),
            drawer_list_scroll: ScrollHandle::new(),
            drawer_focus: cx.focus_handle(),
            glossary,
            glossary_version: 1,
            glossary_filter_cache: RefCell::new((0, String::new(), Vec::new())),
            cached_ws_terms: Vec::new(),
            cached_ws_glossary_stamp: Vec::new(),
            cached_global_terms: global_entries,
            cached_global_glossary_stamp: global_stamp,
            cached_doc_terms: Vec::new(),
            cached_doc_glossary_stamp: None,
            glossary_debounce_gen: 0,
            term_popover: None,
            hover_gen: 0,
            glossary_modal_open: false,
            glossary_modal_focus: cx.focus_handle(),
            glossary_search_input,
            _glossary_search_sub: glossary_search_sub,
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
            charts: Arc::new(ChartIndex::default()),
            cached_charts_stamp: None,
            chart_write_lock: Arc::new(Mutex::new(())),
            chart_modal_open: false,
            chart_modal_submitting: false,
            chart_modal_gen: 0,
            chart_modal_focus: cx.focus_handle(),
            chart_id_input,
            chart_title_input,
            chart_caption_input,
            chart_height_input,
            chart_list_scroll: ScrollHandle::new(),
            chart_modal_source_path: None,
            chart_modal_editing_id: None,
            chart_modal_edit_delete_target: None,
            chart_modal_relocating: false,
            chart_modal_existing: Vec::new(),
            chart_modal_from_drawer: false,
            chart_modal_error: None,
            chart_modal_tab_id: None,
        }
    }

    pub(crate) fn is_resizing(&self) -> bool {
        self.drawer_resizing
    }

    pub(crate) fn is_split_resizing(&self) -> bool {
        self.left_split_resizing
    }

    /// Whether any extension modal dialog (glossary, chart, or drawer delete confirmation) is active.
    pub(crate) fn has_modal_open(&self) -> bool {
        self.glossary_modal_open || self.chart_modal_open || self.drawer_delete_confirm.is_some()
    }

    /// Whether a floating sidecar drawer is currently open.
    pub(crate) fn has_open_drawer(&self) -> bool {
        self.open_drawer_id.is_some()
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

    /// Cached non-whitespace character count for the open drawer header (O(1) on steady frames).
    pub(super) fn cached_drawer_word_count(&self, writer: &Entity<Writer>, cx: &App) -> usize {
        let wr = writer.read(cx);
        let doc_rev = wr.editor.document.revision();
        let prose_rev = wr.prose.committed_revision();
        if let Some((cd, cp, count)) = self.drawer_word_count_cache.get()
            && cd == doc_rev
            && cp == prose_rev
        {
            return count;
        }
        let count = wr.non_whitespace_char_count();
        self.drawer_word_count_cache
            .set(Some((doc_rev, prose_rev, count)));
        count
    }

    /// Invoke `f` with the cached list of matching indices into `self.glossary.all_entries()`.
    /// Recomputes only when the glossary version or search query string changes.
    pub(super) fn with_filtered_glossary_indices<R>(
        &self,
        raw_query: &str,
        f: impl FnOnce(&[usize]) -> R,
    ) -> R {
        let mut cache = self.glossary_filter_cache.borrow_mut();
        if cache.0 != self.glossary_version || cache.1 != raw_query {
            let query_lower = raw_query.to_lowercase();
            let indices: Vec<usize> = self
                .glossary
                .all_entries()
                .iter()
                .enumerate()
                .filter(|(_, e)| {
                    query_lower.is_empty()
                        || e.term.to_lowercase().contains(&query_lower)
                        || e.definition.to_lowercase().contains(&query_lower)
                })
                .map(|(i, _)| i)
                .collect();
            cache.0 = self.glossary_version;
            cache.1.clear();
            cache.1.push_str(raw_query);
            cache.2 = indices;
        }
        f(&cache.2)
    }

    /// Persist config asynchronously off the UI thread while preserving latest-write ordering.
    fn persist_config(&self, cx: &Context<Workbench>) {
        let Some(path) = self.config_path.clone() else {
            return;
        };
        let seq = self.config_save_seq.fetch_add(1, Ordering::SeqCst) + 1;
        let latest = Arc::clone(&self.config_save_seq);
        let lock = Arc::clone(&self.config_write_lock);
        let cfg = self.config.clone();
        cx.background_executor()
            .spawn(async move {
                let _guard = lock.lock().ok();
                if latest.load(Ordering::SeqCst) == seq {
                    let _ = save_config(&path, &cfg);
                }
            })
            .detach();
    }

    pub(crate) fn effective_drawer_width(&self, viewport_w: f32) -> f32 {
        let vw = viewport_w.max(280.0);
        let min_w = DRAWER_WIDTH_MIN.min(vw);
        if self.drawer_expanded_90 {
            let target = vw * 0.90;
            let upper = (vw - 32.0).max(min_w).min(vw);
            target.clamp(min_w, upper)
        } else {
            let max_normal = (vw * 0.78).clamp(min_w, DRAWER_WIDTH_MAX.min(vw));
            self.config.drawer_width.clamp(min_w, max_normal)
        }
    }

    /// Reset all ephemeral open-drawer, resize, and confirmation fields uniformly.
    fn clear_open_drawer_state(&mut self) {
        self.open_drawer_id = None;
        self.open_drawer_doc = None;
        self.drawer_writer = None;
        self._drawer_writer_sub = None;
        self.drawer_expanded_90 = false;
        self.drawer_dirty = false;
        self.drawer_last_saved_rev = 0;
        self.drawer_last_scheduled_revs = (0, 0);
        self.drawer_status_text = None;
        self.drawer_resizing = false;
        self.drawer_resize_hover = false;
        self.drawer_resize_anchor = None;
        self.drawer_delete_confirm = None;
        self.drawer_word_count_cache.set(None);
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

    /// Whether the currently open floating drawer has unsaved edits or unsynced prose state.
    pub(in crate::desktop) fn ext_has_unsaved_drawer_edits(&self, cx: &App) -> bool {
        self.ext_host.drawer_dirty
            || self
                .ext_host
                .drawer_writer
                .as_ref()
                .is_some_and(|dw| dw.read(cx).has_unsynced_prose())
    }

    /// Whether the given tab owns the open floating drawer with unsaved edits.
    pub(in crate::desktop) fn ext_tab_owns_open_drawer(&self, tab_id: usize) -> bool {
        self.ext_host
            .open_drawer_doc
            .as_ref()
            .is_some_and(|k| k.tab_id == tab_id)
    }

    fn ext_has_memory_drawer(&self, tab_id: usize, drawer_id: &str) -> bool {
        self.ext_host
            .memory_drawers
            .get(&tab_id)
            .is_some_and(|v| v.iter().any(|(m, _)| m.id == drawer_id))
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

    /// Keep the open drawer's container width hint synced when the OS window is resized.
    pub(in crate::desktop) fn ext_sync_drawer_viewport_width(
        &mut self,
        viewport_w: f32,
        cx: &mut Context<Self>,
    ) {
        let Some(ref dw) = self.ext_host.drawer_writer else {
            return;
        };
        let next_w = self.ext_host.effective_drawer_width(viewport_w);
        let should_update = dw
            .read(cx)
            .ext_container_width_hint
            .is_none_or(|prev| (prev - next_w).abs() >= 1.0);
        if should_update {
            dw.update(cx, |wr, c| {
                wr.ext_container_width_hint = Some(next_w);
                c.notify();
            });
        }
    }

    /// Migrate in-memory draft drawers for `tab_id` when that tab is saved to disk
    /// (including retries after a prior partial failure). Preserves original IDs,
    /// retains any failed items in memory, and returns `true` iff no memory drawers remain.
    pub(in crate::desktop) fn ext_on_tab_saved(
        &mut self,
        tab_id: usize,
        _prev_path: Option<&Path>,
        new_path: &Path,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.ext_tab_has_memory_drawers(tab_id) {
            // Flush current drawer into memory first if it belongs to this tab.
            if self
                .ext_host
                .open_drawer_doc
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
                {
                    let _guard = self
                        .ext_host
                        .drawer_write_lock
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    for (meta, content) in mem_list {
                        match create_drawer_with_id(
                            new_path,
                            ws,
                            Some(&meta.id),
                            &meta.title,
                            &content,
                        ) {
                            Ok(_) => {}
                            Err(err) => {
                                if first_err.is_none() {
                                    first_err = Some(err);
                                }
                                remaining.push((meta, content));
                            }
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
                // Keep active drawer seamlessly bound by exact ID on the new disk path.
                if let Some(ref mut cur) = self.ext_host.active_doc
                    && cur.tab_id == tab_id
                {
                    cur.doc_path = Some(new_path.to_path_buf());
                    cur.workspace_root = self.folder.clone();
                }
                if let Some(ref mut owner) = self.ext_host.open_drawer_doc
                    && owner.tab_id == tab_id
                {
                    owner.doc_path = Some(new_path.to_path_buf());
                    owner.workspace_root = self.folder.clone();
                    let new_base = new_path.parent().map(PathBuf::from);
                    let new_doc = Some(new_path.to_path_buf());
                    let new_ws = self.folder.clone();
                    let still_in_mem = self
                        .ext_host
                        .open_drawer_id
                        .as_deref()
                        .is_some_and(|id| self.ext_has_memory_drawer(tab_id, id));
                    if let Some(ref dw) = self.ext_host.drawer_writer {
                        dw.update(cx, |wr, c| {
                            wr.base_dir = new_base;
                            wr.ext_doc_path = new_doc;
                            wr.ext_workspace_root = new_ws;
                            c.notify();
                        });
                    }
                    if !still_in_mem {
                        self.ext_host.drawer_status_text = Some("已同步".into());
                    }
                }
                self.ext_reload_drawers_list();
            }
        }
        self.ext_sync_active_context(cx);
        !self.ext_tab_has_memory_drawers(tab_id)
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
            // Flush any unsaved edits & uncommitted title in the currently open drawer first.
            let flush_ok = self.ext_flush_drawer_now(cx).is_ok();
            self.ext_host.drawer_search.clear_cache();
            self.ext_clear_term_popover(cx);
            self.ext_host.glossary_modal_open = false;
            self.ext_host.glossary_delete_confirm = None;
            self.ext_host.glossary_apply_selection = None;
            self.ext_host.chart_modal_open = false;
            self.ext_host.chart_modal_submitting = false;
            self.ext_host.chart_modal_gen = self.ext_host.chart_modal_gen.wrapping_add(1);
            self.ext_host.chart_modal_editing_id = None;
            self.ext_host.chart_modal_edit_delete_target = None;
            self.ext_host.chart_modal_relocating = false;
            self.ext_host.chart_modal_error = None;

            let same_tab_rebound = match (&self.ext_host.active_doc, &next_key) {
                (Some(prev), Some(next)) => prev.tab_id == next.tab_id,
                _ => false,
            };

            if !flush_ok {
                // Save failed: keep drawer_writer, open_drawer_doc & dirty flag alive so edits
                // are never lost and retries always target the original document.
                self.ext_host.active_doc = next_key;
                self.ext_reload_drawers_list();
            } else if same_tab_rebound {
                // Same tab path/workspace updated (e.g. saved or renamed): preserve open drawer by exact ID.
                self.ext_host.active_doc = next_key.clone();
                if self.ext_host.open_drawer_id.is_some() {
                    self.ext_host.open_drawer_doc = next_key;
                    if let Some(ref owner) = self.ext_host.open_drawer_doc
                        && let Some(ref dw) = self.ext_host.drawer_writer
                    {
                        let base_dir = owner
                            .doc_path
                            .as_ref()
                            .and_then(|dp| dp.parent().map(PathBuf::from))
                            .or_else(|| self.folder.clone());
                        let doc_path = owner.doc_path.clone();
                        let ws_root = owner.workspace_root.clone();
                        dw.update(cx, |wr, c| {
                            wr.base_dir = base_dir;
                            wr.ext_doc_path = doc_path;
                            wr.ext_workspace_root = ws_root;
                            c.notify();
                        });
                    }
                }
                self.ext_reload_drawers_list();
                if let Some(ref open_id) = self.ext_host.open_drawer_id
                    && !self.ext_host.drawers.iter().any(|d| &d.id == open_id)
                {
                    self.ext_host.clear_open_drawer_state();
                    self.ext_host.drawer_last_outside_closed = None;
                }
            } else {
                // Switched to a different tab or document: close floating drawer cleanly.
                self.ext_host.clear_open_drawer_state();
                self.ext_host.drawer_last_outside_closed = None;
                self.ext_host.left_split_resizing = false;
                self.ext_host.left_split_hover = false;
                self.ext_host.left_split_anchor = None;
                self.ext_host.active_doc = next_key;
                self.ext_reload_drawers_list();
            }
        }

        self.ext_reload_charts(false, cx);
        self.ext_refresh_glossary(cx);
    }

    /// Clean up in-memory draft drawers when a tab is closed (flushes before discarding).
    /// Must be called AFTER `self.active` has been finalized for the remaining tabs.
    pub(in crate::desktop) fn ext_on_tab_closed(&mut self, tab_id: usize, cx: &mut Context<Self>) {
        if self
            .ext_host
            .open_drawer_doc
            .as_ref()
            .is_some_and(|k| k.tab_id == tab_id)
        {
            let _ = self.ext_flush_drawer_now(cx);
        }
        self.ext_host.memory_drawers.remove(&tab_id);
        self.ext_sync_active_context(cx);
    }

    /// Migrate sidecar drawer directory (single file or folder tree) when renamed inside MarkVerse.
    /// Caller should flush any pending drawer edits before mutating `tab.path`.
    pub(in crate::desktop) fn ext_on_file_renamed(
        &mut self,
        old_path: &Path,
        new_path: &Path,
        cx: &mut Context<Self>,
    ) {
        self.ext_host
            .drawer_write_seq
            .fetch_add(1, Ordering::SeqCst);
        let migrate_res = {
            let _guard = self
                .ext_host
                .drawer_write_lock
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if new_path.is_dir() {
                migrate_folder_drawers(old_path, new_path, self.folder.as_deref())
            } else {
                migrate_doc_drawers(old_path, new_path, self.folder.as_deref())
            }
        };
        if let Err(err) = migrate_res {
            self.notice = Some(format!("抽屉伴生目录迁移失败：{err}"));
        }
        self.ext_sync_active_context(cx);
    }

    /// Reload sidecar chart index into memory ONLY when scope dirs/manifests changed (or `force`),
    /// so tab switches and focus regains avoid re-statting up to 200 HTML files on the UI thread.
    fn ext_reload_charts(&mut self, force: bool, cx: &mut Context<Self>) {
        let (doc_path, ws_root) = self.ext_active_doc_and_ws();
        let next_stamp = (
            doc_path.clone(),
            ws_root.clone(),
            chart_scope_stamp(doc_path.as_deref(), ws_root.as_deref()),
        );
        let mut changed = false;
        if force || self.ext_host.cached_charts_stamp.as_ref() != Some(&next_stamp) {
            let next = Arc::new(ChartIndex::load(doc_path.as_deref(), ws_root.as_deref()));
            changed = *self.ext_host.charts != *next;
            if changed {
                self.ext_host.charts = next;
            }
            self.ext_host.cached_charts_stamp = Some(next_stamp);
        }
        let idx = Arc::clone(&self.ext_host.charts);
        for tab in &self.tabs {
            if changed || !Arc::ptr_eq(&tab.writer.read(cx).ext_charts, &idx) {
                tab.writer.update(cx, |wr, c| {
                    wr.ext_charts = Arc::clone(&idx);
                    c.notify();
                });
            }
        }
        if let Some(ref dw) = self.ext_host.drawer_writer
            && (changed || !Arc::ptr_eq(&dw.read(cx).ext_charts, &idx))
        {
            dw.update(cx, |wr, c| {
                wr.ext_charts = idx;
                c.notify();
            });
        }
    }

    /// Candidate `.markverse/glossary.md` files for the active document (nearest first).
    pub(in crate::desktop) fn ext_workspace_glossary_paths(&self) -> Vec<PathBuf> {
        let (doc_path, ws_root) = self.ext_active_doc_and_ws();
        candidate_glossary_paths(doc_path.as_deref(), ws_root.as_deref())
    }

    /// Writable `.markverse/glossary.md` path for saving a `TermScope::Workspace` term.
    pub(in crate::desktop) fn ext_writable_workspace_glossary_path(&self) -> Option<PathBuf> {
        let (doc_path, ws_root) = self.ext_active_doc_and_ws();
        glossary_path_for_doc(doc_path.as_deref(), ws_root.as_deref())
    }

    /// Reload workspace & global glossary files from disk ONLY when their paths or `(mtime, size)`
    /// stamps actually changed.
    fn ext_reload_external_glossaries(&mut self) -> bool {
        let mut changed = false;

        let ws_paths = self.ext_workspace_glossary_paths();
        let next_ws_stamp: Vec<(PathBuf, FileStamp)> = ws_paths
            .iter()
            .map(|p| (p.clone(), stat_file_stamp(p)))
            .collect();
        if self.ext_host.cached_ws_glossary_stamp != next_ws_stamp {
            let next_ws = load_glossary_files(&ws_paths, TermScope::Workspace);
            if self.ext_host.cached_ws_terms != next_ws {
                self.ext_host.cached_ws_terms = next_ws;
                changed = true;
            }
            self.ext_host.cached_ws_glossary_stamp = next_ws_stamp;
        }

        match self.ext_host.global_glossary_path.clone() {
            Some(g_path) => {
                let stamp = stat_file_stamp(&g_path);
                let needs_read = self
                    .ext_host
                    .cached_global_glossary_stamp
                    .as_ref()
                    .is_none_or(|(p, st)| *p != g_path || *st != stamp);
                if needs_read {
                    let next_global = load_glossary_file(&g_path, TermScope::Global);
                    if self.ext_host.cached_global_terms != next_global {
                        self.ext_host.cached_global_terms = next_global;
                        changed = true;
                    }
                    self.ext_host.cached_global_glossary_stamp = Some((g_path, stamp));
                }
            }
            None => {
                if !self.ext_host.cached_global_terms.is_empty()
                    || self.ext_host.cached_global_glossary_stamp.is_some()
                {
                    self.ext_host.cached_global_terms.clear();
                    self.ext_host.cached_global_glossary_stamp = None;
                    changed = true;
                }
            }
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
                    wb.ext_rebuild_glossary_from_cache(false, c);
                }
            });
        })
        .detach();
    }

    /// Re-parse merged glossary (`Document > Workspace > Global`) reloading changed external files first.
    pub(in crate::desktop) fn ext_refresh_glossary(&mut self, cx: &mut Context<Self>) {
        let ext_changed = self.ext_reload_external_glossaries();
        self.ext_rebuild_glossary_from_cache(ext_changed, cx);
    }

    /// Rebuild merged glossary using cached workspace/global/doc terms whenever inputs changed.
    fn ext_rebuild_glossary_from_cache(&mut self, external_changed: bool, cx: &mut Context<Self>) {
        let doc_stamp = self.active_tab().map(|t| {
            let r = t.writer.read(cx);
            (
                t.id,
                r.editor.document.revision(),
                r.prose.committed_revision(),
            )
        });
        let doc_changed = doc_stamp != self.ext_host.cached_doc_glossary_stamp;
        let mut doc_terms_changed = false;
        if doc_changed {
            let next_doc_terms = self
                .active_writer()
                .map(|w| {
                    let raw = w.update(cx, |wr, _| wr.source_text());
                    if raw.contains("*[")
                        || raw.contains(":::term{")
                        || raw.contains("- **")
                        || raw.contains("* **")
                    {
                        parse_glossary_markdown(&raw, TermScope::Document)
                    } else {
                        Vec::new()
                    }
                })
                .unwrap_or_default();
            doc_terms_changed = self.ext_host.cached_doc_terms != next_doc_terms;
            self.ext_host.cached_doc_terms = next_doc_terms;
            self.ext_host.cached_doc_glossary_stamp = doc_stamp;
        }

        let mut changed = false;
        if external_changed || doc_terms_changed {
            let next = Arc::new(GlossaryIndex::build(
                self.ext_host.cached_doc_terms.clone(),
                self.ext_host.cached_ws_terms.clone(),
                self.ext_host.cached_global_terms.clone(),
            ));
            if *self.ext_host.glossary != *next {
                self.ext_host.glossary = next;
                self.ext_host.glossary_version = self.ext_host.glossary_version.wrapping_add(1);
                changed = true;
            }
        }

        let auto = self.ext_host.config.auto_highlight_glossary;
        let idx = Arc::clone(&self.ext_host.glossary);
        let charts = Arc::clone(&self.ext_host.charts);
        let ws_root = self.folder.clone();
        for tab in &self.tabs {
            let tab_doc = tab.path.clone();
            let needs_update = {
                let r = tab.writer.read(cx);
                changed
                    || !r.prose.has_paste_link_schemes()
                    || r.ext_auto_highlight_glossary != auto
                    || !Arc::ptr_eq(&r.ext_glossary, &idx)
                    || !Arc::ptr_eq(&r.ext_charts, &charts)
                    || r.ext_doc_path != tab_doc
                    || r.ext_workspace_root != ws_root
            };
            if needs_update {
                tab.writer.update(cx, |w, c| {
                    w.ext_glossary = Arc::clone(&idx);
                    w.ext_charts = Arc::clone(&charts);
                    w.ext_auto_highlight_glossary = auto;
                    w.ext_doc_path = tab_doc;
                    w.ext_workspace_root = ws_root.clone();
                    w.prose.set_paste_link_schemes(&["drawer"]);
                    c.notify();
                });
            }
        }
        if let Some(ref dw) = self.ext_host.drawer_writer {
            let owner_doc = self
                .ext_host
                .open_drawer_doc
                .as_ref()
                .or(self.ext_host.active_doc.as_ref())
                .and_then(|k| k.doc_path.clone());
            let needs_update = {
                let r = dw.read(cx);
                changed
                    || !r.prose.has_paste_link_schemes()
                    || r.ext_auto_highlight_glossary != auto
                    || !Arc::ptr_eq(&r.ext_glossary, &idx)
                    || !Arc::ptr_eq(&r.ext_charts, &charts)
                    || r.ext_doc_path != owner_doc
                    || r.ext_workspace_root != ws_root
            };
            if needs_update {
                dw.update(cx, |w, c| {
                    w.ext_glossary = Arc::clone(&idx);
                    w.ext_charts = Arc::clone(&charts);
                    w.ext_auto_highlight_glossary = auto;
                    w.ext_doc_path = owner_doc;
                    w.ext_workspace_root = ws_root;
                    w.prose.set_paste_link_schemes(&["drawer"]);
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
        let charts = Arc::clone(&self.ext_host.charts);
        let auto = self.ext_host.config.auto_highlight_glossary;
        let responsive_tables = self.ext_host.config.responsive_table_cards;
        let est_drawer_w = self.ext_host.effective_drawer_width(self.last_viewport_w);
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
            writer.ext_charts = charts;
            writer.ext_auto_highlight_glossary = auto;
            writer.ext_responsive_table_cards = responsive_tables;
            writer.ext_container_width_hint = Some(est_drawer_w);
            c.notify();
        });
    }

    /// Refresh sidecar drawers, charts & glossary from disk when the window regains focus
    /// (skipped for drawers if the open drawer currently has unsaved in-memory edits).
    pub(in crate::desktop) fn ext_reload_from_disk_if_idle(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut any_changed = false;
        let open_busy = self.ext_has_unsaved_drawer_edits(cx)
            || self.ext_host.drawer_writer.as_ref().is_some_and(|dw| {
                let r = dw.read(cx);
                r.prose.preedit().is_some() || r.editor.marked_range().is_some()
            });
        if !open_busy {
            let prev = self.ext_host.drawers.clone();
            self.ext_reload_drawers_list();
            if self.ext_host.drawers != prev {
                any_changed = true;
            }
            if let (Some(open_id), Some(owner), Some(dw)) = (
                self.ext_host.open_drawer_id.clone(),
                self.ext_host.open_drawer_doc.clone(),
                self.ext_host.drawer_writer.clone(),
            ) && let Some(ref doc_path) = owner.doc_path
                && !self.ext_has_memory_drawer(owner.tab_id, &open_id)
            {
                let disk_meta = if self.ext_host.active_doc.as_ref() == Some(&owner) {
                    Ok(self
                        .ext_host
                        .drawers
                        .iter()
                        .find(|d| d.id == open_id)
                        .cloned())
                } else {
                    list_drawers(doc_path, owner.workspace_root.as_deref())
                        .map(|list| list.into_iter().find(|d| d.id == open_id))
                };
                match disk_meta {
                    Ok(None) => {
                        self.ext_host.clear_open_drawer_state();
                        self.ext_clear_term_popover(cx);
                        self.notice = Some("当前抽屉已在外部被删除".into());
                        self.focus_writer(w, cx);
                        any_changed = true;
                    }
                    Ok(Some(meta)) => {
                        let title_focused = self
                            .ext_host
                            .drawer_title_input
                            .read(cx)
                            .focus_handle(cx)
                            .is_focused(w);
                        if !title_focused {
                            let cur_title = normalize_drawer_title(
                                self.ext_host.drawer_title_input.read(cx).value().as_ref(),
                            );
                            if cur_title != meta.title {
                                self.ext_host
                                    .drawer_title_input
                                    .update(cx, |s, c| s.set_value(meta.title.clone(), w, c));
                                any_changed = true;
                            }
                        }
                        if let Ok(disk_text) =
                            read_drawer_content(doc_path, owner.workspace_root.as_deref(), &open_id)
                        {
                            let cur_text = dw.update(cx, |wr, _| wr.source_text());
                            if disk_text != cur_text {
                                let new_revs = dw.update(cx, |writer, c| {
                                    writer.cancel_composition(w, c);
                                    let saved_scroll = writer.scroll.offset();
                                    let (start, old_end, new_end) = crate::document::changed_span(
                                        writer.editor.document.source(),
                                        &disk_text,
                                    );
                                    let _ = writer
                                        .editor
                                        .document
                                        .replace(start..old_end, &disk_text[start..new_end]);
                                    writer.editor.reproject();
                                    writer.replace_prose_from_source();
                                    writer.reveal = false;
                                    writer.scroll_anim = None;
                                    writer.scroll.set_offset(saved_scroll);
                                    writer.prose_overlay_dirty = true;
                                    c.notify();
                                    (
                                        writer.editor.document.revision(),
                                        writer.prose.committed_revision(),
                                    )
                                });
                                self.ext_host.drawer_dirty = false;
                                self.ext_host.drawer_last_saved_rev = new_revs.0;
                                self.ext_host.drawer_last_scheduled_revs = new_revs;
                                self.ext_host.drawer_word_count_cache.set(None);
                                self.ext_host.drawer_status_text = Some("已从磁盘同步".into());
                                any_changed = true;
                            }
                        }
                    }
                    Err(_) => {}
                }
            }
        }
        let prev_charts = Arc::clone(&self.ext_host.charts);
        self.ext_reload_charts(false, cx);
        if !Arc::ptr_eq(&prev_charts, &self.ext_host.charts) {
            any_changed = true;
        }
        if self.ext_reload_external_glossaries() {
            self.ext_rebuild_glossary_from_cache(true, cx);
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
        let mut combined = if let Some(ref doc_path) = key.doc_path {
            match list_drawers(doc_path, key.workspace_root.as_deref()) {
                Ok(list) => list,
                Err(err) => {
                    self.notice = Some(format!("读取抽屉列表失败：{err}"));
                    Vec::new()
                }
            }
        } else {
            Vec::new()
        };
        // Include any unsaved/failed-migration in-memory drawers for this tab (deduped by ID).
        if let Some(mem_list) = self.ext_host.memory_drawers.get(&key.tab_id) {
            let mut seen: HashSet<String> = combined.iter().map(|m| m.id.clone()).collect();
            for (meta, _) in mem_list {
                if seen.insert(meta.id.clone()) {
                    combined.push(meta.clone());
                }
            }
        }
        self.ext_host.drawers = combined;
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
            let res = {
                let _guard = self
                    .ext_host
                    .drawer_write_lock
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                create_drawer(doc_path, key.workspace_root.as_deref(), &default_title, "")
            };
            match res {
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
            let res = {
                let _guard = self
                    .ext_host
                    .drawer_write_lock
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                create_drawer_with_id(
                    doc_path,
                    key.workspace_root.as_deref(),
                    Some(drawer_id),
                    title,
                    "",
                )
            };
            match res {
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
        let _ = self.ext_open_drawer_with_focus(drawer_id, true, w, cx);
    }

    /// Open `drawer_id`, optionally transferring keyboard focus to its editor (`focus_drawer`).
    /// Returns `true` if the drawer is now open and backed by a live `drawer_writer`.
    pub(super) fn ext_open_drawer_with_focus(
        &mut self,
        drawer_id: &str,
        focus_drawer: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.ext_host.drawer_last_outside_closed = None;
        if self.ext_host.open_drawer_id.as_deref() == Some(drawer_id)
            && self.ext_host.open_drawer_doc == self.ext_host.active_doc
            && let Some(ref dw) = self.ext_host.drawer_writer
        {
            if focus_drawer {
                dw.update(cx, |wr, c| wr.focus(w, c));
            }
            return true;
        }
        if self.ext_flush_drawer_now(cx).is_err() {
            return false;
        }
        self.ext_clear_term_popover(cx);
        let Some(key) = self.ext_host.active_doc.clone() else {
            return false;
        };
        let Some(meta) = self
            .ext_host
            .drawers
            .iter()
            .find(|d| d.id == drawer_id)
            .cloned()
        else {
            return false;
        };

        let is_mem_drawer =
            key.doc_path.is_none() || self.ext_has_memory_drawer(key.tab_id, drawer_id);
        let content = if is_mem_drawer {
            self.ext_host
                .memory_drawers
                .get(&key.tab_id)
                .and_then(|v| v.iter().find(|(m, _)| m.id == drawer_id))
                .map(|(_, body)| body.clone())
                .unwrap_or_default()
        } else if let Some(ref doc_path) = key.doc_path {
            match read_drawer_content(doc_path, key.workspace_root.as_deref(), drawer_id) {
                Ok(text) => text,
                Err(err) => {
                    self.notice = Some(format!("打开抽屉失败：{err}"));
                    cx.notify();
                    return false;
                }
            }
        } else {
            String::new()
        };

        let p = self.p();
        let base_dir = key
            .doc_path
            .as_ref()
            .and_then(|dp| dp.parent().map(PathBuf::from))
            .or_else(|| self.folder.clone());
        let image_cache = self.image_cache.clone();

        let writer = cx.new(|c| Writer::new(content, p, c));
        let main_doc_path = key.doc_path.clone();
        let main_ws_root = key.workspace_root.clone();
        let charts = Arc::clone(&self.ext_host.charts);
        let suppress_bubble = self.search_open;
        writer.update(cx, |wr, _| {
            wr.read_only = false;
            wr.suppress_bubble = suppress_bubble;
            wr.base_dir = base_dir;
            wr.image_cache = image_cache;
            wr.ext_doc_path = main_doc_path;
            wr.ext_workspace_root = main_ws_root;
            wr.ext_charts = charts;
            wr.prose.set_paste_link_schemes(&["drawer"]);
        });

        let initial_revs = {
            let r = writer.read(cx);
            (r.editor.document.revision(), r.prose.committed_revision())
        };
        let sub = cx.subscribe_in(&writer, w, |wb, entity, ev, w, c| match ev {
            Changed::Text => {
                wb.ext_clear_term_popover(c);
                let r = entity.read(c);
                let cur_revs = (r.editor.document.revision(), r.prose.committed_revision());
                // Only reschedule debounce when document or committed prose revision actually
                // changed; pure caret navigation emits `Changed::Text` without bumping revisions
                // and must never starve the 350ms autosave timer.
                if cur_revs != wb.ext_host.drawer_last_scheduled_revs
                    && (r.has_unsynced_prose() || cur_revs.0 != wb.ext_host.drawer_last_saved_rev)
                {
                    wb.ext_host.drawer_last_scheduled_revs = cur_revs;
                    if let Some(id) = wb.ext_host.open_drawer_id.clone() {
                        wb.ext_host.drawer_search.invalidate_drawer(&id);
                    }
                    wb.ext_schedule_drawer_save(c);
                    if wb.search_open {
                        wb.find_matches(c);
                    }
                }
            }
            Changed::Selection => {
                if wb.search_open && wb.ext_host.drawer_search.is_drawer_locked() {
                    wb.capture_search_scope(true, c);
                    if wb.search_options.scoped {
                        wb.find_matches(c);
                    }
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
            Changed::Link => {
                if let Some(id) = wb.ext_host.open_drawer_id.clone() {
                    wb.open_link_for(EntryTarget::Overlay(id), w, c);
                }
            }
            Changed::Code(index) => {
                if let Some(id) = wb.ext_host.open_drawer_id.clone() {
                    wb.open_code_for(*index, EntryTarget::Overlay(id), w, c);
                }
            }
            Changed::OpenTarget(target) => {
                wb.open_link_target(target, w, c);
            }
            Changed::CreateTermFromSelection => {
                wb.ext_open_glossary_modal_for_selection_from(true, w, c);
            }
            Changed::PickChart => {
                wb.ext_open_chart_modal_for_insert(true, w, c);
            }
            Changed::EditChart { id, delete_pos, .. } => {
                wb.ext_open_chart_modal_for_edit(id, *delete_pos, true, w, c);
            }
            Changed::ChartNotice(msg) => {
                wb.notice = Some(msg.clone());
                c.notify();
            }
            Changed::Lightbox(content) => {
                wb.lightbox_zoom = 1.0;
                wb.lightbox_pan = (0.0, 0.0);
                wb.lightbox_drag = None;
                wb.show_panel(
                    crate::desktop::workbench::Panel::Lightbox(content.clone()),
                    w,
                    c,
                );
            }
            Changed::PickImage => {
                wb.ext_prompt_insert_image_into_drawer(w, c);
            }
            Changed::PasteImage(payload) => {
                wb.ext_insert_image_payload_into_drawer(payload.clone(), w, c);
            }
            Changed::PasteImageFiles(paths) => {
                for path in paths.clone() {
                    wb.ext_insert_image_file_into_drawer(path, w, c);
                }
            }
            _ => {}
        });

        self.ext_host.open_drawer_id = Some(meta.id.clone());
        self.ext_host.open_drawer_doc = Some(key);
        self.ext_host.drawer_writer = Some(writer.clone());
        self.ext_host._drawer_writer_sub = Some(sub);
        self.ext_host.drawer_dirty = false;
        self.ext_host.drawer_last_saved_rev = initial_revs.0;
        self.ext_host.drawer_last_scheduled_revs = initial_revs;
        self.ext_host.drawer_resizing = false;
        self.ext_host.drawer_resize_hover = false;
        self.ext_host.drawer_resize_anchor = None;
        self.ext_host.drawer_delete_confirm = None;
        self.ext_host.drawer_word_count_cache.set(None);
        self.ext_host.drawer_status_text = Some(if !is_mem_drawer {
            "已同步".into()
        } else {
            "草稿内存态（主文档保存后落盘）".into()
        });
        self.ext_host
            .drawer_title_input
            .update(cx, |s, c| s.set_value(meta.title.clone(), w, c));
        self.ext_sync_drawer_writer_prefs(cx);
        if focus_drawer {
            writer.update(cx, |wr, c| wr.focus(w, c));
        }
        cx.notify();
        true
    }

    /// Handle clicking a row in the left-rail "抽屉区": toggles closed if already open,
    /// or switches directly to the clicked drawer (auto-locking search when `Ctrl+F` is open).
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
        if self.ext_host.open_drawer_id.as_deref() == Some(drawer_id)
            && self.ext_host.open_drawer_doc == self.ext_host.active_doc
        {
            self.ext_close_drawer(w, cx);
            return;
        }
        if self.search_open {
            self.ext_search_jump_to_drawer(drawer_id, false, false, w, cx);
            return;
        }
        self.ext_open_drawer(drawer_id, w, cx);
    }

    pub(in crate::desktop) fn ext_close_drawer(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.ext_close_drawer_internal(true, false, w, cx);
    }

    /// Close the open drawer without moving keyboard focus (used when jumping from drawer
    /// search back to main document matches so focus stays in `#floating-search`).
    pub(super) fn ext_close_drawer_keep_focus(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.ext_close_drawer_internal(false, false, w, cx);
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
        let prev_id = self.ext_host.open_drawer_id.clone();
        self.ext_host.clear_open_drawer_state();
        self.ext_host.drawer_search.open_drawer_matches.clear();
        self.ext_host.drawer_search.open_drawer_prose_scope = None;
        if let Some(ref id) = prev_id {
            self.ext_host.drawer_search.invalidate_drawer(id);
        }
        self.ext_host.drawer_last_outside_closed = if record_outside_close {
            prev_id.map(|id| (id, std::time::Instant::now()))
        } else {
            None
        };
        self.ext_clear_term_popover(cx);
        if self.search_open {
            if self.ext_host.drawer_search.is_drawer_locked() {
                self.ext_host.drawer_search.scope = super::drawer_search::DrawerSearchScope::All;
                self.ext_host.drawer_search.cursor = super::drawer_search::ActiveSearchCursor::None;
                self.find_matches(cx);
            } else if matches!(
                self.ext_host.drawer_search.cursor,
                super::drawer_search::ActiveSearchCursor::Drawer { .. }
            ) {
                self.ext_host.drawer_search.cursor = super::drawer_search::ActiveSearchCursor::None;
                self.sync_writer_search_highlights(cx);
            }
        }
        if restore_main_focus && !self.search_open {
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
        self.ext_host.persist_config(cx);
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
        if self.search_open {
            self.find_matches(cx);
        }
        cx.notify();
    }

    pub(in crate::desktop) fn ext_commit_drawer_title(
        &mut self,
        _w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.ext_commit_drawer_title_now(cx) {
            cx.notify();
        }
    }

    /// Commit any pending edits in `drawer_title_input` against `open_drawer_doc` before
    /// closing, switching drawers, flushing, or changing tabs.
    fn ext_commit_drawer_title_now(&mut self, cx: &mut Context<Self>) -> bool {
        let (Some(drawer_id), Some(key)) = (
            self.ext_host.open_drawer_id.clone(),
            self.ext_host.open_drawer_doc.clone(),
        ) else {
            return false;
        };
        let raw_title = self
            .ext_host
            .drawer_title_input
            .read(cx)
            .value()
            .to_string();
        let clean = normalize_drawer_title(&raw_title);
        let is_mem = key.doc_path.is_none() || self.ext_has_memory_drawer(key.tab_id, &drawer_id);
        let unchanged = if is_mem {
            self.ext_host
                .memory_drawers
                .get(&key.tab_id)
                .and_then(|v| v.iter().find(|(m, _)| m.id == drawer_id))
                .is_some_and(|(m, _)| m.title == clean)
        } else if self.ext_host.active_doc.as_ref() == Some(&key) {
            self.ext_host
                .drawers
                .iter()
                .find(|d| d.id == drawer_id)
                .is_some_and(|d| d.title == clean)
        } else {
            false
        };
        if unchanged {
            return false;
        }
        if is_mem {
            if let Some(list) = self.ext_host.memory_drawers.get_mut(&key.tab_id)
                && let Some((meta, _)) = list.iter_mut().find(|(m, _)| m.id == drawer_id)
            {
                meta.title = clean.clone();
            }
            if self.ext_host.active_doc.as_ref() == Some(&key)
                && let Some(meta) = self.ext_host.drawers.iter_mut().find(|d| d.id == drawer_id)
            {
                meta.title = clean;
            }
            return true;
        }
        if let Some(ref doc_path) = key.doc_path {
            let res = {
                let _guard = self
                    .ext_host
                    .drawer_write_lock
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                rename_drawer(doc_path, key.workspace_root.as_deref(), &drawer_id, &clean)
            };
            match res {
                Ok(updated) => {
                    if self.ext_host.active_doc.as_ref() == Some(&key)
                        && let Some(slot) =
                            self.ext_host.drawers.iter_mut().find(|d| d.id == drawer_id)
                    {
                        *slot = updated;
                    }
                    return true;
                }
                Err(err) => {
                    self.notice = Some(format!("重命名抽屉失败：{err}"));
                    return true;
                }
            }
        }
        false
    }

    pub(super) fn ext_schedule_drawer_save_from_search(&mut self, cx: &mut Context<Self>) {
        self.ext_schedule_drawer_save(cx);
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
            let prep = this
                .update(cx, |wb, c| {
                    if wb.ext_host.drawer_save_gen != epoch {
                        return None;
                    }
                    let (Some(drawer_id), Some(dw), Some(key)) = (
                        wb.ext_host.open_drawer_id.clone(),
                        wb.ext_host.drawer_writer.clone(),
                        wb.ext_host.open_drawer_doc.clone(),
                    ) else {
                        return None;
                    };
                    if !wb.ext_host.drawer_dirty && !dw.read(c).has_unsynced_prose() {
                        return None;
                    }
                    let (text, rev, prose_rev) = dw.update(c, |wr, _| {
                        wr.flush_prose_to_editor();
                        (
                            wr.source_text(),
                            wr.editor.document.revision(),
                            wr.prose.committed_revision(),
                        )
                    });
                    wb.ext_host.drawer_last_scheduled_revs = (rev, prose_rev);
                    let is_mem =
                        key.doc_path.is_none() || wb.ext_has_memory_drawer(key.tab_id, &drawer_id);
                    if is_mem {
                        if let Some(list) = wb.ext_host.memory_drawers.get_mut(&key.tab_id)
                            && let Some((_, body)) =
                                list.iter_mut().find(|(m, _)| m.id == drawer_id)
                        {
                            *body = text;
                            wb.ext_host.drawer_dirty = false;
                            wb.ext_host.drawer_last_saved_rev = rev;
                            wb.ext_host.drawer_status_text = Some("草稿已暂存".into());
                        } else {
                            wb.ext_host.drawer_status_text =
                                Some("保存失败（未关闭以防丢数据）".into());
                            wb.notice = Some("抽屉保存失败：找不到对应的内存草稿抽屉".into());
                        }
                        c.notify();
                        return None;
                    }
                    let write_seq = wb.ext_host.drawer_write_seq.fetch_add(1, Ordering::SeqCst) + 1;
                    let latest_seq = Arc::clone(&wb.ext_host.drawer_write_seq);
                    let write_lock = Arc::clone(&wb.ext_host.drawer_write_lock);
                    key.doc_path.clone().map(|doc_path| {
                        (
                            drawer_id, key, doc_path, text, rev, write_seq, latest_seq, write_lock,
                        )
                    })
                })
                .ok()
                .flatten();

            let Some((drawer_id, key, doc_path, text, rev, write_seq, latest_seq, write_lock)) =
                prep
            else {
                return;
            };
            let ws_root = key.workspace_root.clone();
            let id_bg = drawer_id.clone();
            let save_res = cx
                .background_executor()
                .spawn(async move {
                    let _guard = write_lock.lock().unwrap_or_else(|e| e.into_inner());
                    if latest_seq.load(Ordering::SeqCst) != write_seq {
                        return None;
                    }
                    Some(save_drawer_content(
                        &doc_path,
                        ws_root.as_deref(),
                        &id_bg,
                        &text,
                    ))
                })
                .await;

            let Some(save_res) = save_res else {
                return;
            };
            let _ = this.update(cx, |wb, c| {
                if wb.ext_host.open_drawer_id.as_deref() != Some(drawer_id.as_str())
                    || wb.ext_host.open_drawer_doc.as_ref() != Some(&key)
                {
                    return;
                }
                match save_res {
                    Ok(updated_meta) => {
                        if wb.ext_host.active_doc.as_ref() == Some(&key)
                            && let Some(slot) =
                                wb.ext_host.drawers.iter_mut().find(|d| d.id == drawer_id)
                        {
                            *slot = updated_meta;
                        }
                        if wb.ext_host.drawer_save_gen == epoch {
                            wb.ext_host.drawer_dirty = false;
                            wb.ext_host.drawer_last_saved_rev = rev;
                            wb.ext_host.drawer_status_text = Some("已自动保存".into());
                        }
                        c.notify();
                    }
                    Err(err) => {
                        if wb.ext_host.drawer_save_gen == epoch {
                            wb.ext_host.drawer_status_text =
                                Some("保存失败（未关闭以防丢数据）".into());
                            wb.notice = Some(format!("抽屉保存失败：{err}"));
                            c.notify();
                        }
                    }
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
        // Always commit any uncommitted title edits before closing or switching documents.
        let title_committed = self.ext_commit_drawer_title_now(cx);
        let (Some(drawer_id), Some(dw), Some(key)) = (
            self.ext_host.open_drawer_id.clone(),
            self.ext_host.drawer_writer.clone(),
            self.ext_host.open_drawer_doc.clone(),
        ) else {
            if title_committed {
                cx.notify();
            }
            return Ok(());
        };
        let has_unsynced = dw.read(cx).has_unsynced_prose();
        if !self.ext_host.drawer_dirty && !has_unsynced {
            if title_committed {
                cx.notify();
            }
            return Ok(());
        }
        // Invalidate any older debounced async save so it cannot overwrite newer content or status.
        self.ext_host.drawer_save_gen = self.ext_host.drawer_save_gen.wrapping_add(1);
        self.ext_host
            .drawer_write_seq
            .fetch_add(1, Ordering::SeqCst);
        let (text, rev, prose_rev) = dw.update(cx, |wr, _| {
            wr.flush_prose_to_editor();
            (
                wr.source_text(),
                wr.editor.document.revision(),
                wr.prose.committed_revision(),
            )
        });
        let is_mem = key.doc_path.is_none() || self.ext_has_memory_drawer(key.tab_id, &drawer_id);
        let result: Result<Option<DrawerMeta>, String> = if is_mem {
            if let Some(list) = self.ext_host.memory_drawers.get_mut(&key.tab_id)
                && let Some((_, body)) = list.iter_mut().find(|(m, _)| m.id == drawer_id)
            {
                *body = text;
                Ok(None)
            } else {
                Err("找不到对应的内存草稿抽屉".to_owned())
            }
        } else if let Some(ref doc_path) = key.doc_path {
            let _guard = self
                .ext_host
                .drawer_write_lock
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            save_drawer_content(doc_path, key.workspace_root.as_deref(), &drawer_id, &text)
                .map(Some)
        } else {
            Err("缺少抽屉归属文档路径".to_owned())
        };
        match result {
            Ok(updated_meta) => {
                self.ext_host.drawer_dirty = false;
                self.ext_host.drawer_last_saved_rev = rev;
                self.ext_host.drawer_last_scheduled_revs = (rev, prose_rev);
                self.ext_host.drawer_status_text = Some(if !is_mem {
                    "已自动保存".into()
                } else {
                    "草稿已暂存".into()
                });
                if let Some(meta) = updated_meta
                    && self.ext_host.active_doc.as_ref() == Some(&key)
                    && let Some(slot) = self.ext_host.drawers.iter_mut().find(|d| d.id == drawer_id)
                {
                    *slot = meta;
                }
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
        from_open_drawer: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target_key = if from_open_drawer {
            self.ext_host
                .open_drawer_doc
                .clone()
                .or_else(|| self.ext_host.active_doc.clone())
        } else {
            self.ext_host.active_doc.clone()
        };
        let Some(target_key) = target_key else {
            return;
        };
        self.ext_host.drawer_delete_confirm = Some((drawer_id, title, target_key));
        w.focus(&self.ext_host.drawer_focus, cx);
        cx.notify();
    }

    pub(in crate::desktop) fn ext_cancel_delete_drawer(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.ext_host.drawer_delete_confirm.take().is_some() {
            if let Some(ref dw) = self.ext_host.drawer_writer {
                dw.update(cx, |wr, c| wr.focus(w, c));
            } else {
                self.focus_writer(w, cx);
            }
            cx.notify();
        }
    }

    pub(in crate::desktop) fn ext_confirm_delete_drawer(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((drawer_id, _, key)) = self.ext_host.drawer_delete_confirm.take() else {
            return;
        };
        let deleting_open = self.ext_host.open_drawer_id.as_deref() == Some(drawer_id.as_str())
            && self.ext_host.open_drawer_doc.as_ref() == Some(&key);
        if deleting_open {
            // Cancel any in-flight async save for this drawer before deleting so it can never resurrect it.
            self.ext_host.drawer_save_gen = self.ext_host.drawer_save_gen.wrapping_add(1);
            self.ext_host
                .drawer_write_seq
                .fetch_add(1, Ordering::SeqCst);
        }
        let is_mem = key.doc_path.is_none() || self.ext_has_memory_drawer(key.tab_id, &drawer_id);
        if is_mem {
            if let Some(list) = self.ext_host.memory_drawers.get_mut(&key.tab_id) {
                list.retain(|(m, _)| m.id != drawer_id);
            }
        } else if let Some(ref doc_path) = key.doc_path {
            let del_res = {
                let _guard = self
                    .ext_host
                    .drawer_write_lock
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                delete_drawer(doc_path, key.workspace_root.as_deref(), &drawer_id)
            };
            if let Err(err) = del_res {
                self.notice = Some(format!("删除抽屉失败：{err}"));
                cx.notify();
                return;
            }
        }
        if deleting_open {
            self.ext_host.clear_open_drawer_state();
            self.ext_clear_term_popover(cx);
            if !self.search_open {
                self.focus_writer(w, cx);
            }
        }
        self.ext_host.drawer_search.invalidate_drawer(&drawer_id);
        self.ext_reload_drawers_list();
        if self.search_open {
            self.find_matches(cx);
        }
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
                let viewport_w = f32::from(viewport.width).max(280.0);
                let min_w = DRAWER_WIDTH_MIN.min(viewport_w);
                let max_w = (viewport_w * 0.78).clamp(min_w, DRAWER_WIDTH_MAX.min(viewport_w));
                let next = (start_w + (start_x - f32::from(event.position.x))).clamp(min_w, max_w);
                if (next - self.ext_host.config.drawer_width).abs() >= 0.5
                    || self.ext_host.drawer_expanded_90
                {
                    let exited_90 = self.ext_host.drawer_expanded_90;
                    self.ext_host.config.drawer_width = next;
                    self.ext_host.drawer_expanded_90 = false;
                    if let Some(ref dw) = self.ext_host.drawer_writer {
                        dw.update(cx, |wr, c| {
                            if exited_90 {
                                wr.column = COLUMN_FULL_SENTINEL;
                            }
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
        self.ext_host.persist_config(cx);
        cx.notify();
    }

    pub(in crate::desktop) fn ext_reset_left_drawer_section_height(
        &mut self,
        cx: &mut Context<Self>,
    ) {
        self.ext_host.left_split_resizing = false;
        self.ext_host.left_split_anchor = None;
        self.ext_host.config.left_drawer_section_height = LEFT_DRAWER_HEIGHT_DEFAULT;
        self.ext_host.persist_config(cx);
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
        self.ext_host.persist_config(cx);
        cx.notify();
    }

    pub(in crate::desktop) fn ext_reset_drawer_width(&mut self, cx: &mut Context<Self>) {
        self.ext_host.drawer_resizing = false;
        self.ext_host.drawer_resize_anchor = None;
        self.ext_host.drawer_expanded_90 = false;
        self.ext_host.config.drawer_width = DRAWER_WIDTH_DEFAULT;
        self.ext_host.persist_config(cx);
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
        if self.panel.is_some()
            || self.ext_host.drawer_delete_confirm.is_some()
            || self.ext_host.glossary_modal_open
            || self.ext_host.chart_modal_open
        {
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
                            && wb.panel.is_none()
                            && wb.ext_host.drawer_delete_confirm.is_none()
                            && !wb.ext_host.glossary_modal_open
                            && !wb.ext_host.chart_modal_open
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
        if self.panel.is_some()
            || self.ext_host.drawer_delete_confirm.is_some()
            || self.ext_host.glossary_modal_open
            || self.ext_host.chart_modal_open
        {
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

        let has_ws_glossary = self.ext_writable_workspace_glossary_path().is_some();
        if let Some((term, def, scope)) = prefill_term {
            let resolved_def = def.or_else(|| {
                self.ext_host
                    .glossary
                    .lookup(&term)
                    .map(|e| e.definition.clone())
            });
            self.ext_host.glossary_editing_original = Some((term.clone(), scope));
            self.ext_host.glossary_target_scope =
                if scope == TermScope::Workspace && !has_ws_glossary {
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
            self.ext_host.glossary_target_scope = if has_ws_glossary {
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
        self.ext_host.glossary_editing_original = None;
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
        self.ext_host.persist_config(cx);
        self.ext_refresh_glossary(cx);
        cx.notify();
    }

    fn ext_remove_term_from_scope(
        &mut self,
        term: &str,
        scope: TermScope,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        match scope {
            TermScope::Document => {
                if let Some(entity) = self.active_writer() {
                    if entity.read(cx).read_only {
                        Err("当前主文档为只读预览，无法移除文档内旧术语".to_owned())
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
                let paths = self.ext_workspace_glossary_paths();
                if paths.is_empty() {
                    Err("未打开工作区文件夹或已保存文档".to_owned())
                } else {
                    for path in paths {
                        if path.is_file() {
                            delete_term_from_file(&path, term)?;
                        }
                    }
                    Ok(())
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
        }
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
                if apply_range.is_none()
                    && self
                        .ext_host
                        .glossary_editing_original
                        .as_ref()
                        .is_some_and(|(_, orig_scope)| *orig_scope != TermScope::Inline)
                {
                    self.ext_host.glossary_error = Some(
                        "请先在正文选中词语后再创建「行内自带」解释，或保留原作用域更新".into(),
                    );
                    cx.notify();
                    return;
                }
                let href = format_term_href(Some(&definition));
                if let Err(err) = self.ext_apply_term_link_to_writer(
                    from_drawer,
                    &term,
                    &href,
                    apply_range,
                    w,
                    cx,
                ) {
                    self.ext_host.glossary_error = Some(err.into());
                    cx.notify();
                    return;
                }
            }
            TermScope::Document => {
                let Some(main_entity) = self.active_writer() else {
                    self.ext_host.glossary_error = Some("当前没有可写入的活动文档".into());
                    cx.notify();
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
                    if let Err(err) = self.ext_apply_term_link_to_writer(
                        from_drawer,
                        &term,
                        &href,
                        Some(range),
                        w,
                        cx,
                    ) {
                        self.ext_host.glossary_error = Some(err.into());
                        cx.notify();
                        return;
                    }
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
                let Some(path) = self.ext_writable_workspace_glossary_path() else {
                    self.ext_host.glossary_error = Some(
                        "当前未打开文件夹且文档尚未保存，请先保存或改存到「本文档 / 全局库」"
                            .into(),
                    );
                    cx.notify();
                    return;
                };
                if let Err(err) = save_term_to_file(&path, &term, &definition) {
                    self.ext_host.glossary_error =
                        Some(format!("写入工作区术语库失败：{err}").into());
                    cx.notify();
                    return;
                }
                if let Some(range) = apply_range {
                    let href = format_term_href(None);
                    let _ = self.ext_apply_term_link_to_writer(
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
                    let _ = self.ext_apply_term_link_to_writer(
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

        // Clean up the old term entry when renaming or migrating between shared scopes
        // (Document / Workspace / Global). Never delete a shared entry merely because
        // the user attached a one-off `TermScope::Inline` explanation to one occurrence.
        let mut migration_warn: Option<String> = None;
        if let Some((orig_term, orig_scope)) = self.ext_host.glossary_editing_original.take()
            && orig_scope != TermScope::Inline
            && scope != TermScope::Inline
            && (orig_scope != scope
                || orig_term.trim().to_lowercase() != term.trim().to_lowercase())
            && let Err(err) = self.ext_remove_term_from_scope(&orig_term, orig_scope, w, cx)
        {
            migration_warn = Some(format!("已保存「{term}」，但清理旧条目失败：{err}"));
        }

        self.ext_host.glossary_error = None;
        self.ext_host.glossary_delete_confirm = None;
        self.ext_host.glossary_apply_selection = None;
        self.ext_host
            .glossary_term_input
            .update(cx, |s, c| s.set_value(String::new(), w, c));
        self.ext_host
            .glossary_def_input
            .update(cx, |s, c| s.set_value(String::new(), w, c));
        self.ext_refresh_glossary(cx);
        self.notice = Some(migration_warn.unwrap_or_else(|| format!("已保存术语「{term}」")));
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
        let res = self.ext_remove_term_from_scope(term, scope, w, cx);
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
        if let Err(err) = self.ext_apply_term_link_to_writer(from_drawer, term, &href, None, w, cx)
        {
            self.ext_host.glossary_error = Some(err.into());
            cx.notify();
            return;
        }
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
                if !wr.read_only
                    && wr.is_prose_mode()
                    && wr
                        .prose
                        .link_info_at(range.start)
                        .is_some_and(|(s, e, _, href)| {
                            s == range.start && e == range.end && parse_term_href(&href).is_some()
                        })
                {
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

    /// Resolve a workbench overlay target token back to the live drawer `Writer` if still open.
    pub(in crate::desktop) fn ext_overlay_writer_by_id(&self, id: &str) -> Option<Entity<Writer>> {
        if self.ext_host.open_drawer_id.as_deref() == Some(id) {
            self.ext_host.drawer_writer.clone()
        } else {
            None
        }
    }

    /// Return `Some(EntryTarget::Overlay(id))` if focus currently sits inside the open drawer.
    pub(in crate::desktop) fn ext_focused_overlay_target(
        &self,
        w: &Window,
        cx: &App,
    ) -> Option<EntryTarget> {
        let dw = self.ext_host.drawer_writer.as_ref()?;
        if dw.focus_handle(cx).contains_focused(w, cx) {
            self.ext_host
                .open_drawer_id
                .clone()
                .map(EntryTarget::Overlay)
        } else {
            None
        }
    }

    /// Restore focus to the open drawer editor after dismissing a higher-z workbench panel.
    pub(in crate::desktop) fn ext_focus_overlay_if_open(
        &self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(dw) = self.ext_host.drawer_writer.clone() {
            dw.update(cx, |wr, c| wr.focus(w, c));
            true
        } else {
            false
        }
    }

    /// Handle extension-owned link targets (`drawer:<id>` / `term:...`) dispatched from
    /// MarkVerse's generic `open_link_target`. Returns `true` when handled.
    pub(in crate::desktop) fn ext_try_open_link_target(
        &mut self,
        trimmed: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(drawer_id) = parse_drawer_href(trimmed) {
            let title = self
                .ext_host
                .drawers
                .iter()
                .find(|d| d.id == drawer_id)
                .map(|d| d.title.clone())
                .unwrap_or_else(|| drawer_id.clone());
            self.ext_open_or_create_drawer_by_id(&drawer_id, &title, w, cx);
            return true;
        }
        if parse_term_href(trimmed).is_some() {
            let from_drawer = self.ext_focused_overlay_target(w, cx).is_some();
            let prefill = self
                .ext_target_writer(from_drawer)
                .and_then(|wr| wr.read(cx).prose.active_link_info().map(|(_, _, l, _)| l))
                .map(|label| {
                    if let Some(resolved) = self.ext_host.glossary.resolve_explicit(&label, trimmed)
                    {
                        (resolved.term, resolved.definition, resolved.scope)
                    } else {
                        (label, None, TermScope::Document)
                    }
                });
            self.ext_open_glossary_modal_from(prefill, None, from_drawer, w, cx);
            return true;
        }
        false
    }

    fn ext_apply_term_link_to_writer(
        &mut self,
        from_drawer: bool,
        label: &str,
        href: &str,
        range: Option<Range<usize>>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        let Some(entity) = self.ext_target_writer(from_drawer) else {
            return Err("当前没有可编辑的目标文档");
        };
        if entity.read(cx).read_only {
            return Err("当前文档为只读预览，请切换编辑态后再插入或标记术语");
        }
        let applied = entity.update(cx, |wr, c| {
            if wr.is_prose_mode() {
                let target_range = match range {
                    Some(r) => r,
                    None => {
                        let sel = wr.prose.selection();
                        sel.from()..sel.to()
                    }
                };
                if !wr.prose.apply_link(target_range, label, href) {
                    return false;
                }
                wr.after_prose_edit(w, c);
                true
            } else {
                let snippet = format!("[{label}]({href})");
                let _ = wr.editor.insert(&snippet);
                wr.changed(w, c);
                true
            }
        });
        if !applied {
            return Err("应用术语链接失败：链接地址或目标选区无效");
        }
        Ok(())
    }

    /// Return `(active_doc_path, workspace_root)` for sidecar chart lookups.
    pub(in crate::desktop) fn ext_active_doc_and_ws(&self) -> (Option<PathBuf>, Option<PathBuf>) {
        let doc = self.active_tab().and_then(|t| t.path.clone()).or_else(|| {
            self.ext_host
                .active_doc
                .as_ref()
                .and_then(|k| k.doc_path.clone())
        });
        (doc, self.folder.clone())
    }

    pub(in crate::desktop) fn ext_open_chart_modal_for_insert(
        &mut self,
        from_drawer: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab_id) = self.active_tab().map(|t| t.id) else {
            self.notice = Some("请先打开或保存一篇 Markdown 文档再插入交互图表".into());
            cx.notify();
            return;
        };
        let (doc_path, _) = self.ext_active_doc_and_ws();
        if doc_path.is_none() {
            self.notice = Some(
                "请先保存当前文档，再导入伴生交互图表（需确定 .markverse/charts/ 路径）".into(),
            );
            cx.notify();
            return;
        }

        self.ext_reload_charts(true, cx);
        self.ext_clear_term_popover(cx);
        self.ext_host.chart_modal_gen = self.ext_host.chart_modal_gen.wrapping_add(1);
        self.ext_host.chart_modal_open = true;
        self.ext_host.chart_modal_submitting = false;
        self.ext_host.chart_modal_editing_id = None;
        self.ext_host.chart_modal_edit_delete_target = None;
        self.ext_host.chart_modal_relocating = false;
        self.ext_host.chart_modal_existing = self.ext_host.charts.all_entries().to_vec();
        self.ext_host.chart_modal_source_path = None;
        self.ext_host.chart_modal_from_drawer = from_drawer;
        self.ext_host.chart_modal_error = None;
        self.ext_host.chart_modal_tab_id = Some(tab_id);

        self.ext_host
            .chart_id_input
            .update(cx, |s, c| s.set_value(String::new(), w, c));
        self.ext_host
            .chart_title_input
            .update(cx, |s, c| s.set_value(String::new(), w, c));
        self.ext_host
            .chart_caption_input
            .update(cx, |s, c| s.set_value(String::new(), w, c));
        self.ext_host.chart_height_input.update(cx, |s, c| {
            s.set_value(DEFAULT_CHART_HEIGHT.to_string(), w, c)
        });
        w.focus(&self.ext_host.chart_modal_focus, cx);

        // Immediately pop up native HTML file picker for frictionless `/chart` flow.
        self.ext_prompt_chart_html_file(w, cx);
        cx.notify();
    }

    pub(in crate::desktop) fn ext_open_chart_modal_for_edit(
        &mut self,
        chart_id: &str,
        delete_pos: Option<usize>,
        from_drawer: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (doc_path, ws_root) = self.ext_active_doc_and_ws();
        if doc_path.is_none() {
            self.notice = Some("请先保存当前文档，再管理伴生交互图表".into());
            cx.notify();
            return;
        }
        self.ext_reload_charts(true, cx);
        let existing = self
            .ext_host
            .charts
            .get(chart_id)
            .cloned()
            .or_else(|| resolve_chart(chart_id, doc_path.as_deref(), ws_root.as_deref()));
        let tab_id = self.active_tab().map(|t| t.id);

        self.ext_clear_term_popover(cx);
        self.ext_host.chart_modal_gen = self.ext_host.chart_modal_gen.wrapping_add(1);
        self.ext_host.chart_modal_open = true;
        self.ext_host.chart_modal_submitting = false;
        self.ext_host.chart_modal_source_path = None;
        self.ext_host.chart_modal_from_drawer = from_drawer;
        self.ext_host.chart_modal_edit_delete_target =
            delete_pos.map(|pos| (pos, chart_id.to_owned()));
        self.ext_host.chart_modal_existing = self.ext_host.charts.all_entries().to_vec();
        self.ext_host.chart_modal_error = None;
        self.ext_host.chart_modal_tab_id = tab_id;

        if let Some(resolved) = existing {
            self.ext_host.chart_modal_editing_id = Some(resolved.meta.id.clone());
            self.ext_host.chart_modal_relocating = false;
            self.ext_host
                .chart_id_input
                .update(cx, |s, c| s.set_value(resolved.meta.id.clone(), w, c));
            self.ext_host
                .chart_title_input
                .update(cx, |s, c| s.set_value(resolved.meta.title.clone(), w, c));
            self.ext_host
                .chart_caption_input
                .update(cx, |s, c| s.set_value(resolved.meta.caption.clone(), w, c));
            self.ext_host.chart_height_input.update(cx, |s, c| {
                s.set_value(resolved.meta.height.to_string(), w, c)
            });
            w.focus(&self.ext_host.chart_title_input.focus_handle(cx), cx);
        } else {
            // Missing-chart recovery: prefill the missing ID and immediately pick an HTML file.
            self.ext_host.chart_modal_editing_id = None;
            self.ext_host.chart_modal_relocating = true;
            self.ext_host
                .chart_id_input
                .update(cx, |s, c| s.set_value(chart_id.to_owned(), w, c));
            self.ext_host
                .chart_title_input
                .update(cx, |s, c| s.set_value(String::new(), w, c));
            self.ext_host
                .chart_caption_input
                .update(cx, |s, c| s.set_value(String::new(), w, c));
            self.ext_host.chart_height_input.update(cx, |s, c| {
                s.set_value(DEFAULT_CHART_HEIGHT.to_string(), w, c)
            });
            w.focus(&self.ext_host.chart_modal_focus, cx);
            self.ext_prompt_chart_html_file(w, cx);
        }
        cx.notify();
    }

    pub(in crate::desktop) fn ext_prompt_chart_html_file(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let expected_gen = self.ext_host.chart_modal_gen;
        let expected_tab = self.ext_host.chart_modal_tab_id;
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("选择交互图表 HTML 文件 (.html / .htm)".into()),
        });
        cx.spawn_in(w, async move |this, cx| match receiver.await {
            Ok(Ok(Some(paths))) => {
                if let Some(path) = paths.into_iter().next() {
                    let _ = this.update_in(cx, |wb, w, c| {
                        if !wb.ext_host.chart_modal_open
                            || wb.ext_host.chart_modal_gen != expected_gen
                            || wb.active_tab().map(|t| t.id) != expected_tab
                        {
                            return;
                        }
                        wb.ext_apply_picked_chart_file(path, w, c);
                    });
                }
            }
            Ok(Err(err)) => {
                let _ = this.update_in(cx, |wb, _, c| {
                    if !wb.ext_host.chart_modal_open || wb.ext_host.chart_modal_gen != expected_gen
                    {
                        return;
                    }
                    wb.ext_host.chart_modal_error =
                        Some(format!("打开文件选择器失败: {err}").into());
                    c.notify();
                });
            }
            _ => {}
        })
        .detach();
    }

    fn ext_apply_picked_chart_file(
        &mut self,
        path: PathBuf,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ext_ok = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("html") || e.eq_ignore_ascii_case("htm"));
        if !ext_ok {
            self.ext_host.chart_modal_error =
                Some("请选择 .html 或 .htm 格式的交互图表文件".into());
            cx.notify();
            return;
        }
        if let Some(parent) = path.parent() {
            self.ext_host.config.last_chart_dir = Some(parent.to_string_lossy().into_owned());
            self.ext_host.persist_config(cx);
        }
        let existing_ids: Vec<String> = self
            .ext_host
            .charts
            .all_entries()
            .iter()
            .map(|c| c.meta.id.clone())
            .collect();

        if self.ext_host.chart_modal_editing_id.is_none()
            && self
                .ext_host
                .chart_id_input
                .read(cx)
                .value()
                .trim()
                .is_empty()
        {
            let suggested = suggest_chart_id(&path, &existing_ids);
            self.ext_host
                .chart_id_input
                .update(cx, |s, c| s.set_value(suggested, w, c));
        }

        if self
            .ext_host
            .chart_title_input
            .read(cx)
            .value()
            .trim()
            .is_empty()
            && let Some(inferred) = extract_html_title_from_file(&path)
        {
            self.ext_host
                .chart_title_input
                .update(cx, |s, c| s.set_value(inferred, w, c));
        }

        self.ext_host.chart_modal_source_path = Some(path);
        self.ext_host.chart_modal_error = None;
        cx.notify();
    }

    pub(in crate::desktop) fn ext_close_chart_modal(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let from_drawer = self.ext_host.chart_modal_from_drawer;
        self.ext_host.chart_modal_open = false;
        self.ext_host.chart_modal_submitting = false;
        self.ext_host.chart_modal_gen = self.ext_host.chart_modal_gen.wrapping_add(1);
        self.ext_host.chart_modal_editing_id = None;
        self.ext_host.chart_modal_edit_delete_target = None;
        self.ext_host.chart_modal_relocating = false;
        self.ext_host.chart_modal_source_path = None;
        self.ext_host.chart_modal_error = None;
        self.ext_host.chart_modal_tab_id = None;
        if let Some(writer) = self.ext_target_writer(from_drawer) {
            writer.update(cx, |wr, c| wr.focus(w, c));
        }
        cx.notify();
    }

    pub(in crate::desktop) fn ext_remove_chart_reference(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.ext_host.chart_modal_submitting {
            return;
        }
        let Some((del_pos, expected_id)) = self.ext_host.chart_modal_edit_delete_target.clone()
        else {
            self.ext_close_chart_modal(w, cx);
            return;
        };
        let from_drawer = self.ext_host.chart_modal_from_drawer;
        let mut removed = false;
        if let Some(entity) = self.ext_target_writer(from_drawer) {
            entity.update(cx, |wr, c| {
                if wr.read_only || !wr.is_prose_mode() {
                    return;
                }
                let matches_chart = wr
                    .prose
                    .doc()
                    .node_at(del_pos)
                    .filter(|n| n.child_count() == 1 && n.child(0).ty().name() == "image")
                    .and_then(|n| {
                        n.child(0)
                            .attrs()
                            .get("src")
                            .and_then(serde_json::Value::as_str)
                            .and_then(parse_chart_href)
                    })
                    .is_some_and(|id| id == expected_id);
                if matches_chart && wr.prose.delete_block_at(del_pos) {
                    wr.selected_image = None;
                    wr.after_prose_edit(w, c);
                    removed = true;
                }
            });
        }
        self.notice = Some(if removed {
            "已从当前文档移除该图表引用".into()
        } else {
            "目标图表位置已变动，请直接在正文中删除".into()
        });
        self.ext_close_chart_modal(w, cx);
    }

    pub(in crate::desktop) fn ext_insert_existing_chart(
        &mut self,
        id: &str,
        title: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(modal_tab) = self.ext_host.chart_modal_tab_id
            && self.active_tab().map(|t| t.id) != Some(modal_tab)
        {
            self.ext_host.chart_modal_error = Some("文档已切换，请重新打开图表弹窗".into());
            cx.notify();
            return;
        }
        let from_drawer = self.ext_host.chart_modal_from_drawer;
        self.ext_insert_chart_markdown_into_writer(from_drawer, id, title, w, cx);
        self.ext_close_chart_modal(w, cx);
    }

    pub(in crate::desktop) fn ext_submit_chart_modal(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.ext_host.chart_modal_submitting {
            return;
        }
        if let Some(modal_tab) = self.ext_host.chart_modal_tab_id
            && self.active_tab().map(|t| t.id) != Some(modal_tab)
        {
            self.ext_host.chart_modal_error = Some("文档已切换，请重新打开图表弹窗".into());
            cx.notify();
            return;
        }
        let (Some(doc_path), ws_root) = self.ext_active_doc_and_ws() else {
            self.ext_host.chart_modal_error = Some("请先保存当前文档后再导入图表".into());
            cx.notify();
            return;
        };

        let raw_id = self
            .ext_host
            .chart_id_input
            .read(cx)
            .value()
            .trim()
            .to_owned();
        let raw_title = self
            .ext_host
            .chart_title_input
            .read(cx)
            .value()
            .trim()
            .to_owned();
        let raw_caption = self
            .ext_host
            .chart_caption_input
            .read(cx)
            .value()
            .trim()
            .to_owned();
        let raw_height = self
            .ext_host
            .chart_height_input
            .read(cx)
            .value()
            .trim()
            .parse::<u32>()
            .unwrap_or(DEFAULT_CHART_HEIGHT);
        let height = clamp_chart_height(raw_height);
        let from_drawer = self.ext_host.chart_modal_from_drawer;
        let relocating = self.ext_host.chart_modal_relocating;
        let expected_gen = self.ext_host.chart_modal_gen;
        let expected_tab = self.ext_host.chart_modal_tab_id;
        let write_lock = Arc::clone(&self.ext_host.chart_write_lock);

        if let Some(editing_id) = self.ext_host.chart_modal_editing_id.clone() {
            let new_html = self.ext_host.chart_modal_source_path.clone();
            self.ext_host.chart_modal_submitting = true;
            self.ext_host.chart_modal_error = None;
            cx.notify();
            cx.spawn_in(w, async move |this, cx| {
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        let _guard = write_lock.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(ref html_path) = new_html {
                            replace_chart_html(
                                &doc_path,
                                ws_root.as_deref(),
                                &editing_id,
                                html_path,
                            )?;
                        }
                        update_chart_meta(
                            &doc_path,
                            ws_root.as_deref(),
                            &editing_id,
                            &raw_title,
                            &raw_caption,
                            height,
                        )
                    })
                    .await;
                let _ = this.update_in(cx, |wb, w, c| {
                    if !wb.ext_host.chart_modal_open || wb.ext_host.chart_modal_gen != expected_gen
                    {
                        return;
                    }
                    wb.ext_host.chart_modal_submitting = false;
                    match res {
                        Ok(updated) => {
                            wb.ext_reload_charts(true, c);
                            wb.notice = Some(format!("已更新图表「{}」", updated.meta.title));
                            wb.ext_close_chart_modal(w, c);
                        }
                        Err(err) => {
                            wb.ext_host.chart_modal_error = Some(err.into());
                            c.notify();
                        }
                    }
                });
            })
            .detach();
            return;
        }

        // Import / relocate mode: never silently overwrite an existing chart ID on a fresh import.
        let Some(src_html) = self.ext_host.chart_modal_source_path.clone() else {
            self.ext_host.chart_modal_error = Some("请先点击「选择文件…」选取 HTML 图表".into());
            cx.notify();
            return;
        };

        let req_id_opt = (!raw_id.is_empty()).then_some(raw_id);
        let allow_overwrite = relocating;
        self.ext_host.chart_modal_submitting = true;
        self.ext_host.chart_modal_error = None;
        cx.notify();

        cx.spawn_in(w, async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let _guard = write_lock.lock().unwrap_or_else(|e| e.into_inner());
                    import_chart(
                        &doc_path,
                        ws_root.as_deref(),
                        &src_html,
                        req_id_opt.as_deref(),
                        &raw_title,
                        &raw_caption,
                        height,
                        allow_overwrite,
                    )
                })
                .await;
            let _ = this.update_in(cx, |wb, w, c| {
                if !wb.ext_host.chart_modal_open || wb.ext_host.chart_modal_gen != expected_gen {
                    return;
                }
                wb.ext_host.chart_modal_submitting = false;
                match res {
                    Ok(imported) => {
                        wb.ext_reload_charts(true, c);
                        let same_tab =
                            expected_tab.is_none() || wb.active_tab().map(|t| t.id) == expected_tab;
                        if same_tab {
                            let already_present = relocating
                                || wb
                                    .ext_target_writer(from_drawer)
                                    .map(|wr| {
                                        wr.update(c, |w, _| {
                                            w.source_text()
                                                .contains(&format!("(chart:{})", imported.meta.id))
                                        })
                                    })
                                    .unwrap_or(false);
                            if !allow_overwrite || !already_present {
                                wb.ext_insert_chart_markdown_into_writer(
                                    from_drawer,
                                    &imported.meta.id,
                                    &imported.meta.title,
                                    w,
                                    c,
                                );
                            }
                        }
                        wb.notice = Some(if relocating {
                            format!("已重新关联交互图表 `chart:{}`", imported.meta.id)
                        } else {
                            format!(
                                "已归档交互图表 `chart:{}` 至 .markverse/charts/",
                                imported.meta.id
                            )
                        });
                        wb.ext_close_chart_modal(w, c);
                    }
                    Err(err) => {
                        wb.ext_host.chart_modal_error = Some(err.into());
                        c.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn ext_insert_chart_markdown_into_writer(
        &mut self,
        from_drawer: bool,
        id: &str,
        title: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entity) = self.ext_target_writer(from_drawer) else {
            return;
        };
        let chart_url = format!("chart:{id}");
        let snippet = format!("![{title}]({chart_url})\n");
        entity.update(cx, |wr, c| {
            if wr.read_only {
                return;
            }
            if wr.is_prose_mode() {
                if wr.prose.insert_image(&chart_url, title) {
                    wr.after_prose_edit(w, c);
                }
            } else {
                let _ = wr.editor.insert(&snippet);
                wr.changed(w, c);
            }
            wr.focus(w, c);
        });
    }

    /// Pick local image(s) while editing inside the sidecar drawer, saving them into the
    /// MAIN document's configured image directory (`./{doc}.assets/` or `./assets/`).
    pub(in crate::desktop) fn ext_prompt_insert_image_into_drawer(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let expected_doc = self.ext_host.open_drawer_doc.clone();
        let expected_drawer_id = self.ext_host.open_drawer_id.clone();
        let expected_writer_id = self.ext_host.drawer_writer.as_ref().map(Entity::entity_id);
        let t = crate::i18n::t(self.prefs.language);
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(t.prompt_choose_image.into()),
        });
        cx.spawn_in(w, async move |this, c| match receiver.await {
            Ok(Ok(Some(paths))) => {
                let _ = this.update_in(c, |wb, w, c| {
                    let same_drawer = wb.ext_host.open_drawer_doc == expected_doc
                        && wb.ext_host.open_drawer_id == expected_drawer_id
                        && wb.ext_host.drawer_writer.as_ref().map(Entity::entity_id)
                            == expected_writer_id;
                    if !same_drawer {
                        return;
                    }
                    for path in paths {
                        if crate::media::is_image_path(&path) {
                            wb.ext_insert_image_file_into_drawer(path, w, c);
                        } else {
                            wb.notice = Some(
                                crate::i18n::t(wb.prefs.language)
                                    .notice_img_unsupported_fmt
                                    .into(),
                            );
                            c.notify();
                        }
                    }
                });
            }
            Ok(Err(error)) => {
                let _ = this.update_in(c, |wb, w, c| {
                    wb.show_panel(
                        crate::desktop::workbench::Panel::Error(error.to_string()),
                        w,
                        c,
                    );
                });
            }
            _ => {}
        })
        .detach();
    }

    pub(in crate::desktop) fn ext_insert_image_file_into_drawer(
        &mut self,
        path: PathBuf,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let expected_doc = self.ext_host.open_drawer_doc.clone();
        let expected_drawer_id = self.ext_host.open_drawer_id.clone();
        let expected_writer_id = self.ext_host.drawer_writer.as_ref().map(Entity::entity_id);
        let (doc_path, workspace_dir) = expected_doc
            .as_ref()
            .map(|k| (k.doc_path.clone(), k.workspace_root.clone()))
            .unwrap_or_else(|| self.ext_active_doc_and_ws());
        let ctx = crate::media::StoreContext {
            doc_path,
            workspace_dir,
            ephemeral: self.ephemeral,
        };
        let prefs = self.prefs.media.clone();
        let secrets = self.effective_secret_store(cx);

        let worker = cx.background_executor().spawn(async move {
            let payload = crate::media::ImagePayload::from_file(&path)?;
            crate::media::MediaManager::store_image(&prefs, &secrets, &payload, &ctx)
        });
        self.ext_finish_drawer_image_store_task(
            expected_doc,
            expected_drawer_id,
            expected_writer_id,
            worker,
            w,
            cx,
        );
    }

    pub(in crate::desktop) fn ext_insert_image_payload_into_drawer(
        &mut self,
        payload: crate::media::PastedImage,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let expected_doc = self.ext_host.open_drawer_doc.clone();
        let expected_drawer_id = self.ext_host.open_drawer_id.clone();
        let expected_writer_id = self.ext_host.drawer_writer.as_ref().map(Entity::entity_id);
        let (doc_path, workspace_dir) = expected_doc
            .as_ref()
            .map(|k| (k.doc_path.clone(), k.workspace_root.clone()))
            .unwrap_or_else(|| self.ext_active_doc_and_ws());
        let ctx = crate::media::StoreContext {
            doc_path,
            workspace_dir,
            ephemeral: self.ephemeral,
        };
        let prefs = self.prefs.media.clone();
        let secrets = self.effective_secret_store(cx);

        let worker = cx.background_executor().spawn(async move {
            let img = payload.into_payload()?;
            crate::media::MediaManager::store_image(&prefs, &secrets, &img, &ctx)
        });
        self.ext_finish_drawer_image_store_task(
            expected_doc,
            expected_drawer_id,
            expected_writer_id,
            worker,
            w,
            cx,
        );
    }

    fn ext_finish_drawer_image_store_task(
        &mut self,
        expected_doc: Option<ActiveDocKey>,
        expected_drawer_id: Option<String>,
        expected_writer_id: Option<EntityId>,
        worker: Task<Result<crate::media::StoredImage, String>>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.spawn_in(w, async move |this, c| {
            let result = worker.await;
            let _ = this.update_in(c, |wb, w, c| {
                let same_drawer = wb.ext_host.open_drawer_doc == expected_doc
                    && wb.ext_host.open_drawer_id == expected_drawer_id
                    && wb.ext_host.drawer_writer.as_ref().map(Entity::entity_id)
                        == expected_writer_id;
                if !same_drawer {
                    return;
                }
                match result {
                    Ok(stored) => {
                        if let Some(ref dw) = wb.ext_host.drawer_writer {
                            let snippet = format!("![{}]({})\n", stored.alt, stored.markdown_url);
                            dw.update(c, |wr, c| {
                                if !wr.read_only {
                                    if wr.is_prose_mode() {
                                        if wr.prose.insert_image(&stored.markdown_url, &stored.alt)
                                        {
                                            wr.after_prose_edit(w, c);
                                        }
                                    } else {
                                        let _ = wr.editor.insert(&snippet);
                                        wr.changed(w, c);
                                    }
                                }
                                wr.focus(w, c);
                            });
                        }
                        let t = crate::i18n::t(wb.prefs.language);
                        wb.notice = if let Some(warning) = stored.warning {
                            Some(warning)
                        } else if stored.backend_label == "本地存储" {
                            Some(t.img_saved_to(&stored.markdown_url))
                        } else {
                            Some(t.img_uploaded_to(stored.backend_label))
                        };
                    }
                    Err(err) => {
                        wb.notice = Some(crate::i18n::t(wb.prefs.language).img_insert_failed(&err));
                    }
                }
                c.notify();
            });
        })
        .detach();
    }

    /// Handle Escape key in strict top-of-stack overlay priority before upstream panels.
    pub(in crate::desktop) fn ext_handle_escape(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.ext_host.drawer_delete_confirm.is_some() {
            self.ext_cancel_delete_drawer(w, cx);
            return true;
        }
        if self.ext_host.chart_modal_open {
            self.ext_close_chart_modal(w, cx);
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
        // Workbench panels and the floating find/replace bar render above the floating
        // drawer sheet, so Esc / dismiss must close them first before closing the drawer.
        if self.panel.is_some() || self.search_open {
            return false;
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
    let max_term_len = glossary.max_term_len();
    if max_term_len == 0 {
        return None;
    }
    let doc = prose.doc();
    let rpos = doc.resolve(pos).ok()?;
    let parent = rpos.parent();
    // Auto-highlight is intentionally disabled on code blocks and headings (matching `blocks.rs`).
    if !parent.inline_content() || matches!(parent.ty().name(), "codeBlock" | "heading") {
        return None;
    }
    let block_start = rpos.start(rpos.depth);
    let offset_u16 = pos.saturating_sub(block_start);
    let mut text = String::new();
    let mut occupied: Vec<Range<usize>> = Vec::new();
    let mut target_byte: Option<usize> = None;
    let mut cur_u16 = 0usize;
    let mut prev_text_marks: Option<&[crate::rich_editor::model::Mark]> = None;

    for i in 0..parent.child_count() {
        let child = parent.child(i);
        if child.is_text() {
            let marks = child.marks();
            // Render-time auto-highlighting runs per text child (does not cross mark boundaries
            // such as bold/italic); insert a barrier so hover/click matches rendered capsules 1:1.
            if let Some(prev) = prev_text_marks
                && prev != marks
            {
                let b = text.len();
                text.push('\u{FFFC}');
                occupied.push(b..text.len());
            }
            prev_text_marks = Some(marks);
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
            let blocked = marks
                .iter()
                .any(|m| matches!(m.ty().name(), "code" | "link" | "raw"));
            text.push_str(s);
            if blocked {
                occupied.push(byte_start..text.len());
            } else if s.contains('$') {
                for (m_start, m_end, _) in crate::rich_editor::formats::find_inline_math_ranges(s) {
                    occupied.push((byte_start + m_start)..(byte_start + m_end));
                }
            }
            cur_u16 += u16_len;
        } else if child.ty().name() == "hardBreak" {
            prev_text_marks = None;
            let b = text.len();
            text.push('\n');
            occupied.push(b..b + 1);
            cur_u16 += 1;
        } else {
            prev_text_marks = None;
            // Preserve UTF-16 offset alignment across non-text inline leaf nodes (e.g. inline images).
            let b = text.len();
            text.push('\u{FFFC}');
            occupied.push(b..text.len());
            cur_u16 += child.node_size();
        }
    }

    // Never auto-trigger popovers inside a glossary definition line (`*[Term]: def`) even when
    // the local hover window starts past column 0.
    if markverse_ext_knowledge::glossary::parse_abbr_line(&text).is_some() {
        return None;
    }

    let tb = target_byte?;
    // Scan only a bounded char-boundary window around `tb` so hovering over long paragraphs stays O(1).
    let radius = max_term_len.saturating_mul(2).saturating_add(4);
    let mut win_start = tb.saturating_sub(radius);
    while win_start > 0 && !text.is_char_boundary(win_start) {
        win_start -= 1;
    }
    let mut win_end = tb.saturating_add(radius).min(text.len());
    while win_end < text.len() && !text.is_char_boundary(win_end) {
        win_end += 1;
    }
    let local_tb = tb - win_start;
    let local_occupied: Vec<Range<usize>> = occupied
        .iter()
        .filter(|r| r.end > win_start && r.start < win_end)
        .map(|r| (r.start.max(win_start) - win_start)..(r.end.min(win_end) - win_start))
        .collect();

    let hits = find_auto_term_ranges(&text[win_start..win_end], &local_occupied, glossary);
    let all_entries = glossary.all_entries();
    hits.into_iter()
        .find(|(r, _)| local_tb >= r.start && local_tb < r.end)
        .map(|(_, entry_idx)| {
            let entry = &all_entries[entry_idx];
            (
                ResolvedTerm {
                    term: entry.term.clone(),
                    definition: Some(entry.definition.clone()),
                    scope: entry.scope,
                    explicit: false,
                },
                None,
            )
        })
}

/// Extension-owned direct-click target (drawer link or glossary term) probed
/// before `Writer::mouse_down` mutates selection, keeping upstream `navigation.rs`
/// free of extension URI parsing and duplicate event dispatch.
pub(crate) enum ExtDirectClick {
    Drawer {
        id: String,
        title: String,
    },
    Term {
        resolved: ResolvedTerm,
        prose_range: Option<Range<usize>>,
    },
}

impl ExtDirectClick {
    pub(crate) fn probe(
        prose: &crate::prose_engine::ProseEngine,
        pos: usize,
        glossary: &GlossaryIndex,
        auto_highlight: bool,
    ) -> Option<Self> {
        if let Some((_, _, label, href)) = prose.link_info_at(pos)
            && let Some(id) = markverse_ext_knowledge::drawer_store::parse_drawer_href(&href)
        {
            return Some(Self::Drawer { id, title: label });
        }
        resolve_term_at_pos(prose, pos, glossary, auto_highlight).map(|(resolved, prose_range)| {
            Self::Term {
                resolved,
                prose_range,
            }
        })
    }

    pub(crate) fn is_ext_href(href: &str) -> bool {
        markverse_ext_knowledge::glossary::parse_term_href(href).is_some()
            || markverse_ext_knowledge::drawer_store::parse_drawer_href(href).is_some()
    }

    pub(crate) fn into_changed(self, anchor: Point<Pixels>) -> crate::desktop::writer::Changed {
        match self {
            Self::Drawer { id, title } => {
                crate::desktop::writer::Changed::OpenDrawerLink { id, title }
            }
            Self::Term {
                resolved,
                prose_range,
            } => crate::desktop::writer::Changed::ClickTerm(crate::desktop::ext::TermHit {
                resolved,
                prose_range,
                anchor,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prose_engine::ProseEngine;

    fn sample_glossary() -> GlossaryIndex {
        GlossaryIndex::build(
            Vec::new(),
            vec![TermEntry {
                id: None,
                term: "PE".into(),
                definition: "市盈率".into(),
                scope: TermScope::Workspace,
            }],
            Vec::new(),
        )
    }

    #[::core::prelude::v1::test]
    fn resolve_term_at_pos_matches_renderer_boundaries_for_headings_marks_and_abbr() {
        let glossary = sample_glossary();
        let u16_pos = |plain: &str, byte_idx: usize| -> usize {
            1 + crate::rich_editor::model::utf16_len(&plain[..byte_idx])
        };

        // 1. Heading suppresses auto-highlighted `PE`, but still honors explicit `[PE](term:)`.
        let heading = ProseEngine::from_markdown("## 观察 PE 与 [PE](term:)\n");
        let plain = heading.doc().text_content();
        let first_pe = u16_pos(&plain, plain.find("PE").unwrap());
        assert!(resolve_term_at_pos(&heading, first_pe, &glossary, true).is_none());
        let second_pe = u16_pos(&plain, plain.rfind("PE").unwrap());
        let explicit = resolve_term_at_pos(&heading, second_pe, &glossary, true)
            .expect("explicit term in heading must still resolve");
        assert!(explicit.0.explicit);
        assert_eq!(explicit.0.definition.as_deref(), Some("市盈率"));

        // 2. Cross-mark split `**P**E` must NOT trigger auto-highlight hover/click.
        let split_mark = ProseEngine::from_markdown("观察 **P**E 指标\n");
        let split_plain = split_mark.doc().text_content();
        let p_pos = u16_pos(&split_plain, split_plain.find("PE").unwrap());
        assert!(resolve_term_at_pos(&split_mark, p_pos, &glossary, true).is_none());

        // 3. Long `*[Term]: ...` glossary definition line never spawns a ghost popover.
        let abbr = ProseEngine::from_markdown(
            "*[PE]: 这是一段很长的定义说明文本，故意写长以超过局部扫描窗口半径，并在尾部再提一次 PE\n",
        );
        let abbr_plain = abbr.doc().text_content();
        let tail_pe = u16_pos(&abbr_plain, abbr_plain.rfind("PE").unwrap());
        assert!(resolve_term_at_pos(&abbr, tail_pe, &glossary, true).is_none());
    }
}
