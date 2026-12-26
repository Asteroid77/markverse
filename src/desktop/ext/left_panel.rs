//! Left-rail split view: "正文区" (document outline) + "抽屉区" (sidecar drawers + glossary button).
//!
//! Works uniformly inside both MarkVerse's inline TOC rail (`toc-inline`) and merged
//! sidebar outline tab (`toc_in_sidebar`).

use crate::desktop::assets::icon;
use crate::desktop::theme::Palette;
use crate::desktop::workbench::Workbench;
use gpui_kit::{
    component::{
        Sizable,
        button::{Button, ButtonVariants},
    },
    prelude::*,
    *,
};

/// Render the unified "正文区 + 抽屉区" split column.
/// `body_outline` is MarkVerse's existing `toc_tree_list` (or `None` when the document has no headings).
pub(in crate::desktop) fn render_left_body_and_drawer_sections(
    wb: &Workbench,
    body_outline: Option<AnyElement>,
    p: Palette,
    cx: &mut Context<Workbench>,
) -> AnyElement {
    let ui = f32::from(wb.prefs.ui_scale);
    let drawers = &wb.ext_host.drawers;
    let open_id = wb.ext_host.open_drawer_id.as_deref();
    let term_count = wb.ext_host.glossary.len();

    let mut drawer_rows = div()
        .id("ext-drawer-list")
        .w_full()
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .track_scroll(&wb.ext_host.drawer_list_scroll)
        .px(px(6.))
        .pb(px(8.))
        .flex()
        .flex_col()
        .gap(px(2.));

    if drawers.is_empty() {
        drawer_rows = drawer_rows.child(
            div()
                .w_full()
                .px(px(8.))
                .py(px(10.))
                .rounded(px(8.))
                .bg(Hsla {
                    a: if p.dark { 0.35 } else { 0.55 },
                    ..rgb(p.rail).into()
                })
                .border_1()
                .border_color(Hsla {
                    a: 0.45,
                    ..rgb(p.edge).into()
                })
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    div()
                        .text_size(px((ui - 1.5).max(11.)))
                        .text_color(rgb(p.muted))
                        .line_height(relative(1.45))
                        .child("暂无抽屉说明。抽屉独立存储，不会污染正文 Markdown。"),
                )
                .child(
                    Button::new("ext-drawer-empty-create")
                        .ghost()
                        .cursor_pointer()
                        .h(px(26.))
                        .px(px(8.))
                        .rounded(px(6.))
                        .text_color(rgb(p.accent))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(5.))
                                .text_size(px((ui - 1.).max(11.5)))
                                .font_weight(FontWeight::MEDIUM)
                                .child(icon("plus").with_size(px(12.5)))
                                .child("新建抽屉"),
                        )
                        .on_click(cx.listener(|s, _, w, c| {
                            s.ext_create_and_open_drawer(w, c);
                        })),
                ),
        );
    } else {
        for (idx, meta) in drawers.iter().enumerate() {
            let is_active = open_id == Some(meta.id.as_str());
            let open_target = meta.id.clone();
            let del_id = meta.id.clone();
            let del_title = meta.title.clone();
            let row_bg: Hsla = if is_active {
                p.accent_soft(if p.dark { 0.18 } else { 0.10 })
            } else {
                Hsla::transparent_black()
            };
            let title_fg = if is_active { p.accent } else { p.ink };

            drawer_rows = drawer_rows.child(
                div()
                    .id(("ext-drawer-row", idx))
                    .w_full()
                    .min_w_0()
                    .h(px(30.))
                    .px(px(7.))
                    .rounded(px(6.))
                    .bg(row_bg)
                    .hover(move |s| if is_active { s } else { s.bg(rgb(p.hover)) })
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |s, _, w, c| {
                            c.stop_propagation();
                            s.ext_toggle_or_open_drawer_from_list(&open_target, w, c);
                        }),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_color(rgb(if is_active { p.accent } else { p.muted }))
                            .child(icon("file").with_size(px(13.))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px((ui - 0.5).max(11.5)))
                            .font_weight(if is_active {
                                FontWeight::MEDIUM
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(rgb(title_fg))
                            .child(meta.title.clone()),
                    )
                    .child(
                        Button::new(("ext-drawer-del", idx))
                            .ghost()
                            .cursor_pointer()
                            .w(px(22.))
                            .h(px(22.))
                            .p_0()
                            .rounded(px(5.))
                            .text_color(rgb(p.muted))
                            .accessibility_label(format!("删除抽屉 - {}", meta.title))
                            .tooltip("删除抽屉")
                            .child(icon("trash").with_size(px(11.5)))
                            .on_mouse_down(MouseButton::Left, |_, _, c| c.stop_propagation())
                            .on_click(cx.listener(move |s, _, _, c| {
                                s.ext_request_delete_drawer(del_id.clone(), del_title.clone(), c);
                            })),
                    ),
            );
        }
    }

    div()
        .flex_1()
        .min_h_0()
        .w_full()
        .flex()
        .flex_col()
        // ── 上半区：正文区 ──
        .child(
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .flex()
                .flex_col()
                .child(
                    div()
                        .h(px(24.))
                        .px(px(10.))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(5.))
                                .text_size(px((ui - 2.0).max(10.5)))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(p.muted))
                                .child(icon("outline").with_size(px(11.5)))
                                .child("正文区"),
                        ),
                )
                .child(match body_outline {
                    Some(tree) => div()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .flex()
                        .flex_col()
                        .child(tree)
                        .into_any_element(),
                    None => div()
                        .px(px(12.))
                        .py(px(8.))
                        .text_size(px((ui - 1.5).max(11.)))
                        .text_color(rgb(p.muted))
                        .child("正文暂无标题大纲")
                        .into_any_element(),
                }),
        )
        // ── 分隔线 ──
        .child(
            div()
                .h(px(1.))
                .flex_shrink_0()
                .mx(px(10.))
                .my(px(4.))
                .bg(Hsla {
                    a: 0.55,
                    ..rgb(p.edge).into()
                }),
        )
        // ── 下半区：抽屉区 + 术语库入口 ──
        .child(
            div()
                .flex_1()
                .min_h(px(140.))
                .w_full()
                .flex()
                .flex_col()
                .child(
                    div()
                        .h(px(28.))
                        .px(px(10.))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(5.))
                                .text_size(px((ui - 2.0).max(10.5)))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(p.muted))
                                .child(icon("sidebar").with_size(px(11.5)))
                                .child(format!("抽屉区 ({})", drawers.len())),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(2.))
                                .child(
                                    Button::new("ext-open-glossary-mgr")
                                        .ghost()
                                        .cursor_pointer()
                                        .h(px(22.))
                                        .px(px(6.))
                                        .rounded(px(5.))
                                        .text_color(rgb(p.muted))
                                        .tooltip("自定义术语库")
                                        .accessibility_label("打开自定义术语库")
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap(px(3.))
                                                .text_size(px((ui - 2.0).max(10.5)))
                                                .child(icon("sparkles").with_size(px(11.5)))
                                                .child(if term_count > 0 {
                                                    format!("术语 {term_count}")
                                                } else {
                                                    "术语".to_owned()
                                                }),
                                        )
                                        .on_click(cx.listener(|s, _, w, c| {
                                            s.ext_open_glossary_modal(None, None, w, c);
                                        })),
                                )
                                .child(
                                    Button::new("ext-drawer-add-btn")
                                        .ghost()
                                        .cursor_pointer()
                                        .w(px(22.))
                                        .h(px(22.))
                                        .p_0()
                                        .rounded(px(5.))
                                        .text_color(rgb(p.ink))
                                        .tooltip("新建抽屉")
                                        .accessibility_label("新建抽屉")
                                        .child(icon("plus").with_size(px(12.5)))
                                        .on_click(cx.listener(|s, _, w, c| {
                                            s.ext_create_and_open_drawer(w, c);
                                        })),
                                ),
                        ),
                )
                .child(drawer_rows),
        )
        .into_any_element()
}
