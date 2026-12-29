//! Native IME / text-input protocol (`EntityInputHandler`) for `Writer`.

use super::source_surface::selection_rects;
use super::{Changed, Writer};
use crate::document::{Selection, utf16_to_byte};
use gpui_kit::{prelude::*, *};
use std::ops::Range;
use std::sync::OnceLock;

fn ime_debug_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("MARKVERSE_DEBUG_IME")
            .ok()
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
    })
}

fn ime_rect_key(bounds: Bounds<Pixels>) -> (i32, i32, i32, i32) {
    (
        f32::from(bounds.origin.x) as i32,
        f32::from(bounds.origin.y) as i32,
        f32::from(bounds.size.width) as i32,
        f32::from(bounds.size.height) as i32,
    )
}

pub(in crate::desktop) fn shift_ime_bounds_for_scroll(
    mut bounds: Bounds<Pixels>,
    captured_scroll_y: f32,
    cur_scroll_y: f32,
) -> Bounds<Pixels> {
    let delta = cur_scroll_y - captured_scroll_y;
    if delta.abs() >= 0.01 {
        bounds.origin.y -= px(delta);
    }
    bounds
}

/// Shared top/bottom comfort margins (in px) used by both prose/source `reveal`
/// autoscrolling and IME pending-scroll deferral.
pub(in crate::desktop) fn reveal_scroll_margins(view_h: f32) -> (f32, f32) {
    (36.0, (view_h * 0.22).clamp(48.0, 120.0))
}

impl Writer {
    /// Synchronize post-layout IME cursor coordinates with Wayland/X11/OS text
    /// services once a frame's blocks/rows have been laid out. Returns `true`
    /// when a scroll jump occurred this frame and the caller should schedule a
    /// post-scroll repaint via `cx.notify()`.
    pub(in crate::desktop) fn sync_ime_after_prepaint(
        &mut self,
        bounds: Bounds<Pixels>,
        cur_scroll_y: f32,
        scroll_changed: bool,
        window: &mut Window,
    ) -> bool {
        let viewport = self.scroll.bounds();
        let in_viewport = bounds.bottom() > viewport.top() && bounds.top() < viewport.bottom();
        if in_viewport {
            self.last_ime_bounds = Some((cur_scroll_y, bounds));
        }
        if scroll_changed || self.scroll_anim.is_some() || self.dragging {
            // Scroll or drag is still settling: defer `invalidate_character_coordinates`
            // until the post-scroll frame lays out so Wayland never sees a pre-scroll
            // downward flash before snapping back up.
            self.ime_coords_dirty = true;
            return scroll_changed;
        }
        if in_viewport {
            let key = ime_rect_key(bounds);
            if self.ime_coords_dirty || self.last_sent_ime_rect != Some(key) {
                self.ime_coords_dirty = false;
                self.last_sent_ime_rect = Some(key);
                if ime_debug_enabled() {
                    eprintln!("[ime] post-prepaint invalidate -> {:?}", key);
                }
                window.invalidate_character_coordinates();
            }
        } else {
            // Caret scrolled off screen; mark dirty so it resyncs when visible again.
            self.ime_coords_dirty = true;
        }
        false
    }
}

impl EntityInputHandler for Writer {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        if self.is_prose_mode() {
            let (_, _, text) = self.prose.active_textblock_snapshot()?;
            let s = utf16_to_byte(&text, range.start, false);
            let e = utf16_to_byte(&text, range.end, true);
            let s_u16 = text[..s].encode_utf16().count();
            let e_u16 = text[..e].encode_utf16().count();
            *actual = Some(s_u16..e_u16);
            return Some(text[s..e].to_owned());
        }
        let range = self.editor.byte_range(range);
        *actual = Some(self.editor.utf16_range(range.clone()));
        Some(self.editor.text()[range].to_owned())
    }
    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        if self.is_prose_mode() {
            let (start, end, _) = self.prose.active_textblock_snapshot()?;
            let sel = self.prose.selection();
            let from = sel.from().clamp(start, end) - start;
            let to = sel.to().clamp(start, end) - start;
            return Some(UTF16Selection {
                range: from..to,
                reversed: sel.anchor() > sel.head(),
            });
        }
        let s = self.editor.selection();
        Some(UTF16Selection {
            range: self.editor.utf16_range(s.range()),
            reversed: s.anchor > s.head,
        })
    }
    fn set_selected_text_range(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.caret_placed = true;
        self.caret_downstream = true;
        if self.is_prose_mode() {
            if let Some((start, end, _)) = self.prose.active_textblock_snapshot() {
                let a = (start + range.start).min(end);
                let b = (start + range.end).min(end);
                let cur = self.prose.selection();
                if cur.anchor() != a || cur.head() != b {
                    self.prose.set_text_selection(a, b);
                    self.prose_overlay_dirty = true;
                    self.changed(window, cx);
                }
            }
            return;
        }
        let range = self.editor.byte_range(range);
        let _ = self.editor.select_native(Selection {
            anchor: range.start,
            head: range.end,
        });
        self.changed(window, cx);
    }
    fn text_length_utf16(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        if self.is_prose_mode() {
            let (_, _, text) = self.prose.active_textblock_snapshot()?;
            return Some(text.encode_utf16().count());
        }
        Some(self.editor.text().encode_utf16().count())
    }
    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        if self.is_prose_mode() {
            let pre = self.prose.preedit()?;
            let (start, end, _) = self.prose.active_textblock_snapshot()?;
            let from = pre.from.clamp(start, end) - start;
            let to = pre.to.clamp(start, end) - start;
            return Some(from..to);
        }
        self.editor
            .marked_range()
            .map(|r| self.editor.utf16_range(r))
    }
    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.preedit_anchor_bounds = None;
        if self.is_prose_mode() {
            if self.prose.preedit().is_some() {
                self.prose.cancel_preedit();
                self.caret_downstream = true;
                self.ime_coords_dirty = true;
            }
            if self.slash_resume {
                self.slash = Some(0);
                self.slash_resume = false;
            }
            self.changed(window, cx);
            return;
        }
        let _ = self.editor.commit_composition(None);
        if self.slash_resume {
            self.slash = Some(0);
            self.slash_resume = false;
        }
        self.changed(window, cx);
    }
    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only {
            if !text.is_empty() {
                cx.emit(Changed::ReadOnlyHint);
            }
            return;
        }
        self.caret_placed = true;
        self.caret_downstream = true;
        self.selected_image = None;
        self.table_multi_select = None;
        if let Some(mut ghost) = self.ghost_ink.take() {
            ghost.cancel();
        }
        // Typing while the compact Magic Wand spell pill is open seamlessly expands it
        // into the single-line Spotlight input capsule with the first keystroke preserved.
        if !text.is_empty()
            && !self.inline_ai_input_open
            && matches!(
                self.inline_ai.as_ref().map(|s| &s.phase),
                Some(crate::ai::InlineAiPhase::Prompting)
            )
        {
            let cur = self.inline_ai_morph_t(cx);
            self.inline_ai_input_open = true;
            self.inline_ai_morph = if cx.reduce_motion() {
                None
            } else {
                Some((cx.background_executor().now(), cur, 1.0))
            };
            if let Some(input) = &self.inline_ai_prompt {
                let initial = text.to_owned();
                input.update(cx, |st, c| st.set_value(initial, window, c));
                window.focus(&input.focus_handle(cx), cx);
            }
            cx.notify();
            return;
        }
        if self.is_prose_mode() {
            self.preedit_anchor_bounds = None;
            let trigger = text == "/" && self.prose.can_open_slash();
            let had_preedit = self.prose.preedit().is_some();
            if had_preedit {
                self.prose.commit_preedit(text);
            } else {
                if let Some(r) = range
                    && let Some((start, end, _)) = self.prose.active_textblock_snapshot()
                {
                    let a = (start + r.start).min(end);
                    let b = (start + r.end).min(end);
                    let cur = self.prose.selection();
                    if cur.anchor() != a || cur.head() != b {
                        self.prose.set_text_selection(a, b);
                    }
                }
                self.prose.set_auto_pairs(self.auto_pairs);
                self.prose.insert_text(text);
            }
            self.caret_downstream = true;
            self.ime_coords_dirty = true;
            if trigger || self.slash_resume || self.slash.is_some() {
                self.slash = Some(0);
            }
            self.slash_resume = false;
            if self.slash.is_some() {
                self.slash_scroll.scroll_to_item(0);
            }
            self.after_prose_edit(window, cx);
            return;
        }
        let now = std::time::Instant::now();
        let before = self.editor.document.selection();
        let revision = self.editor.document.revision();
        let typing = range.is_none()
            && self.editor.marked_range().is_none()
            && !text.is_empty()
            && !text.contains(['\r', '\n']);
        let group = typing
            && before.range().is_empty()
            && self.last_typing.is_some_and(|(time, version, head)| {
                now.duration_since(time).as_millis() < 750
                    && version == revision
                    && head == before.head
            });
        let trigger = text == "/" && self.editor.can_open_slash();
        let range = range.map(|r| self.editor.byte_range(r));
        let _ = self.editor.replace_native(range, text);
        if group {
            self.editor.document.coalesce_typing();
        }
        self.last_typing = typing.then_some((
            now,
            self.editor.document.revision(),
            self.editor.document.selection().head,
        ));
        if trigger || self.slash_resume || self.slash.is_some() {
            self.slash = Some(0)
        }
        self.slash_resume = false;
        if self.slash.is_some() {
            self.slash_scroll.scroll_to_item(0);
        }
        self.changed(window, cx);
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only {
            if !text.is_empty() {
                cx.emit(Changed::ReadOnlyHint);
            }
            return;
        }
        self.caret_placed = true;
        self.caret_downstream = true;
        if self.is_prose_mode() {
            let starting_preedit = self.prose.preedit().is_none();
            let mut selection_changed = false;
            if let Some(r) = range
                && starting_preedit
                && let Some((start, end, _)) = self.prose.active_textblock_snapshot()
            {
                let a = (start + r.start).min(end);
                let b = (start + r.end).min(end);
                let cur = self.prose.selection();
                if cur.anchor() != a || cur.head() != b {
                    self.prose.set_text_selection(a, b);
                    selection_changed = true;
                }
            }
            if starting_preedit && !text.is_empty() {
                let cur_scroll_y = f32::from(-self.scroll.offset().y);
                let anchor_pos = self.prose.selection().from();
                let anchor = self
                    .prose_layout
                    .borrow()
                    .exact_ime_line_bounds_at_scroll(
                        anchor_pos,
                        self.caret_downstream,
                        cur_scroll_y,
                    )
                    .or_else(|| {
                        self.last_ime_bounds
                            .map(|(sy, b)| shift_ime_bounds_for_scroll(b, sy, cur_scroll_y))
                    });
                if let Some(b) = anchor {
                    self.preedit_anchor_bounds = Some((anchor_pos, cur_scroll_y, b));
                }
            } else if text.is_empty() {
                self.preedit_anchor_bounds = None;
            }
            let preedit_changed = self.prose.set_preedit(text);
            if !preedit_changed && !selection_changed && self.slash.is_none() {
                return;
            }
            self.caret_downstream = true;
            self.ime_coords_dirty = true;
            self.slash_resume |= self.slash.is_some();
            self.slash = None;
            self.changed(window, cx);
            return;
        }
        let range = range.map(|r| self.editor.byte_range(r));
        let selection =
            selected.map(|r| utf16_to_byte(text, r.start, false)..utf16_to_byte(text, r.end, true));
        let _ = self.editor.mark(range, text, selection);
        self.slash_resume |= self.slash.is_some();
        self.slash = None;
        self.changed(window, cx);
    }
    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let cur_scroll_y = f32::from(-self.scroll.offset().y);
        let fallback = || {
            self.last_ime_bounds
                .map(|(sy, b)| shift_ime_bounds_for_scroll(b, sy, cur_scroll_y))
                .unwrap_or_else(|| Bounds::new(bounds.origin, size(px(1.5), px(22.))))
        };
        if self.is_prose_mode() {
            let layout = self.prose_layout.borrow();
            if let Some(pre) = self.prose.preedit() {
                // On Wayland (`zwp_text_input_v3::Event::Done`), GPUI queries candidate bounds
                // synchronously right after `SetMarkedText`, BEFORE the next frame lays out
                // the updated preedit string. Gate freshness on `layout_prose_rev == revision()`
                // (not just `contains_pos`, which false-positives mid-paragraph) and apply live
                // scroll-delta compensation so coordinates never flash to stale lines or old
                // scroll positions.
                let fresh = layout.is_fresh_for_pos(self.prose.revision(), pre.to);
                let locked_anchor = self
                    .preedit_anchor_bounds
                    .filter(|(pos, _, _)| *pos == pre.from)
                    .map(|(_, sy, b)| shift_ime_bounds_for_scroll(b, sy, cur_scroll_y));
                let result = if fresh {
                    let target = self
                        .prose
                        .active_textblock_snapshot()
                        .map(|(start, end, _)| {
                            (start + range.start)
                                .clamp(start, end)
                                .clamp(pre.from, pre.to)
                        })
                        .unwrap_or(pre.from);
                    layout
                        .exact_ime_line_bounds_at_scroll(
                            target,
                            self.caret_downstream,
                            cur_scroll_y,
                        )
                        .or_else(|| {
                            layout.exact_ime_line_bounds_at_scroll(
                                pre.from,
                                self.caret_downstream,
                                cur_scroll_y,
                            )
                        })
                        .or(locked_anchor)
                        .unwrap_or_else(fallback)
                } else {
                    locked_anchor
                        .or_else(|| {
                            layout.exact_ime_line_bounds_at_scroll(
                                pre.from,
                                self.caret_downstream,
                                cur_scroll_y,
                            )
                        })
                        .unwrap_or_else(fallback)
                };
                if ime_debug_enabled() {
                    eprintln!(
                        "[ime] bounds_for_range(preedit={:?}, req={:?}, fresh={}) -> {:?}",
                        pre.from..pre.to,
                        range,
                        fresh,
                        ime_rect_key(result)
                    );
                }
                return Some(result);
            }
            if self.dragging || self.scroll_anim.is_some() {
                self.ime_coords_dirty = true;
                self.last_sent_ime_rect = None;
                return None;
            }
            let target = if let Some((start, end, _)) = self.prose.active_textblock_snapshot() {
                (start + range.start).clamp(start, end)
            } else {
                self.prose.selection().head()
            };
            let exact =
                layout.exact_ime_line_bounds_at_scroll(target, self.caret_downstream, cur_scroll_y);
            let result = exact
                .or_else(|| {
                    self.last_ime_bounds
                        .map(|(sy, b)| shift_ime_bounds_for_scroll(b, sy, cur_scroll_y))
                })
                .or_else(|| {
                    layout
                        .ime_bounds_for_pos(target, self.caret_downstream)
                        .map(|b| {
                            shift_ime_bounds_for_scroll(b, layout.layout_scroll_y, cur_scroll_y)
                        })
                })
                .unwrap_or_else(fallback);
            let viewport = self.scroll.bounds();
            let view_h = f32::from(viewport.size.height);
            let in_viewport = view_h <= 1.0
                || (result.bottom() > viewport.top() && result.top() < viewport.bottom());
            if self.reveal {
                // `next_frame_callbacks` (`invalidate_character_coordinates`) runs before
                // `window.draw()`. If layout is stale or `ProseTailHook::prepaint` is about to
                // scroll the caret into the comfort margin, defer this update until the
                // post-scroll frame so Wayland never sees a pre-scroll downward flash.
                let will_scroll = self.jump_to_top
                    || self.typewriter
                    || exact.is_none()
                    || layout.layout_prose_rev != self.prose.revision()
                    || if view_h > 40.0 {
                        let (margin_top, margin_bottom) = reveal_scroll_margins(view_h);
                        let max_y = f32::from(self.scroll.max_offset().y).abs();
                        let rel_top = f32::from(result.top() - viewport.top());
                        let rel_bot = f32::from(result.bottom() - viewport.top());
                        (rel_top < margin_top && cur_scroll_y > 0.5)
                            || (rel_bot > view_h - margin_bottom && cur_scroll_y < max_y - 0.5)
                    } else {
                        false
                    };
                if will_scroll {
                    self.ime_coords_dirty = true;
                    self.last_sent_ime_rect = None;
                    if ime_debug_enabled() {
                        eprintln!(
                            "[ime] bounds_for_range deferred (pending reveal, caret={target})"
                        );
                    }
                    return None;
                }
            }
            if !in_viewport {
                self.ime_coords_dirty = true;
                self.last_sent_ime_rect = None;
                return None;
            }
            if ime_debug_enabled() {
                eprintln!(
                    "[ime] bounds_for_range(caret={}, req={:?}) -> {:?}",
                    target,
                    range,
                    ime_rect_key(result)
                );
            }
            return Some(result);
        }
        if self.editor.marked_range().is_none() && (self.dragging || self.scroll_anim.is_some()) {
            self.ime_coords_dirty = true;
            self.last_sent_ime_rect = None;
            return None;
        }
        let range = self.editor.byte_range(range);
        let exact = self
            .caret(range.start)
            .map(|b| shift_ime_bounds_for_scroll(b, self.source_layout_scroll_y, cur_scroll_y));
        let result = exact.unwrap_or_else(fallback);
        if self.editor.marked_range().is_none() {
            let viewport = self.scroll.bounds();
            let view_h = f32::from(viewport.size.height);
            let in_viewport = view_h <= 1.0
                || (result.bottom() > viewport.top() && result.top() < viewport.bottom());
            if self.reveal {
                let will_scroll = exact.is_none()
                    || if view_h > 40.0 {
                        let (margin_top, margin_bottom) = reveal_scroll_margins(view_h);
                        let max_y = f32::from(self.scroll.max_offset().y).abs();
                        let rel_top = f32::from(result.top() - viewport.top());
                        let rel_bot = f32::from(result.bottom() - viewport.top());
                        (rel_top < margin_top && cur_scroll_y > 0.5)
                            || (rel_bot > view_h - margin_bottom && cur_scroll_y < max_y - 0.5)
                    } else {
                        false
                    };
                if will_scroll {
                    self.ime_coords_dirty = true;
                    self.last_sent_ime_rect = None;
                    return None;
                }
            }
            if !in_viewport {
                self.ime_coords_dirty = true;
                self.last_sent_ime_rect = None;
                return None;
            }
        }
        Some(result)
    }
    fn selection_bounds_for_range(
        &mut self,
        range: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Vec<Bounds<Pixels>> {
        if self.is_prose_mode() {
            let sel = self.prose.selection();
            return self
                .prose_layout
                .borrow()
                .selection_rects(sel.from(), sel.to());
        }
        selection_rects(&self.layout, self.editor.byte_range(range))
    }
    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        if self.is_prose_mode() {
            let pos = self.prose_layout.borrow().pos_at(point)?;
            let (start, _, _) = self.prose.active_textblock_snapshot()?;
            return Some(pos.saturating_sub(start));
        }
        let at = self.hit(point);
        Some(self.editor.utf16_range(at..at).start)
    }
}
