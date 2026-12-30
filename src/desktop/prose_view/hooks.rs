//! Lightweight GPUI layout-probe elements and horizontal code-scroll wrapper.

use super::layout::ProseLayout;
use crate::desktop::writer::Writer;
use gpui_kit::{IntoElement, component::scroll::ScrollableElement, prelude::*, *};
use std::{cell::RefCell, rc::Rc};

#[derive(IntoElement)]
pub(super) struct CodeHorizontalScroll {
    pub(super) id: ElementId,
    pub(super) content: Div,
}

impl RenderOnce for CodeHorizontalScroll {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let handle = window
            .use_keyed_state(self.id.clone(), cx, |_, _| ScrollHandle::new())
            .read(cx)
            .clone();
        div()
            .relative()
            .flex_1()
            .min_w_0()
            .child(
                div()
                    .id(self.id)
                    .w_full()
                    .flex()
                    .overflow_x_scroll()
                    .restrict_scroll_to_axis()
                    .track_scroll(&handle)
                    .child(self.content.flex_shrink_0()),
            )
            .horizontal_scrollbar(&handle)
    }
}

/// Zero-interaction bounds recorder placed inside each top-level block row so
/// drag-and-drop knows the exact vertical span of every block (including tables,
/// images, code cards, and horizontal rules).
pub(super) struct BlockBoundsProbe {
    pub(super) index: usize,
    pub(super) block_index: usize,
    pub(super) outer_margin_y: f32,
    pub(super) layout: Rc<RefCell<ProseLayout>>,
}

impl Element for BlockBoundsProbe {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(("pm-top-probe", self.index).into())
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let style = Style {
            position: Position::Absolute,
            inset: Edges::all(px(0.).into()),
            ..Default::default()
        };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
        self.layout.borrow_mut().push_top_block(
            self.index,
            self.block_index,
            bounds,
            self.outer_margin_y,
        );
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
    }
}

/// Zero-paint overlay element that records a table's exact visual bounding box
/// during `prepaint` so clicks in the empty page margin beside a table never
/// falsely activate the table or its floating toolbar.
pub(in crate::desktop) struct TableBoundsHook {
    pub(in crate::desktop) table_pos: usize,
    pub(in crate::desktop) layout: Rc<RefCell<ProseLayout>>,
}

impl Element for TableBoundsHook {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let style = Style {
            position: Position::Absolute,
            inset: Edges::all(px(0.).into()),
            ..Default::default()
        };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
        self.layout
            .borrow_mut()
            .push_table_bounds(self.table_pos, bounds);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
    }
}

/// Zero-paint probe recording a single table row's visual bounding box for row drag reordering.
pub(in crate::desktop) struct TableRowBoundsProbe {
    pub(in crate::desktop) table_pos: usize,
    pub(in crate::desktop) row_idx: usize,
    pub(in crate::desktop) layout: Rc<RefCell<ProseLayout>>,
}

impl Element for TableRowBoundsProbe {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let style = Style {
            position: Position::Absolute,
            inset: Edges::all(px(0.).into()),
            ..Default::default()
        };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
        self.layout
            .borrow_mut()
            .push_table_row_bounds(self.table_pos, self.row_idx, bounds);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
    }
}

/// Zero-paint probe recording a table header column's visual bounding box for column drag reordering.
pub(super) struct TableColBoundsProbe {
    pub(super) table_pos: usize,
    pub(super) col_idx: usize,
    pub(super) layout: Rc<RefCell<ProseLayout>>,
}

impl Element for TableColBoundsProbe {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let style = Style {
            position: Position::Absolute,
            inset: Edges::all(px(0.).into()),
            ..Default::default()
        };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
        self.layout
            .borrow_mut()
            .push_table_col_bounds(self.table_pos, self.col_idx, bounds);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
    }
}

/// Transparent wrapper that clears `ProseLayout` before children prepaint and
/// hooks GPUI's native `ElementInputHandler` for IME & OS text services.
pub(super) struct ProseRootHook {
    pub(super) writer: Entity<Writer>,
    pub(super) layout: Rc<RefCell<ProseLayout>>,
}

impl Element for ProseRootHook {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some("prose-root-hook".into())
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = px(0.).into();
        style.size.height = px(0.).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut Window,
        cx: &mut App,
    ) {
        let writer = self.writer.read(cx);
        let prose_rev = writer.prose.revision();
        let scroll_y = f32::from(-writer.scroll.offset().y);
        let mut layout = self.layout.borrow_mut();
        layout.clear();
        layout.layout_prose_rev = prose_rev;
        layout.layout_scroll_y = scroll_y;
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let writer = self.writer.read(cx);
        if !writer.read_only {
            let focus = writer.focus_handle_clone();
            window.handle_input(
                &focus,
                ElementInputHandler::new(bounds, self.writer.clone()),
                cx,
            );
        }
    }
}

/// Transparent tail element appended at the end of `render_prose_canvas`.
/// Runs `prepaint` AFTER every `TextBlockElement` has recorded its bounds into
/// `ProseLayout`, so autoscroll / Typewriter centering and floating overlays
/// (Bubble Menu / Slash Menu) always see up-to-date coordinates.
pub(super) struct ProseTailHook {
    pub(super) writer: Entity<Writer>,
    pub(super) layout: Rc<RefCell<ProseLayout>>,
}

impl Element for ProseTailHook {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some("prose-tail-hook".into())
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = px(0.).into();
        style.size.height = px(0.).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let (layout_count, is_virtualized, last_virtual_scroll_y, layout_scroll_y) = {
            let layout = self.layout.borrow();
            (
                layout.blocks.len(),
                layout.is_virtualized(),
                layout.last_virtual_scroll_y,
                layout.layout_scroll_y,
            )
        };
        self.writer.update(cx, |writer, cx| {
            let need_overlay_refresh = writer.prose_overlay_dirty;
            writer.prose_overlay_dirty = false;
            let mut need_virtual_refresh = false;
            let mut scrolled_for_reveal = false;
            if writer.reveal {
                let head = writer.prose.selection().head();
                if let Some(caret) = self.layout.borrow().caret_bounds(head) {
                    writer.virtual_reveal_retried = false;
                    let viewport = writer.scroll.bounds();
                    let current_offset = writer.scroll.offset();
                    let max_y = f32::from(writer.scroll.max_offset().y).abs();
                    let caret_content_y =
                        f32::from(caret.top() - viewport.top() - current_offset.y);
                    let view_h = f32::from(viewport.size.height);
                    if writer.jump_to_top {
                        let target_y = (caret_content_y - 36.0).clamp(0.0, max_y);
                        writer.start_smooth_scroll(target_y, cx);
                    } else if writer.typewriter {
                        let target_y = (caret_content_y - view_h * 0.42).clamp(0.0, max_y);
                        writer.start_smooth_scroll(target_y, cx);
                    } else if view_h > 40.0 {
                        let (margin_top, margin_bottom) =
                            crate::desktop::writer::reveal_scroll_margins(view_h);
                        let cur_scroll = f32::from(-current_offset.y).max(0.0);
                        let caret_h = f32::from(caret.size.height);
                        let mut next_scroll = None;
                        if caret_content_y < cur_scroll + margin_top {
                            next_scroll = Some((caret_content_y - margin_top).clamp(0.0, max_y));
                        } else if caret_content_y + caret_h > cur_scroll + view_h - margin_bottom {
                            next_scroll = Some(
                                (caret_content_y + caret_h - view_h + margin_bottom)
                                    .clamp(0.0, max_y),
                            );
                        }
                        if let Some(target_y) = next_scroll {
                            writer.scroll.set_offset(point(px(0.), px(-target_y)));
                            if (target_y - cur_scroll).abs() >= 0.5 {
                                scrolled_for_reveal = true;
                            }
                            if is_virtualized && (target_y - cur_scroll).abs() >= 1.0 {
                                need_virtual_refresh = true;
                            }
                        }
                    }
                    writer.jump_to_top = false;
                    writer.reveal = false;
                } else if is_virtualized
                    && !writer.virtual_reveal_retried
                    && writer
                        .prose
                        .selection()
                        .as_custom::<crate::rich_editor::tables::CellSelection>()
                        .is_none()
                {
                    // Caret block fell outside this frame's virtualized slice (e.g. after a large
                    // multi-block paste or height-estimate shift): jump to its estimated offset
                    // and retry reveal once on the next frame so it renders immediately.
                    let active_top = writer.prose.active_top_block_index();
                    if let Some(est_y) = self.layout.borrow().estimated_y_for_block(active_top) {
                        let view_h = f32::from(writer.scroll.bounds().size.height).max(400.0);
                        let target_y = (est_y - view_h * 0.35).max(0.0);
                        writer.scroll.set_offset(point(px(0.), px(-target_y)));
                        scrolled_for_reveal = true;
                    }
                    writer.virtual_reveal_retried = true;
                    need_virtual_refresh = true;
                } else {
                    writer.virtual_reveal_retried = false;
                    writer.jump_to_top = false;
                    writer.reveal = false;
                }
            }
            // Clamp scroll offset after collapsing trailing sections or deleting tail content
            // so the viewport never stays stranded in blank space past the new max scroll.
            let max_y = f32::from(writer.scroll.max_offset().y).abs();
            let cur_scroll_now = f32::from(-writer.scroll.offset().y).max(0.0);
            if cur_scroll_now > max_y + 1.0 {
                writer.scroll.set_offset(point(px(0.), px(-max_y)));
                scrolled_for_reveal = true;
                if is_virtualized {
                    need_virtual_refresh = true;
                }
            }
            if is_virtualized {
                let cur_scroll = f32::from(-writer.scroll.offset().y).max(0.0);
                if (cur_scroll - last_virtual_scroll_y).abs() >= 120.0
                    && writer
                        .last_virtual_notify_y
                        .is_none_or(|prev| (prev - cur_scroll).abs() >= 2.0)
                {
                    writer.last_virtual_notify_y = Some(cur_scroll);
                    need_virtual_refresh = true;
                } else if (cur_scroll - last_virtual_scroll_y).abs() < 2.0 {
                    writer.last_virtual_notify_y = None;
                }
            } else {
                writer.last_virtual_notify_y = None;
            }
            // Push fresh post-layout IME cursor coordinates to Wayland/X11/OS text services
            // once every TextBlockElement has recorded this frame's exact screen bounds.
            let mut need_post_scroll_ime_frame = false;
            if !writer.read_only
                && writer.caret_placed
                && writer.is_prose_mode()
                && writer.focus_handle_clone().is_focused(window)
            {
                let cur_scroll_y = f32::from(-writer.scroll.offset().y);
                let scroll_changed =
                    scrolled_for_reveal || (cur_scroll_y - layout_scroll_y).abs() >= 0.5;
                let layout = self.layout.borrow();
                let fresh_ime = if let Some(pre) = writer.prose.preedit() {
                    let b = layout
                        .exact_preedit_line_anchor(
                            pre.from,
                            pre.to,
                            writer.caret_downstream,
                            cur_scroll_y,
                        )
                        .or_else(|| {
                            layout.exact_ime_line_bounds_at_scroll(
                                pre.from,
                                writer.caret_downstream,
                                cur_scroll_y,
                            )
                        });
                    if let Some(bounds) = b {
                        writer.preedit_anchor_bounds = Some((pre.from, cur_scroll_y, bounds));
                    }
                    b
                } else {
                    writer.preedit_anchor_bounds = None;
                    layout.exact_ime_line_bounds_at_scroll(
                        writer.prose.selection().head(),
                        writer.caret_downstream,
                        cur_scroll_y,
                    )
                };
                if let Some(bounds) = fresh_ime {
                    need_post_scroll_ime_frame = writer.sync_ime_after_prepaint(
                        bounds,
                        cur_scroll_y,
                        scroll_changed,
                        window,
                    );
                }
            }
            if (need_overlay_refresh && layout_count > 0)
                || need_virtual_refresh
                || need_post_scroll_ime_frame
            {
                cx.notify();
            }
        });
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
    }
}
