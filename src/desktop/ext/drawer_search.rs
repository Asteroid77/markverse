//! Unified in-document + sidecar-drawer search (`Ctrl+F` / `Ctrl+H`).
//!
//! Keeps main `.md` files 100% sidecar-isolated while presenting the active document
//! and all of its attached drawers as one coherent search experience:
//! - Opening `Ctrl+F` inside a drawer (or jumping into a drawer from main search)
//!   automatically locks search to `DrawerLocked(drawer_id)`.
//! - Clicking the scope toggle button or pressing `Alt+D` unlocks to `All` (main +
//!   all drawers), and jumping back to a match outside the drawer automatically closes
//!   the open drawer without stealing focus from the search bar.
//! - Closed drawers are lazily cached per document `(mtime, size)` and pre-scanned on
//!   visible textblocks (`pulldown_cmark` + CJK emphasis preprocessing) so hit counts
//!   stay aligned with `ProseEngine::find_visual_matches` without touching disk on every
//!   keystroke.

use super::host::FileStamp;
use crate::desktop::theme::Palette;
use crate::desktop::ui::{ButtonScale, ButtonTone, UiButton};
use crate::desktop::workbench::Workbench;
use crate::desktop::writer::Writer;
use crate::search::Search;
use gpui_kit::{prelude::*, *};
use markverse_ext_knowledge::drawer_store::{read_drawer_content, resolve_doc_drawer_dir};
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use std::{borrow::Cow, collections::HashMap, ops::Range, path::Path};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum DrawerSearchScope {
    /// Search across the main document and all drawers attached to it.
    #[default]
    All,
    /// Locked strictly to the currently open drawer (`drawer_id`).
    DrawerLocked(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum ActiveSearchCursor {
    #[default]
    None,
    Main(usize),
    Drawer {
        drawer_id: String,
        index: usize,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DrawerHitSummary {
    pub drawer_id: String,
    pub title: String,
    pub count: usize,
}

#[derive(Clone, Debug)]
struct CachedDrawerText {
    stamp: FileStamp,
    visual_blocks: Vec<String>,
}

/// Bounded per-document drawer search coordinator owned by `ExtHost`.
#[derive(Default)]
pub(crate) struct DrawerSearchState {
    pub(crate) scope: DrawerSearchScope,
    pub(crate) cursor: ActiveSearchCursor,
    /// Exact matches inside the currently open `drawer_writer`.
    pub(crate) open_drawer_matches: Vec<Range<usize>>,
    /// Captured prose selection inside the currently open drawer when `scoped` is toggled on.
    pub(crate) open_drawer_prose_scope: Option<Range<usize>>,
    /// Ordered hit summaries for drawers matching the current query.
    pub(crate) summaries: Vec<DrawerHitSummary>,
    /// True while the pointer hovers inside `#floating-search` so outside-click dismissal
    /// on `#ext-drawer-sheet` never closes the drawer when interacting with the search bar.
    pub(crate) pointer_in_search_bar: bool,
    /// Bounded cache (`<= MAX_DRAWERS_PER_DOC`) of closed-drawer visible textblocks for the
    /// active document, cleared immediately on tab/document switch.
    cache: HashMap<String, CachedDrawerText>,
}

impl DrawerSearchState {
    pub(crate) fn clear_session(&mut self) {
        self.scope = DrawerSearchScope::All;
        self.cursor = ActiveSearchCursor::None;
        self.open_drawer_matches.clear();
        self.open_drawer_prose_scope = None;
        self.summaries.clear();
        self.pointer_in_search_bar = false;
    }

    pub(crate) fn clear_cache(&mut self) {
        self.cache.clear();
    }

    pub(crate) fn invalidate_drawer(&mut self, drawer_id: &str) {
        self.cache.remove(drawer_id);
    }

    pub(crate) fn is_drawer_locked(&self) -> bool {
        matches!(self.scope, DrawerSearchScope::DrawerLocked(_))
    }

    pub(crate) fn locked_drawer_id(&self) -> Option<&str> {
        match &self.scope {
            DrawerSearchScope::DrawerLocked(id) => Some(id.as_str()),
            DrawerSearchScope::All => None,
        }
    }

    pub(crate) fn total_drawer_hits(&self) -> usize {
        self.summaries.iter().map(|s| s.count).sum()
    }

    pub(crate) fn drawer_hit_count(&self, drawer_id: &str) -> usize {
        self.summaries
            .iter()
            .find(|s| s.drawer_id == drawer_id)
            .map_or(0, |s| s.count)
    }
}

/// Pure navigation decision returned by [`plan_search_step`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum StepOutcome {
    Noop,
    GoMain { index: usize, close_drawer: bool },
    StayDrawer { drawer_id: String, index: usize },
    JumpAndLockDrawer { drawer_id: String, from_end: bool },
}

/// Pure state-transition planner for Next/Previous match navigation across main doc & drawers.
pub(crate) fn plan_search_step(
    scope: &DrawerSearchScope,
    cursor: &ActiveSearchCursor,
    main_count: usize,
    summaries: &[DrawerHitSummary],
    open_drawer_id: Option<&str>,
    forward: bool,
) -> StepOutcome {
    match scope {
        DrawerSearchScope::DrawerLocked(locked_id) => {
            let count = summaries
                .iter()
                .find(|s| s.drawer_id == *locked_id)
                .map_or(0, |s| s.count);
            if count == 0 {
                return StepOutcome::Noop;
            }
            let next_idx = match cursor {
                ActiveSearchCursor::Drawer { drawer_id, index } if drawer_id == locked_id => {
                    if forward {
                        (*index + 1) % count
                    } else {
                        (*index + count - 1) % count
                    }
                }
                _ => {
                    if forward {
                        0
                    } else {
                        count - 1
                    }
                }
            };
            StepOutcome::StayDrawer {
                drawer_id: locked_id.clone(),
                index: next_idx,
            }
        }
        DrawerSearchScope::All => {
            if main_count == 0 && summaries.is_empty() {
                return StepOutcome::Noop;
            }
            let drawer_open = open_drawer_id.is_some();
            match cursor {
                ActiveSearchCursor::None => {
                    if main_count > 0 {
                        StepOutcome::GoMain {
                            index: if forward { 0 } else { main_count - 1 },
                            close_drawer: drawer_open,
                        }
                    } else {
                        let target = if forward {
                            &summaries[0]
                        } else {
                            summaries.last().unwrap()
                        };
                        StepOutcome::JumpAndLockDrawer {
                            drawer_id: target.drawer_id.clone(),
                            from_end: !forward,
                        }
                    }
                }
                ActiveSearchCursor::Main(idx) => {
                    if forward {
                        if *idx + 1 < main_count {
                            StepOutcome::GoMain {
                                index: *idx + 1,
                                close_drawer: drawer_open,
                            }
                        } else if !summaries.is_empty() {
                            StepOutcome::JumpAndLockDrawer {
                                drawer_id: summaries[0].drawer_id.clone(),
                                from_end: false,
                            }
                        } else {
                            StepOutcome::GoMain {
                                index: 0,
                                close_drawer: drawer_open,
                            }
                        }
                    } else if *idx > 0 {
                        StepOutcome::GoMain {
                            index: *idx - 1,
                            close_drawer: drawer_open,
                        }
                    } else if !summaries.is_empty() {
                        StepOutcome::JumpAndLockDrawer {
                            drawer_id: summaries.last().unwrap().drawer_id.clone(),
                            from_end: true,
                        }
                    } else {
                        StepOutcome::GoMain {
                            index: main_count - 1,
                            close_drawer: drawer_open,
                        }
                    }
                }
                ActiveSearchCursor::Drawer { drawer_id, index } => {
                    if let Some(pos) = summaries.iter().position(|s| s.drawer_id == *drawer_id) {
                        let count = summaries[pos].count;
                        if forward {
                            if *index + 1 < count {
                                return StepOutcome::StayDrawer {
                                    drawer_id: drawer_id.clone(),
                                    index: *index + 1,
                                };
                            }
                            if pos + 1 < summaries.len() {
                                return StepOutcome::JumpAndLockDrawer {
                                    drawer_id: summaries[pos + 1].drawer_id.clone(),
                                    from_end: false,
                                };
                            }
                            if main_count > 0 {
                                return StepOutcome::GoMain {
                                    index: 0,
                                    close_drawer: true,
                                };
                            }
                            return StepOutcome::JumpAndLockDrawer {
                                drawer_id: summaries[0].drawer_id.clone(),
                                from_end: false,
                            };
                        } else {
                            if *index > 0 {
                                return StepOutcome::StayDrawer {
                                    drawer_id: drawer_id.clone(),
                                    index: *index - 1,
                                };
                            }
                            if pos > 0 {
                                return StepOutcome::JumpAndLockDrawer {
                                    drawer_id: summaries[pos - 1].drawer_id.clone(),
                                    from_end: true,
                                };
                            }
                            if main_count > 0 {
                                return StepOutcome::GoMain {
                                    index: main_count - 1,
                                    close_drawer: true,
                                };
                            }
                            return StepOutcome::JumpAndLockDrawer {
                                drawer_id: summaries.last().unwrap().drawer_id.clone(),
                                from_end: true,
                            };
                        }
                    }
                    // Current drawer no longer has hits: jump to main or another matching drawer.
                    if main_count > 0 {
                        StepOutcome::GoMain {
                            index: if forward { 0 } else { main_count - 1 },
                            close_drawer: true,
                        }
                    } else {
                        let target = if forward {
                            &summaries[0]
                        } else {
                            summaries.last().unwrap()
                        };
                        StepOutcome::JumpAndLockDrawer {
                            drawer_id: target.drawer_id.clone(),
                            from_end: !forward,
                        }
                    }
                }
            }
        }
    }
}

/// Strip paired `==highlight==` delimiters so visible-text pre-scanning matches ProseMirror's
/// `highlight` mark rendering.
fn strip_highlight_markers(text: &str) -> Cow<'_, str> {
    if !text.contains("==") {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut changed = false;
    while let Some(open) = rest.find("==") {
        let inner_start = open + 2;
        let after_open = &rest[inner_start..];
        let mut matched = None;
        let mut scan = 0usize;
        while let Some(rel) = after_open[scan..].find("==") {
            let close = scan + rel;
            let inner = &after_open[..close];
            if !inner.is_empty()
                && !inner.starts_with(char::is_whitespace)
                && !inner.ends_with(char::is_whitespace)
            {
                matched = Some((inner, close + 2));
                break;
            }
            scan = close + 1;
        }
        if let Some((inner, consumed)) = matched {
            changed = true;
            out.push_str(&rest[..open]);
            out.push_str(inner);
            rest = &after_open[consumed..];
        } else {
            out.push_str(&rest[..inner_start]);
            rest = after_open;
        }
    }
    if !changed {
        return Cow::Borrowed(text);
    }
    out.push_str(rest);
    Cow::Owned(out)
}

fn is_br_html(raw: &str) -> bool {
    let trimmed = raw.trim_ascii();
    let Some(inner) = trimmed.strip_prefix('<').and_then(|r| r.strip_suffix('>')) else {
        return false;
    };
    let Some(rest) = inner
        .get(..2)
        .filter(|t| t.eq_ignore_ascii_case("br"))
        .and_then(|_| inner.get(2..))
    else {
        return false;
    };
    let rest = rest.trim_ascii_start();
    rest.is_empty() || rest == "/"
}

/// Extract visible textblocks from Markdown in the same block-scoped visual semantics
/// used by `ProseEngine::find_visual_matches` (no link URLs, no `**`/`==` delimiters,
/// no image alt text, preserving inline code / math / hard breaks / code blocks).
pub(crate) fn extract_markdown_visible_blocks(markdown: &str) -> Vec<String> {
    if markdown.is_empty() {
        return Vec::new();
    }
    let cjk_prep = crate::rich_editor::formats::preprocess_cjk_emphasis(markdown);
    let parse_src = cjk_prep.as_ref().map_or(markdown, |p| p.text.as_str());
    let parser_opts = crate::markdown::options() | Options::ENABLE_FOOTNOTES;

    let mut blocks: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut in_image_depth = 0usize;
    let mut in_code_block = false;
    let mut in_metadata = false;

    let flush = |blocks: &mut Vec<String>, cur: &mut String| {
        if !cur.is_empty() {
            blocks.push(std::mem::take(cur));
        }
    };

    for ev in Parser::new_ext(parse_src, parser_opts) {
        if in_metadata {
            if matches!(ev, Event::End(TagEnd::MetadataBlock(_))) {
                in_metadata = false;
            }
            continue;
        }
        match ev {
            Event::Start(tag) => match tag {
                Tag::MetadataBlock(_) => in_metadata = true,
                Tag::Image { .. } => in_image_depth += 1,
                Tag::CodeBlock(_) => {
                    flush(&mut blocks, &mut cur);
                    in_code_block = true;
                }
                Tag::Paragraph
                | Tag::Heading { .. }
                | Tag::TableCell
                | Tag::Item
                | Tag::BlockQuote(_) => {
                    flush(&mut blocks, &mut cur);
                }
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Image => in_image_depth = in_image_depth.saturating_sub(1),
                TagEnd::CodeBlock => {
                    // Trim single trailing newline that pulldown_cmark appends to fenced code blocks,
                    // matching ProseMirror's codeBlock text content.
                    if cur.ends_with('\n') {
                        cur.pop();
                    }
                    flush(&mut blocks, &mut cur);
                    in_code_block = false;
                }
                TagEnd::Paragraph
                | TagEnd::Heading(_)
                | TagEnd::TableCell
                | TagEnd::Item
                | TagEnd::BlockQuote(_) => {
                    flush(&mut blocks, &mut cur);
                }
                _ => {}
            },
            Event::Text(text) if in_image_depth == 0 => {
                let clean = cjk_prep
                    .as_ref()
                    .map_or(Cow::Borrowed(text.as_ref()), |p| p.strip(&text));
                if in_code_block {
                    cur.push_str(&clean);
                } else {
                    cur.push_str(&strip_highlight_markers(&clean));
                }
            }
            Event::Code(code) if in_image_depth == 0 => {
                cur.push_str(&code);
            }
            Event::InlineMath(math) if in_image_depth == 0 => {
                cur.push('$');
                cur.push_str(&math);
                cur.push('$');
            }
            Event::DisplayMath(math) if in_image_depth == 0 => {
                flush(&mut blocks, &mut cur);
                blocks.push(math.into_string());
            }
            Event::HardBreak if in_image_depth == 0 => cur.push('\n'),
            Event::SoftBreak if in_image_depth == 0 => cur.push(' '),
            Event::Html(raw) | Event::InlineHtml(raw)
                if in_image_depth == 0 && is_br_html(&raw) =>
            {
                cur.push('\n');
            }
            _ => {}
        }
    }
    flush(&mut blocks, &mut cur);
    blocks
}

/// Count matches across extracted visible blocks using block-local search flags (case/words/regex).
pub(crate) fn count_visual_matches_in_blocks(
    blocks: &[String],
    search: &Search,
    query: &str,
) -> Result<usize, String> {
    if query.is_empty() {
        return Ok(0);
    }
    let mut local = Search::default();
    local.case = search.case;
    local.words = search.words;
    local.regex = search.regex;
    let mut total = 0usize;
    for block in blocks {
        if !block.is_empty() {
            total += local.matches(block, query)?.len();
        }
    }
    Ok(total)
}

fn stat_drawer_file(path: &Path) -> FileStamp {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

fn find_writer_matches(
    writer: &Writer,
    search: &mut Search,
    query: &str,
    prose_scope: Option<Range<usize>>,
) -> Result<Vec<Range<usize>>, String> {
    if writer.uses_prose_canvas() {
        let scope = if search.scoped { prose_scope } else { None };
        writer
            .prose
            .find_visual_matches_in_scope(search, query, scope)
    } else {
        let source = writer.editor.document.source();
        search.reconcile(source);
        search.matches(source, query)
    }
}

fn reveal_writer_range(
    entity: &Entity<Writer>,
    range: Range<usize>,
    w: &mut Window,
    c: &mut Context<Workbench>,
) {
    entity.update(c, |writer, c| {
        if writer.uses_prose_canvas() {
            let prev_rev = writer.prose.committed_revision();
            writer
                .prose
                .set_text_selection_no_reveal(range.start, range.end);
            writer.caret_placed = true;
            if writer.prose.committed_revision() != prev_rev {
                writer.after_prose_edit(w, c);
            } else {
                writer.reveal = true;
                c.notify();
            }
        } else {
            writer.select_source(range, w, c);
        }
    });
}

struct ReplaceRequest<'a> {
    matches: &'a [Range<usize>],
    active_index: usize,
    all: bool,
    query: &'a str,
    replacement: &'a str,
    search: &'a Search,
}

fn replace_in_writer(
    entity: &Entity<Writer>,
    req: ReplaceRequest<'_>,
    w: &mut Window,
    c: &mut Context<Workbench>,
) -> Result<bool, String> {
    if req.matches.is_empty() || entity.read(c).read_only {
        return Ok(false);
    }
    if entity.read(c).is_prose_mode() {
        let targets: Vec<Range<usize>> = if req.all {
            req.matches.to_vec()
        } else if let Some(r) = req.matches.get(req.active_index).cloned() {
            vec![r]
        } else {
            return Ok(false);
        };
        if targets.is_empty() {
            return Ok(false);
        }
        let mut changed = false;
        entity.update(c, |writer, c| {
            if writer
                .prose
                .replace_visual_matches(&targets, req.replacement)
            {
                writer.after_prose_edit(w, c);
                changed = true;
            }
        });
        return Ok(changed);
    }
    let result = req.search.replacement(
        entity.read(c).editor.document.source(),
        req.query,
        req.replacement,
        (!req.all).then_some(req.active_index),
    )?;
    let Some((range, replaced)) = result else {
        return Ok(false);
    };
    entity.update(c, |writer, c| {
        writer.editor.cancel_composition();
        let _ = writer.editor.document.replace(range, &replaced);
        writer.editor.reproject();
        writer.select_source(writer.editor.document.selection().range(), w, c);
    });
    Ok(true)
}

impl Workbench {
    /// True if keyboard focus currently sits inside the open sidecar drawer (editor, title,
    /// or 90% immersive overlay).
    pub(in crate::desktop) fn ext_is_focus_in_drawer(&self, w: &Window, c: &App) -> bool {
        if self.ext_host.open_drawer_id.is_none() {
            return false;
        }
        if self.ext_host.drawer_expanded_90 {
            return true;
        }
        if self
            .ext_host
            .drawer_writer
            .as_ref()
            .is_some_and(|dw| dw.focus_handle(c).contains_focused(w, c))
        {
            return true;
        }
        if self
            .ext_host
            .drawer_title_input
            .focus_handle(c)
            .contains_focused(w, c)
        {
            return true;
        }
        self.ext_host.drawer_focus.contains_focused(w, c)
    }

    /// Initialize drawer search scope when `Ctrl+F` / `Ctrl+H` is invoked.
    /// Opening search while focused inside a drawer locks immediately to that drawer;
    /// pressing `Ctrl+H` / `Ctrl+F` while already focused in the search bar preserves
    /// an active drawer lock instead of unexpectedly unlocking.
    pub(in crate::desktop) fn ext_search_prepare_on_open(
        &mut self,
        prev_locked_drawer: Option<String>,
        w: &mut Window,
        c: &mut Context<Self>,
    ) {
        let in_search_bar = self.search.focus_handle(c).contains_focused(w, c)
            || self.replace.focus_handle(c).contains_focused(w, c);
        if let Some(open_id) = self.ext_host.open_drawer_id.clone()
            && (self.ext_is_focus_in_drawer(w, c)
                || (in_search_bar && prev_locked_drawer.as_deref() == Some(open_id.as_str())))
        {
            self.ext_host.drawer_search.scope = DrawerSearchScope::DrawerLocked(open_id);
            if let Some(dw) = self.ext_host.drawer_writer.clone() {
                dw.update(c, |wr, c| {
                    if wr.is_prose_mode() && wr.prose.has_inline_reveal() {
                        let prev_rev = wr.prose.committed_revision();
                        wr.prose.commit_inline_reveal();
                        wr.finish_prose_navigation(prev_rev, w, c);
                    }
                });
            }
        } else {
            self.ext_host.drawer_search.scope = DrawerSearchScope::All;
        }
        self.ext_host.drawer_search.cursor = ActiveSearchCursor::None;
    }

    /// Capture the active selection scope from the open drawer when locked to it.
    /// Returns `true` if the drawer owned the capture (so caller skips main writer).
    pub(in crate::desktop) fn ext_search_capture_scope(
        &mut self,
        only_if_non_empty: bool,
        c: &Context<Self>,
    ) -> bool {
        if !self.ext_host.drawer_search.is_drawer_locked() {
            return false;
        }
        let Some(dw) = self.ext_host.drawer_writer.as_ref() else {
            return false;
        };
        let writer = dw.read(c);
        if writer.uses_prose_canvas() {
            let sel = writer.prose.selection();
            if !sel.empty() {
                self.ext_host.drawer_search.open_drawer_prose_scope = Some(sel.from()..sel.to());
            } else if !only_if_non_empty {
                self.ext_host.drawer_search.open_drawer_prose_scope = None;
            }
        } else {
            let range = writer.editor.document.selection().range();
            if !range.is_empty() || !only_if_non_empty {
                self.search_options
                    .begin(writer.editor.document.source(), range);
            }
        }
        true
    }

    /// Synchronize bubble suppression on the open drawer `Writer` alongside main tabs.
    pub(in crate::desktop) fn ext_search_sync_drawer_bubble(
        &self,
        suppress: bool,
        c: &mut Context<Self>,
    ) {
        let Some(dw) = self.ext_host.drawer_writer.clone() else {
            return;
        };
        dw.update(c, |writer, c| {
            let mut changed = false;
            if writer.suppress_bubble != suppress {
                writer.suppress_bubble = suppress;
                changed = true;
            }
            if !suppress
                && (!writer.search_matches.is_empty() || writer.search_active_match.is_some())
            {
                writer.search_matches.clear();
                writer.search_active_match = None;
                changed = true;
            }
            if changed {
                c.notify();
            }
        });
    }

    /// Push exact match highlights to `drawer_writer` (and return whether main writer should
    /// display highlights & which active index belongs to main).
    pub(in crate::desktop) fn ext_search_sync_highlights(
        &self,
        c: &mut Context<Self>,
    ) -> (bool, Option<usize>) {
        let open_id = self.ext_host.open_drawer_id.as_deref();
        let locked = self.ext_host.drawer_search.is_drawer_locked();

        let (drawer_matches, drawer_active) = if self.search_open && open_id.is_some() {
            let active = match &self.ext_host.drawer_search.cursor {
                ActiveSearchCursor::Drawer { drawer_id, index }
                    if Some(drawer_id.as_str()) == open_id
                        && !self.ext_host.drawer_search.open_drawer_matches.is_empty() =>
                {
                    Some((*index).min(self.ext_host.drawer_search.open_drawer_matches.len() - 1))
                }
                _ => None,
            };
            (
                self.ext_host.drawer_search.open_drawer_matches.clone(),
                active,
            )
        } else {
            (Vec::new(), None)
        };

        if let Some(dw) = self.ext_host.drawer_writer.clone() {
            dw.update(c, |writer, c| {
                if writer.search_matches != drawer_matches
                    || writer.search_active_match != drawer_active
                {
                    writer.search_matches = drawer_matches;
                    writer.search_active_match = drawer_active;
                    c.notify();
                }
            });
        }

        let show_main = self.search_open && !locked;
        let main_active = if show_main && !self.matches.is_empty() {
            match self.ext_host.drawer_search.cursor {
                ActiveSearchCursor::Main(idx) => Some(idx.min(self.matches.len() - 1)),
                _ => None,
            }
        } else {
            None
        };
        (show_main, main_active)
    }

    /// Recompute matches across the active scope (`DrawerLocked` or `All`) and reconcile cursor.
    pub(in crate::desktop) fn ext_search_recompute(&mut self, c: &mut Context<Self>) {
        // Auto-release lock if the locked drawer was closed.
        if let DrawerSearchScope::DrawerLocked(ref locked_id) = self.ext_host.drawer_search.scope
            && (self.ext_host.open_drawer_id.as_deref() != Some(locked_id.as_str())
                || self.ext_host.drawer_writer.is_none())
        {
            self.ext_host.drawer_search.scope = DrawerSearchScope::All;
        }

        let query = self.search.read(c).value();
        self.ext_host.drawer_search.open_drawer_matches.clear();
        self.ext_host.drawer_search.summaries.clear();

        if query.is_empty() {
            self.matches.clear();
            self.match_index = 0;
            self.search_error = None;
            self.ext_host.drawer_search.cursor = ActiveSearchCursor::None;
            self.sync_writer_search_highlights(c);
            c.notify();
            return;
        }

        // Case 1: Locked strictly to the open drawer.
        if let DrawerSearchScope::DrawerLocked(locked_id) =
            self.ext_host.drawer_search.scope.clone()
        {
            self.matches.clear();
            self.match_index = 0;
            let Some(dw) = self.ext_host.drawer_writer.clone() else {
                self.ext_host.drawer_search.cursor = ActiveSearchCursor::None;
                self.sync_writer_search_highlights(c);
                c.notify();
                return;
            };
            let prose_scope = self.ext_host.drawer_search.open_drawer_prose_scope.clone();
            let outcome = {
                let wr = dw.read(c);
                find_writer_matches(wr, &mut self.search_options, query.as_str(), prose_scope)
            };
            match outcome {
                Ok(found) => {
                    self.search_error = None;
                    let count = found.len();
                    self.ext_host.drawer_search.open_drawer_matches = found;
                    if count > 0 {
                        let title = self
                            .ext_host
                            .drawers
                            .iter()
                            .find(|d| d.id == locked_id)
                            .map(|d| d.title.clone())
                            .unwrap_or_else(|| "抽屉".to_owned());
                        self.ext_host
                            .drawer_search
                            .summaries
                            .push(DrawerHitSummary {
                                drawer_id: locked_id.clone(),
                                title,
                                count,
                            });
                        let next_idx = match &self.ext_host.drawer_search.cursor {
                            ActiveSearchCursor::Drawer { drawer_id, index }
                                if *drawer_id == locked_id =>
                            {
                                (*index).min(count - 1)
                            }
                            _ => 0,
                        };
                        self.ext_host.drawer_search.cursor = ActiveSearchCursor::Drawer {
                            drawer_id: locked_id,
                            index: next_idx,
                        };
                    } else {
                        self.ext_host.drawer_search.cursor = ActiveSearchCursor::None;
                    }
                }
                Err(error) => {
                    self.search_error = Some(error);
                    self.ext_host.drawer_search.cursor = ActiveSearchCursor::None;
                }
            }
            self.sync_writer_search_highlights(c);
            c.notify();
            return;
        }

        // Case 2: `All` scope — search main document + all drawers of the active document.
        let main_outcome = if let Some(writer) = self.active_writer() {
            let prose_scope = self.prose_search_scope.clone();
            let wr = writer.read(c);
            find_writer_matches(wr, &mut self.search_options, query.as_str(), prose_scope)
        } else {
            Ok(Vec::new())
        };

        match main_outcome {
            Ok(found) => {
                self.matches = found;
                self.search_error = None;
            }
            Err(error) => {
                self.matches.clear();
                self.search_error = Some(error);
                self.match_index = 0;
                self.ext_host.drawer_search.cursor = ActiveSearchCursor::None;
                self.sync_writer_search_highlights(c);
                c.notify();
                return;
            }
        }

        // When "in selection" (`scoped`) is enabled on the main document, search only that selection.
        if !self.search_options.scoped {
            let drawers_meta = self.ext_host.drawers.clone();
            let open_id = self.ext_host.open_drawer_id.clone();
            let open_writer = self.ext_host.drawer_writer.clone();

            for meta in drawers_meta {
                if open_id.as_deref() == Some(meta.id.as_str())
                    && let Some(ref dw) = open_writer
                {
                    let mut drawer_search = Search::default();
                    drawer_search.case = self.search_options.case;
                    drawer_search.words = self.search_options.words;
                    drawer_search.regex = self.search_options.regex;
                    let found = {
                        let wr = dw.read(c);
                        find_writer_matches(wr, &mut drawer_search, query.as_str(), None)
                    };
                    if let Ok(list) = found {
                        let count = list.len();
                        self.ext_host.drawer_search.open_drawer_matches = list;
                        if count > 0 {
                            self.ext_host
                                .drawer_search
                                .summaries
                                .push(DrawerHitSummary {
                                    drawer_id: meta.id,
                                    title: meta.title,
                                    count,
                                });
                        }
                    }
                    continue;
                }

                if let Some(count) = self.ext_search_count_closed_drawer(&meta.id, query.as_str())
                    && count > 0
                {
                    self.ext_host
                        .drawer_search
                        .summaries
                        .push(DrawerHitSummary {
                            drawer_id: meta.id,
                            title: meta.title,
                            count,
                        });
                }
            }
        }

        // Reconcile active cursor cleanly without unexpectedly popping drawers open while typing.
        // If a drawer is currently open with 0 hits (e.g. user just unlocked from it via Alt+D),
        // keep cursor at `None` so pressing Enter lands on Main(0) and closes the drawer instead
        // of skipping straight to Main(1).
        let open_id = self.ext_host.open_drawer_id.as_deref();
        let next_cursor = match &self.ext_host.drawer_search.cursor {
            ActiveSearchCursor::Drawer { drawer_id, index }
                if Some(drawer_id.as_str()) == open_id
                    && !self.ext_host.drawer_search.open_drawer_matches.is_empty() =>
            {
                ActiveSearchCursor::Drawer {
                    drawer_id: drawer_id.clone(),
                    index: (*index).min(self.ext_host.drawer_search.open_drawer_matches.len() - 1),
                }
            }
            ActiveSearchCursor::Main(idx) if open_id.is_none() && !self.matches.is_empty() => {
                ActiveSearchCursor::Main((*idx).min(self.matches.len() - 1))
            }
            _ if open_id.is_none() && !self.matches.is_empty() => {
                ActiveSearchCursor::Main(self.match_index.min(self.matches.len() - 1))
            }
            _ => ActiveSearchCursor::None,
        };
        if let ActiveSearchCursor::Main(idx) = next_cursor {
            self.match_index = idx;
        } else {
            self.match_index = 0;
        }
        self.ext_host.drawer_search.cursor = next_cursor;
        self.sync_writer_search_highlights(c);
        c.notify();
    }

    /// Count visual matches inside a closed drawer using the bounded per-doc cache.
    fn ext_search_count_closed_drawer(&mut self, drawer_id: &str, query: &str) -> Option<usize> {
        let key = self.ext_host.active_doc.clone()?;
        let mem_body = self
            .ext_host
            .memory_drawers
            .get(&key.tab_id)
            .and_then(|v| v.iter().find(|(m, _)| m.id == drawer_id))
            .map(|(_, body)| body.clone());

        if let Some(body) = mem_body {
            let blocks = extract_markdown_visible_blocks(&body);
            return count_visual_matches_in_blocks(&blocks, &self.search_options, query).ok();
        }

        let doc_path = key.doc_path.as_ref()?;
        let dir = resolve_doc_drawer_dir(doc_path, key.workspace_root.as_deref());
        let file_path = dir.join(format!("{drawer_id}.md"));
        let stamp = stat_drawer_file(&file_path);

        let needs_reload = self
            .ext_host
            .drawer_search
            .cache
            .get(drawer_id)
            .is_none_or(|entry| entry.stamp != stamp);
        if needs_reload {
            let content =
                read_drawer_content(doc_path, key.workspace_root.as_deref(), drawer_id).ok()?;
            let visual_blocks = extract_markdown_visible_blocks(&content);
            self.ext_host.drawer_search.cache.insert(
                drawer_id.to_owned(),
                CachedDrawerText {
                    stamp,
                    visual_blocks,
                },
            );
        }
        let blocks = &self
            .ext_host
            .drawer_search
            .cache
            .get(drawer_id)?
            .visual_blocks;
        count_visual_matches_in_blocks(blocks, &self.search_options, query).ok()
    }

    /// Reveal the currently active match (either in main writer or open drawer writer).
    pub(in crate::desktop) fn ext_search_reveal_active(
        &mut self,
        w: &mut Window,
        c: &mut Context<Self>,
    ) {
        match self.ext_host.drawer_search.cursor.clone() {
            ActiveSearchCursor::Main(idx) => {
                if let Some(range) = self.matches.get(idx).cloned()
                    && let Some(writer) = self.active_writer()
                {
                    reveal_writer_range(&writer, range, w, c);
                }
            }
            ActiveSearchCursor::Drawer { drawer_id, index } => {
                if self.ext_host.open_drawer_id.as_deref() == Some(drawer_id.as_str())
                    && let Some(range) = self
                        .ext_host
                        .drawer_search
                        .open_drawer_matches
                        .get(index)
                        .cloned()
                    && let Some(dw) = self.ext_host.drawer_writer.clone()
                {
                    reveal_writer_range(&dw, range, w, c);
                }
            }
            ActiveSearchCursor::None => {}
        }
    }

    /// Advance to the next or previous match across the current search scope.
    pub(in crate::desktop) fn ext_search_step(
        &mut self,
        forward: bool,
        w: &mut Window,
        c: &mut Context<Self>,
    ) {
        let outcome = plan_search_step(
            &self.ext_host.drawer_search.scope,
            &self.ext_host.drawer_search.cursor,
            self.matches.len(),
            &self.ext_host.drawer_search.summaries,
            self.ext_host.open_drawer_id.as_deref(),
            forward,
        );
        match outcome {
            StepOutcome::Noop => {}
            StepOutcome::GoMain {
                index,
                close_drawer,
            } => {
                if close_drawer {
                    self.ext_close_drawer_keep_focus(w, c);
                }
                if index < self.matches.len() {
                    self.match_index = index;
                    self.ext_host.drawer_search.cursor = ActiveSearchCursor::Main(index);
                    self.sync_writer_search_highlights(c);
                    self.ext_search_reveal_active(w, c);
                    c.notify();
                }
            }
            StepOutcome::StayDrawer { drawer_id, index } => {
                if self.ext_host.open_drawer_id.as_deref() == Some(drawer_id.as_str())
                    && index < self.ext_host.drawer_search.open_drawer_matches.len()
                {
                    self.ext_host.drawer_search.cursor =
                        ActiveSearchCursor::Drawer { drawer_id, index };
                    self.sync_writer_search_highlights(c);
                    self.ext_search_reveal_active(w, c);
                    c.notify();
                }
            }
            StepOutcome::JumpAndLockDrawer {
                drawer_id,
                from_end,
            } => {
                self.ext_search_jump_to_drawer(&drawer_id, from_end, false, w, c);
            }
        }
    }

    /// Open `drawer_id`, automatically lock search to `DrawerLocked(drawer_id)`, recompute exact
    /// matches from the live `drawer_writer`, and scroll to match 0 (or last match if `from_end`).
    pub(in crate::desktop) fn ext_search_jump_to_drawer(
        &mut self,
        drawer_id: &str,
        from_end: bool,
        focus_drawer: bool,
        w: &mut Window,
        c: &mut Context<Self>,
    ) {
        if !self.ext_open_drawer_with_focus(drawer_id, focus_drawer, w, c) {
            return;
        }
        // Keep search-mode bubble suppression active on the newly created drawer writer.
        self.ext_search_sync_drawer_bubble(true, c);
        self.ext_host.drawer_search.scope = DrawerSearchScope::DrawerLocked(drawer_id.to_owned());
        self.ext_host.drawer_search.open_drawer_prose_scope = None;
        self.ext_host.drawer_search.cursor = ActiveSearchCursor::None;
        self.ext_search_recompute(c);
        let len = self.ext_host.drawer_search.open_drawer_matches.len();
        if len > 0 {
            let target_idx = if from_end { len - 1 } else { 0 };
            self.ext_host.drawer_search.cursor = ActiveSearchCursor::Drawer {
                drawer_id: drawer_id.to_owned(),
                index: target_idx,
            };
            self.sync_writer_search_highlights(c);
            self.ext_search_reveal_active(w, c);
        }
        c.notify();
    }

    /// Jump directly to the first match in the main document, closing any open drawer.
    pub(in crate::desktop) fn ext_search_jump_to_main(
        &mut self,
        w: &mut Window,
        c: &mut Context<Self>,
    ) {
        self.ext_host.drawer_search.scope = DrawerSearchScope::All;
        self.ext_close_drawer_keep_focus(w, c);
        self.ext_search_recompute(c);
        if !self.matches.is_empty() {
            self.match_index = 0;
            self.ext_host.drawer_search.cursor = ActiveSearchCursor::Main(0);
            self.sync_writer_search_highlights(c);
            self.ext_search_reveal_active(w, c);
        }
        c.notify();
    }

    /// Toggle between `DrawerLocked` (locked to current drawer) and `All` (main + all drawers).
    /// Triggered by the search-bar scope button or `Alt+D`.
    pub(in crate::desktop) fn ext_toggle_search_drawer_scope(
        &mut self,
        w: &mut Window,
        c: &mut Context<Self>,
    ) {
        if !self.search_open {
            return;
        }
        match self.ext_host.drawer_search.scope.clone() {
            DrawerSearchScope::DrawerLocked(_) => {
                // Unlock: stay on the current drawer match if any, and expose main + all drawers
                // so the user can step outside (closing the drawer when stepping into main).
                self.ext_host.drawer_search.scope = DrawerSearchScope::All;
                self.ext_search_recompute(c);
                c.notify();
            }
            DrawerSearchScope::All => {
                if let Some(open_id) = self.ext_host.open_drawer_id.clone() {
                    self.ext_host.drawer_search.scope = DrawerSearchScope::DrawerLocked(open_id);
                    self.ext_search_recompute(c);
                    self.ext_search_reveal_active(w, c);
                    c.notify();
                } else if let Some(first_hit) = self.ext_host.drawer_search.summaries.first() {
                    let target_id = first_hit.drawer_id.clone();
                    self.ext_search_jump_to_drawer(&target_id, false, false, w, c);
                }
            }
        }
    }

    /// Perform Replace / Replace All targeting whichever writer owns the active match
    /// (locked/open drawer vs main document). Never silently modifies closed drawers on disk.
    pub(in crate::desktop) fn ext_search_replace(
        &mut self,
        all: bool,
        w: &mut Window,
        c: &mut Context<Self>,
    ) {
        let query = self.search.read(c).value().to_string();
        let replacement = self.replace.read(c).value().to_string();

        match self.ext_host.drawer_search.cursor.clone() {
            ActiveSearchCursor::Drawer { drawer_id, index } => {
                if self.ext_host.open_drawer_id.as_deref() != Some(drawer_id.as_str()) {
                    return;
                }
                let Some(dw) = self.ext_host.drawer_writer.clone() else {
                    return;
                };
                if dw.read(c).is_prose_mode() && dw.read(c).prose.has_inline_reveal() {
                    dw.update(c, |writer, c| {
                        let prev_rev = writer.prose.committed_revision();
                        writer.prose.commit_inline_reveal();
                        writer.finish_prose_navigation(prev_rev, w, c);
                    });
                    self.ext_search_recompute(c);
                }
                let matches = self.ext_host.drawer_search.open_drawer_matches.clone();
                let active_idx = index.min(matches.len().saturating_sub(1));
                let mut drawer_opts = self.search_options.clone();
                if !self.ext_host.drawer_search.is_drawer_locked() {
                    drawer_opts.scoped = false;
                }
                match replace_in_writer(
                    &dw,
                    ReplaceRequest {
                        matches: &matches,
                        active_index: active_idx,
                        all,
                        query: &query,
                        replacement: &replacement,
                        search: &drawer_opts,
                    },
                    w,
                    c,
                ) {
                    Ok(true) => {
                        self.ext_host.drawer_search.invalidate_drawer(&drawer_id);
                        self.ext_schedule_drawer_save_from_search(c);
                        self.ext_search_recompute(c);
                        self.ext_search_reveal_active(w, c);
                    }
                    Ok(false) => {}
                    Err(err) => {
                        self.search_error = Some(err);
                        c.notify();
                    }
                }
            }
            ActiveSearchCursor::Main(idx) => {
                let Some(entity) = self.active_writer() else {
                    return;
                };
                if entity.read(c).is_prose_mode() && entity.read(c).prose.has_inline_reveal() {
                    entity.update(c, |writer, c| {
                        let prev_rev = writer.prose.committed_revision();
                        writer.prose.commit_inline_reveal();
                        writer.finish_prose_navigation(prev_rev, w, c);
                    });
                    self.ext_search_recompute(c);
                }
                let matches = self.matches.clone();
                let active_idx = idx.min(matches.len().saturating_sub(1));
                match replace_in_writer(
                    &entity,
                    ReplaceRequest {
                        matches: &matches,
                        active_index: active_idx,
                        all,
                        query: &query,
                        replacement: &replacement,
                        search: &self.search_options,
                    },
                    w,
                    c,
                ) {
                    Ok(true) => {
                        self.ext_search_recompute(c);
                        self.ext_search_reveal_active(w, c);
                    }
                    Ok(false) => {}
                    Err(err) => {
                        self.search_error = Some(err);
                        c.notify();
                    }
                }
            }
            ActiveSearchCursor::None => {}
        }
    }

    /// Total match count across the currently active scope (used to enable Next/Prev buttons).
    pub(in crate::desktop) fn ext_search_has_any_matches(&self) -> bool {
        if self.ext_host.drawer_search.is_drawer_locked() {
            !self.ext_host.drawer_search.open_drawer_matches.is_empty()
        } else {
            !self.matches.is_empty() || !self.ext_host.drawer_search.summaries.is_empty()
        }
    }

    /// True if Replace / Replace All can operate on the currently active match target.
    pub(in crate::desktop) fn ext_search_can_replace(&self, c: &App) -> bool {
        match &self.ext_host.drawer_search.cursor {
            ActiveSearchCursor::Main(idx) => {
                *idx < self.matches.len()
                    && self.active_writer().is_some_and(|w| !w.read(c).read_only)
            }
            ActiveSearchCursor::Drawer { drawer_id, index } => {
                self.ext_host.open_drawer_id.as_deref() == Some(drawer_id.as_str())
                    && *index < self.ext_host.drawer_search.open_drawer_matches.len()
                    && self
                        .ext_host
                        .drawer_writer
                        .as_ref()
                        .is_some_and(|w| !w.read(c).read_only)
            }
            ActiveSearchCursor::None => false,
        }
    }

    /// Format the compact `X/Y` counter displayed inside `#floating-search`.
    pub(in crate::desktop) fn ext_search_counter_text(&self) -> String {
        if self.ext_host.drawer_search.is_drawer_locked() {
            let total = self.ext_host.drawer_search.open_drawer_matches.len();
            if total == 0 {
                return "0 / 0".to_owned();
            }
            let cur = match self.ext_host.drawer_search.cursor {
                ActiveSearchCursor::Drawer { index, .. } => index.min(total - 1) + 1,
                _ => 0,
            };
            return format!("{cur}/{total}");
        }
        let main_len = self.matches.len();
        let total = main_len + self.ext_host.drawer_search.total_drawer_hits();
        if total == 0 {
            return "0 / 0".to_owned();
        }
        let cur = match &self.ext_host.drawer_search.cursor {
            ActiveSearchCursor::Main(idx) if *idx < main_len => *idx + 1,
            ActiveSearchCursor::Drawer { drawer_id, index } => {
                let mut before = main_len;
                let mut found = 0usize;
                for s in &self.ext_host.drawer_search.summaries {
                    if s.drawer_id == *drawer_id {
                        found = before + (*index).min(s.count.saturating_sub(1)) + 1;
                        break;
                    }
                    before += s.count;
                }
                found
            }
            _ => 0,
        };
        format!("{cur}/{total}")
    }

    /// Render the right-aligned drawer-scope toggle button (`仅抽屉` / `含抽屉`, bound to `Alt+D`)
    /// inside the search bar's option row. Hidden when the document has no drawers and no drawer is open.
    pub(in crate::desktop) fn ext_render_search_scope_toggle(
        &self,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.ext_host.drawers.is_empty() && self.ext_host.open_drawer_id.is_none() {
            return None;
        }
        let locked = self.ext_host.drawer_search.is_drawer_locked();
        let can_lock = self.ext_host.open_drawer_id.is_some()
            || !self.ext_host.drawer_search.summaries.is_empty();
        let label = if locked { "仅抽屉" } else { "含抽屉" };
        let tip = if locked {
            "已锁定仅搜索当前抽屉（Alt+D 切回全文与全部抽屉）"
        } else if can_lock {
            "搜索正文与全部抽屉（Alt+D 锁定仅当前/命中抽屉）"
        } else {
            "搜索正文与全部抽屉（打开抽屉或有抽屉命中后可按 Alt+D 锁定）"
        };
        let ui = f32::from(self.prefs.ui_scale);
        Some(
            div()
                .ml_auto()
                .child(
                    UiButton::new("search-drawer-scope-toggle", label, p)
                        .tone(ButtonTone::Ghost)
                        .scale(ButtonScale::Sm)
                        .active(locked)
                        .accent(locked)
                        .disabled(!locked && !can_lock)
                        .tooltip(tip)
                        .on_click(cx.listener(|s, _, w, c| {
                            s.ext_toggle_search_drawer_scope(w, c);
                        })),
                )
                .text_size(px((ui - 2.0).max(11.)))
                .into_any_element(),
        )
    }

    /// Render the compact jump summary strip below the search options when `scope == All` and
    /// drawers have hits (or a drawer is open while main doc has hits).
    pub(in crate::desktop) fn ext_render_search_drawer_strip(
        &self,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.ext_host.drawer_search.is_drawer_locked() {
            return None;
        }
        let has_drawer_hits = !self.ext_host.drawer_search.summaries.is_empty();
        let drawer_open_with_main_hits =
            self.ext_host.open_drawer_id.is_some() && !self.matches.is_empty();
        if !has_drawer_hits && !drawer_open_with_main_hits {
            return None;
        }
        let ui = f32::from(self.prefs.ui_scale);
        let main_len = self.matches.len();
        let active_is_main = matches!(
            self.ext_host.drawer_search.cursor,
            ActiveSearchCursor::Main(_)
        );

        let mut strip = div()
            .id("ext-search-drawer-strip")
            .w_full()
            .pt(px(4.))
            .border_t_1()
            .border_color(Hsla {
                a: 0.55,
                ..rgb(p.edge).into()
            })
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(4.))
            .max_h(px(64.))
            .overflow_y_scroll();

        if main_len > 0 {
            let main_label = format!("正文 ({main_len})");
            strip = strip.child(
                UiButton::new("ext-search-jump-main", main_label, p)
                    .tone(ButtonTone::Ghost)
                    .scale(ButtonScale::Sm)
                    .active(active_is_main)
                    .accent(active_is_main)
                    .tooltip("跳转到正文命中（若抽屉已打开将自动收起）")
                    .on_click(cx.listener(|s, _, w, c| {
                        s.ext_search_jump_to_main(w, c);
                    })),
            );
        }

        for (idx, item) in self.ext_host.drawer_search.summaries.iter().enumerate() {
            let target_id = item.drawer_id.clone();
            let is_active = matches!(
                &self.ext_host.drawer_search.cursor,
                ActiveSearchCursor::Drawer { drawer_id, .. } if *drawer_id == item.drawer_id
            );
            let short_title: String = if item.title.chars().count() > 14 {
                let prefix: String = item.title.chars().take(13).collect();
                format!("{prefix}…")
            } else {
                item.title.clone()
            };
            let label = format!("{short_title} ({})", item.count);
            let tip = format!(
                "打开抽屉「{}」并锁定搜索（共 {} 处命中）",
                item.title, item.count
            );
            strip = strip.child(
                UiButton::new(("ext-search-jump-drawer", idx), label, p)
                    .tone(ButtonTone::Ghost)
                    .scale(ButtonScale::Sm)
                    .active(is_active)
                    .accent(is_active)
                    .tooltip(tip)
                    .on_click(cx.listener(move |s, _, w, c| {
                        s.ext_search_jump_to_drawer(&target_id, false, false, w, c);
                    })),
            );
        }

        Some(strip.text_size(px((ui - 2.0).max(11.))).into_any_element())
    }

    /// Context-aware label for the "Replace All" button so users always know whether
    /// Replace All targets the locked drawer or the main document.
    pub(in crate::desktop) fn ext_search_replace_all_label(&self) -> String {
        let base = crate::i18n::t(self.prefs.language).search_replace_all_btn;
        if self.ext_host.drawer_search.is_drawer_locked()
            || matches!(
                self.ext_host.drawer_search.cursor,
                ActiveSearchCursor::Drawer { .. }
            )
        {
            format!("{base}(抽屉)")
        } else if !self.ext_host.drawer_search.summaries.is_empty() {
            format!("{base}(正文)")
        } else {
            base.to_owned()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prose_engine::ProseEngine;

    fn sum(id: &str, count: usize) -> DrawerHitSummary {
        DrawerHitSummary {
            drawer_id: id.to_owned(),
            title: id.to_owned(),
            count,
        }
    }

    #[::core::prelude::v1::test]
    fn visible_block_extractor_matches_prose_engine_visual_search_across_markdown_constructs() {
        let md = "\
# 标题含**「金字塔」**测试

分析**「金字塔」**和==金字塔==策略，参考[正文链接](https://example.com/金字塔-url)与`金字塔代码`。

![金字塔图片alt](assets/金字塔.png)

| 列1 | 列2 |
| --- | --- |
| 上行金字塔<br>下行金字塔 | 普通格 |

```rust
let 金字塔 = 1;
```
";
        let eng = ProseEngine::from_markdown(md);
        let search = Search::default();
        let prose_hits = eng.find_visual_matches(&search, "金字塔").unwrap();
        let blocks = extract_markdown_visible_blocks(md);
        let extracted_count = count_visual_matches_in_blocks(&blocks, &search, "金字塔").unwrap();
        assert_eq!(
            extracted_count,
            prose_hits.len(),
            "closed-drawer visual count must match ProseEngine::find_visual_matches exactly; blocks={blocks:?}"
        );
        // Must NOT match hidden link URL or image alt text.
        assert_eq!(
            count_visual_matches_in_blocks(&blocks, &search, "example.com").unwrap(),
            0
        );
        assert_eq!(
            count_visual_matches_in_blocks(&blocks, &search, "金字塔图片alt").unwrap(),
            0
        );
    }

    #[::core::prelude::v1::test]
    fn step_planner_locks_on_entering_drawer_and_closes_drawer_when_leaving_after_unlock() {
        let summaries = vec![sum("d1", 2), sum("d2", 1)];

        // 1. Stepping past last main match jumps into d1 and locks.
        assert_eq!(
            plan_search_step(
                &DrawerSearchScope::All,
                &ActiveSearchCursor::Main(1),
                2,
                &summaries,
                None,
                true,
            ),
            StepOutcome::JumpAndLockDrawer {
                drawer_id: "d1".into(),
                from_end: false,
            }
        );

        // 2. While locked to d1, forward/backward strictly wrap inside d1 and never escape.
        let locked = DrawerSearchScope::DrawerLocked("d1".into());
        assert_eq!(
            plan_search_step(
                &locked,
                &ActiveSearchCursor::Drawer {
                    drawer_id: "d1".into(),
                    index: 1,
                },
                2,
                &summaries,
                Some("d1"),
                true,
            ),
            StepOutcome::StayDrawer {
                drawer_id: "d1".into(),
                index: 0,
            }
        );
        assert_eq!(
            plan_search_step(
                &locked,
                &ActiveSearchCursor::Drawer {
                    drawer_id: "d1".into(),
                    index: 0,
                },
                2,
                &summaries,
                Some("d1"),
                false,
            ),
            StepOutcome::StayDrawer {
                drawer_id: "d1".into(),
                index: 1,
            }
        );

        // 3. After unlocking to `All`, stepping past d1 enters d2 and locks; stepping past d2 wraps
        //    back into main match 0 with `close_drawer: true`.
        assert_eq!(
            plan_search_step(
                &DrawerSearchScope::All,
                &ActiveSearchCursor::Drawer {
                    drawer_id: "d1".into(),
                    index: 1,
                },
                2,
                &summaries,
                Some("d1"),
                true,
            ),
            StepOutcome::JumpAndLockDrawer {
                drawer_id: "d2".into(),
                from_end: false,
            }
        );
        assert_eq!(
            plan_search_step(
                &DrawerSearchScope::All,
                &ActiveSearchCursor::Drawer {
                    drawer_id: "d2".into(),
                    index: 0,
                },
                2,
                &summaries,
                Some("d2"),
                true,
            ),
            StepOutcome::GoMain {
                index: 0,
                close_drawer: true,
            }
        );

        // 4. Backward from d1[0] after unlock wraps to main's last match with `close_drawer: true`.
        assert_eq!(
            plan_search_step(
                &DrawerSearchScope::All,
                &ActiveSearchCursor::Drawer {
                    drawer_id: "d1".into(),
                    index: 0,
                },
                2,
                &summaries,
                Some("d1"),
                false,
            ),
            StepOutcome::GoMain {
                index: 1,
                close_drawer: true,
            }
        );

        // 5. When main has 0 matches and only drawers match, pressing Enter jumps straight into d1.
        assert_eq!(
            plan_search_step(
                &DrawerSearchScope::All,
                &ActiveSearchCursor::None,
                0,
                &summaries,
                None,
                true,
            ),
            StepOutcome::JumpAndLockDrawer {
                drawer_id: "d1".into(),
                from_end: false,
            }
        );
    }
}
