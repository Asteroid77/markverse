//! Floating right-side overlay drawer (`drawer_overlay.rs`).
//!
//! Never pushes or resizes the main editor canvas. Supports:
//! - Dragging the left edge to resize freely (persisted to `ext-knowledge.json`)
//! - Double-clicking the resize handle to reset width
//! - One-click toggle to 90% immersive width (with centered reading column + full-width toggle)
//! - Direct full WYSIWYG / Source Markdown editing via an embedded native `Writer`
//! - Controlled confirmation dialog before deleting a drawer

use crate::desktop::controls::IconButton;
use crate::desktop::theme::Palette;
use crate::desktop::ui::{ButtonScale, ButtonTone, DialogTone, UiButton, UiDialog, UiTextField};
use crate::desktop::workbench::Workbench;
use gpui_kit::{prelude::*, *};

pub(in crate::desktop) fn render_drawer_overlay(
    wb: &Workbench,
    viewport: Size<Pixels>,
    left_rail_safe_x: f32,
    p: Palette,
    cx: &mut Context<Workbench>,
) -> Option<AnyElement> {
    let drawer_id = wb.ext_host.open_drawer_id.clone()?;
    let writer = wb.ext_host.drawer_writer.clone()?;
    let vw = f32::from(viewport.width).max(280.0);
    let vh = f32::from(viewport.height).max(240.0);
    let ui = f32::from(wb.prefs.ui_scale);
    let drawer_w = wb.ext_host.effective_drawer_width(vw);
    let expanded_90 = wb.ext_host.drawer_expanded_90;
    let full_col = wb.ext_host.config.drawer_expanded_full_width;
    let is_source = !writer.read(cx).is_prose_mode();
    let word_count = wb.ext_host.cached_drawer_word_count(&writer, cx);
    let status = wb
        .ext_host
        .drawer_status_text
        .clone()
        .unwrap_or_else(|| "已同步".into());
    let cur_title = wb
        .ext_host
        .drawers
        .iter()
        .find(|d| d.id == drawer_id)
        .map(|d| d.title.clone())
        .unwrap_or_else(|| "未命名抽屉".to_owned());

    let top_y = if wb.focus_mode { 0.0_f32 } else { 38.0_f32 };
    let bottom_y = if wb.focus_mode { 0.0_f32 } else { 26.0_f32 };
    let top_inset = px(top_y);
    let bottom_inset = px(bottom_y);
    let sheet_left_x = vw - drawer_w;
    let sheet_bottom_y = (vh - bottom_y).max(top_y);
    let header_bg = p.rail;

    let mut layer = div()
        .id("ext-drawer-overlay-layer")
        .absolute()
        .top(top_inset)
        .bottom(bottom_inset)
        .left_0()
        .right_0();

    // Soft backdrop scrim only in 90% immersive mode; in normal width leave the main
    // document unobstructed so the user can scroll & reference it side-by-side.
    // Clicking the scrim closes the drawer cleanly without clicking through to the editor.
    if expanded_90 {
        layer = layer.child(
            div()
                .id("ext-drawer-scrim")
                .absolute()
                .inset_0()
                .bg(Hsla {
                    a: if p.dark { 0.48 } else { 0.18 },
                    ..black()
                })
                .on_mouse_down(MouseButton::Left, |_, _, c| c.stop_propagation()),
        );
    }

    let del_id = drawer_id.clone();
    let del_title = cur_title.clone();

    let sheet = div()
        .id("ext-drawer-sheet")
        .occlude()
        .absolute()
        .top_0()
        .bottom_0()
        .right_0()
        .w(px(drawer_w))
        .bg(rgb(p.paper))
        .border_l_1()
        .border_color(if wb.ext_host.drawer_resizing {
            rgb(p.accent).into()
        } else if wb.ext_host.drawer_resize_hover {
            Hsla {
                a: 0.72,
                ..rgb(p.accent).into()
            }
        } else {
            rgb(p.edge).into()
        })
        .shadow_lg()
        .flex()
        .flex_col()
        .on_mouse_down(MouseButton::Left, |_, _, c| c.stop_propagation())
        // Zero-overhead outside-click dismissal: GPUI invokes this capture-phase listener
        // strictly on MouseDown (never on mouse move / scroll / idle) and only while the
        // drawer element is mounted.
        .on_mouse_down_out(cx.listener(move |s, ev: &MouseDownEvent, w, c| {
            if ev.button != MouseButton::Left {
                return;
            }
            if s.ext_host.drawer_resizing
                || s.ext_host.drawer_delete_confirm.is_some()
                || s.ext_host.glossary_modal_open
                || s.ext_host.chart_modal_open
                || s.panel.is_some()
                || s.ext_host.drawer_search.pointer_in_search_bar
                || s.ext_host
                    .term_popover
                    .as_ref()
                    .is_some_and(|pop| pop.visible && pop.pointer_inside_popover)
            {
                return;
            }
            // Protect the 3px protruding left edge of `#ext-drawer-resize-handle`, the
            // floating search bar rendered above the drawer, and (in non-90% width) the
            // left sidebar / TOC / drawer rail.
            let mx = f32::from(ev.position.x);
            let my = f32::from(ev.position.y);
            if mx >= sheet_left_x - 6.0 && my >= top_y && my <= sheet_bottom_y {
                return;
            }
            if s.search_open && mx >= vw - 424.0 && my >= top_y && my <= top_y + 260.0 {
                return;
            }
            let was_expanded = s.ext_host.drawer_expanded_90;
            if !was_expanded && left_rail_safe_x > 1.0 && mx <= left_rail_safe_x {
                return;
            }
            if was_expanded {
                c.stop_propagation();
            }
            s.ext_close_drawer_on_outside_click(was_expanded, w, c);
        }))
        // ── Left-edge resize handle (6px hit zone, double-click resets width) ──
        .child(
            div()
                .id("ext-drawer-resize-handle")
                .absolute()
                .top_0()
                .bottom_0()
                .left(px(-3.))
                .w(px(8.))
                .cursor_col_resize()
                .on_hover(cx.listener(|s, hovered: &bool, _, c| {
                    if s.ext_host.drawer_resize_hover != *hovered {
                        s.ext_host.drawer_resize_hover = *hovered;
                        c.notify();
                    }
                }))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |s, ev: &MouseDownEvent, _, c| {
                        c.stop_propagation();
                        if ev.click_count >= 2 {
                            s.ext_reset_drawer_width(c);
                        } else {
                            let cur_w = s.ext_host.effective_drawer_width(vw);
                            s.ext_host.drawer_resizing = true;
                            s.ext_host.drawer_resize_anchor =
                                Some((f32::from(ev.position.x), cur_w));
                            c.notify();
                        }
                    }),
                ),
        )
        // ── Header Bar ──
        .child(
            div()
                .h(px(46.))
                .flex_shrink_0()
                .px(px(14.))
                .bg(rgb(header_bg))
                .border_b_1()
                .border_color(rgb(p.edge))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(10.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .flex_shrink_0()
                                .px(px(6.))
                                .py(px(2.))
                                .rounded(px(4.))
                                .bg(p.accent_soft(if p.dark { 0.2 } else { 0.11 }))
                                .text_size(px((ui - 2.0).max(10.5)))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(p.accent))
                                .child("抽屉"),
                        )
                        .child(
                            div().flex_1().min_w_0().child(
                                UiTextField::new(
                                    "ext-drawer-title-input",
                                    &wb.ext_host.drawer_title_input,
                                    p,
                                )
                                .height(28.)
                                .aria_label("抽屉标题"),
                            ),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .when(drawer_w >= 440.0 || wb.ext_host.drawer_dirty, |d| {
                            d.child(
                                div()
                                    .mr(px(4.))
                                    .text_size(px((ui - 2.0).max(10.5)))
                                    .text_color(rgb(p.muted))
                                    .child(if drawer_w >= 440.0 {
                                        format!("{word_count} 字 · {status}")
                                    } else {
                                        status.to_string()
                                    }),
                            )
                        })
                        .when(expanded_90, |d| {
                            d.child(
                                UiButton::new(
                                    "ext-drawer-col-mode",
                                    if full_col { "通栏" } else { "居中" },
                                    p,
                                )
                                .tone(ButtonTone::Ghost)
                                .scale(ButtonScale::Sm)
                                .active(full_col)
                                .tooltip(if full_col {
                                    "切换为居中舒适阅读宽"
                                } else {
                                    "切换为通栏宽画布"
                                })
                                .on_click(cx.listener(
                                    |s, _, _, c| {
                                        s.ext_toggle_drawer_90_full_width(c);
                                    },
                                )),
                            )
                        })
                        .child(
                            IconButton::new(
                                "ext-drawer-source-toggle",
                                "code",
                                if is_source {
                                    "切换可视化编辑"
                                } else {
                                    "切换 Markdown 源码"
                                },
                                p,
                            )
                            .compact()
                            .quiet()
                            .active(is_source)
                            .on_click(cx.listener(|s, _, w, c| {
                                s.ext_toggle_drawer_source_mode(w, c);
                            })),
                        )
                        .child(
                            UiButton::new(
                                "ext-drawer-expand-90",
                                if expanded_90 { "还原" } else { "90%" },
                                p,
                            )
                            .tone(ButtonTone::Ghost)
                            .scale(ButtonScale::Sm)
                            .icon(if expanded_90 { "exit-focus" } else { "focus" })
                            .active(expanded_90)
                            .tooltip(if expanded_90 {
                                "还原为记忆宽度 (Esc)"
                            } else {
                                "展开至 90% 沉浸式编辑"
                            })
                            .on_click(cx.listener(|s, _, w, c| {
                                s.ext_toggle_drawer_90(w, c);
                            })),
                        )
                        .child(
                            IconButton::new("ext-drawer-header-delete", "trash", "删除此抽屉", p)
                                .compact()
                                .quiet()
                                .on_click(cx.listener(move |s, _, w, c| {
                                    s.ext_request_delete_drawer(
                                        del_id.clone(),
                                        del_title.clone(),
                                        true,
                                        w,
                                        c,
                                    );
                                })),
                        )
                        .child(
                            IconButton::new("ext-drawer-close", "close", "关闭抽屉 (Esc)", p)
                                .compact()
                                .on_click(cx.listener(|s, _, w, c| {
                                    s.ext_close_drawer(w, c);
                                })),
                        ),
                ),
        )
        // ── Embedded Native MarkVerse Writer ──
        .child(
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .bg(rgb(p.paper))
                .child(writer),
        );

    layer = layer.child(sheet);
    Some(layer.into_any_element())
}

/// Ephemeral full-window pointer capture shield mounted ONLY while actively dragging
/// the floating drawer width handle or the left-rail vertical split divider.
/// Prevents `#ext-drawer-sheet`'s `.occlude()` from swallowing `MouseMove` events
/// when dragging back rightward over the drawer canvas, with zero idle overhead.
pub(in crate::desktop) fn render_ext_resize_capture_overlay(
    wb: &Workbench,
    cx: &mut Context<Workbench>,
) -> Option<AnyElement> {
    let col_resize = wb.ext_host.is_resizing();
    let row_resize = wb.ext_host.is_split_resizing();
    if !col_resize && !row_resize {
        return None;
    }
    Some(
        div()
            .id("ext-resize-capture-shield")
            .occlude()
            .absolute()
            .inset_0()
            .when(col_resize, |d| d.cursor_col_resize())
            .when(!col_resize && row_resize, |d| d.cursor_row_resize())
            .on_mouse_move(cx.listener(|s, ev: &MouseMoveEvent, w, c| {
                c.stop_propagation();
                s.ext_handle_mouse_move(ev, w.viewport_size(), c);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|s, _, _, c| {
                    c.stop_propagation();
                    s.ext_finish_drawer_resize(c);
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|s, _, _, c| {
                    s.ext_finish_drawer_resize(c);
                }),
            )
            .into_any_element(),
    )
}

/// Secondary confirmation modal for deleting a drawer (high-risk destructive action).
pub(in crate::desktop) fn render_drawer_delete_dialog(
    wb: &Workbench,
    p: Palette,
    cx: &mut Context<Workbench>,
) -> Option<AnyElement> {
    let (_, title, _) = wb.ext_host.drawer_delete_confirm.clone()?;
    let weak = cx.weak_entity();
    let dialog = UiDialog::new(
        "删除抽屉",
        p,
        wb.ext_host.drawer_focus.clone(),
        1.0,
        true,
        move |w, c| {
            let _ = weak.update(c, |s, c| {
                s.ext_cancel_delete_drawer(w, c);
            });
        },
    )
    .tone(DialogTone::Danger)
    .width(400.)
    .dismiss_on_backdrop(true)
    .body_child(
        div()
            .text_size(px(13.))
            .line_height(relative(1.55))
            .text_color(rgb(p.ink))
            .child(format!(
                "确定永久删除抽屉「{title}」及其伴生 Markdown 文件吗？此操作无法撤销。"
            )),
    )
    .footer_right(
        UiButton::new("ext-del-drawer-cancel", "取消", p)
            .tone(ButtonTone::Secondary)
            .scale(ButtonScale::Sm)
            .on_click(cx.listener(|s, _, w, c| {
                s.ext_cancel_delete_drawer(w, c);
            })),
    )
    .footer_right(
        UiButton::new("ext-del-drawer-confirm", "确认删除", p)
            .tone(ButtonTone::Danger)
            .scale(ButtonScale::Sm)
            .icon("trash")
            .on_click(cx.listener(|s, _, w, c| {
                s.ext_confirm_delete_drawer(w, c);
            })),
    );
    Some(dialog.into_any_element())
}
