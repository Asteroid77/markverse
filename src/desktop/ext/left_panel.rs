//! Left-rail split view: "正文区" (document outline) + "抽屉区" (sidecar drawers + glossary button).
//!
//! Works uniformly inside both MarkVerse's inline TOC rail (`toc-inline`) and merged
//! sidebar outline tab (`toc_in_sidebar`).

use crate::desktop::assets::icon;
use crate::desktop::controls::IconButton;
use crate::desktop::theme::Palette;
use crate::desktop::ui::{ButtonScale, ButtonTone, UiButton};
use crate::desktop::workbench::Workbench;
use gpui_kit::{component::Sizable, prelude::*, *};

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
    let collapsed = wb.ext_host.config.left_drawer_section_collapsed;
    let is_empty = drawers.is_empty();
    let drawer_section_h = wb.ext_host.effective_left_drawer_height(is_empty);
    let split_active = wb.ext_host.left_split_resizing || wb.ext_host.left_split_hover;

    let drawer_rows = if collapsed {
        None
    } else {
        let mut rows = div()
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

        if is_empty {
            rows = rows.child(
                div()
                    .w_full()
                    .px(px(8.))
                    .py(px(8.))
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
                    .gap(px(5.))
                    .child(
                        div()
                            .text_size(px((ui - 1.5).max(11.)))
                            .text_color(rgb(p.muted))
                            .line_height(relative(1.42))
                            .child("暂无抽屉说明。抽屉独立存储，不污染正文。"),
                    )
                    .child(
                        UiButton::new("ext-drawer-empty-create", "新建抽屉", p)
                            .tone(ButtonTone::Ghost)
                            .scale(ButtonScale::Sm)
                            .icon("plus")
                            .accent(true)
                            .on_click(cx.listener(|s, _, w, c| {
                                s.ext_create_and_open_drawer(w, c);
                            })),
                    ),
            );
        } else {
            for (idx, meta) in drawers.iter().enumerate() {
                let is_active = open_id == Some(meta.id.as_str());
                let search_hits = if wb.search_open {
                    wb.ext_host.drawer_search.drawer_hit_count(&meta.id)
                } else {
                    0
                };
                let open_target = meta.id.clone();
                let del_id = meta.id.clone();
                let del_title = meta.title.clone();
                let row_bg: Hsla = if is_active {
                    rgb(p.nav_selected_bg(true)).into()
                } else {
                    Hsla::transparent_black()
                };
                let row_hover_bg = if is_active {
                    p.nav_selected_hover_bg(true)
                } else {
                    p.hover
                };
                let title_fg = if is_active { p.accent } else { p.ink };

                rows = rows.child(
                    div()
                        .id(("ext-drawer-row", idx))
                        .w_full()
                        .min_w_0()
                        .h(px(30.))
                        .px(px(7.))
                        .rounded(px(6.))
                        .bg(row_bg)
                        .hover(move |s| s.bg(rgb(row_hover_bg)))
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
                        .when(search_hits > 0, |d| {
                            d.child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(5.))
                                    .py(px(1.))
                                    .rounded(px(999.))
                                    .bg(p.accent_soft(if p.dark { 0.24 } else { 0.14 }))
                                    .text_size(px((ui - 2.5).max(10.)))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(p.accent))
                                    .child(search_hits.to_string()),
                            )
                        })
                        .child(
                            div()
                                .on_mouse_down(MouseButton::Left, |_, _, c| c.stop_propagation())
                                .child(
                                    IconButton::new(
                                        ("ext-drawer-del", idx),
                                        "trash",
                                        format!("删除抽屉 - {}", meta.title),
                                        p,
                                    )
                                    .compact()
                                    .quiet()
                                    .on_click(cx.listener(
                                        move |s, _, w, c| {
                                            s.ext_request_delete_drawer(
                                                del_id.clone(),
                                                del_title.clone(),
                                                false,
                                                w,
                                                c,
                                            );
                                        },
                                    )),
                                ),
                        ),
                );
            }
        }
        Some(rows)
    };

    div()
        .flex_1()
        .min_h_0()
        .w_full()
        .flex()
        .flex_col()
        // ── 上半区：正文区（始终占满主要剩余高度） ──
        .child(
            div()
                .flex_1()
                .min_h(px(96.))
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
        // ── 中间分隔线（展开态可上下拖拽调整高度，双击恢复默认；折叠态静默退化为细分割线） ──
        .child(if !collapsed && !is_empty {
            div()
                .id("ext-left-split-handle")
                .h(px(9.))
                .flex_shrink_0()
                .w_full()
                .px(px(8.))
                .cursor_row_resize()
                .flex()
                .items_center()
                .justify_center()
                .tooltip(move |w, c| {
                    gpui_kit::component::tooltip::Tooltip::new("拖动调整抽屉区高度，双击恢复默认")
                        .build(w, c)
                })
                .on_hover(cx.listener(|s, hovered: &bool, _, c| {
                    if s.ext_host.left_split_hover != *hovered {
                        s.ext_host.left_split_hover = *hovered;
                        c.notify();
                    }
                }))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |s, ev: &MouseDownEvent, _, c| {
                        c.stop_propagation();
                        if ev.click_count >= 2 {
                            s.ext_reset_left_drawer_section_height(c);
                        } else {
                            let cur_h = s.ext_host.effective_left_drawer_height(false);
                            s.ext_host.left_split_resizing = true;
                            s.ext_host.left_split_anchor = Some((f32::from(ev.position.y), cur_h));
                            c.notify();
                        }
                    }),
                )
                .child(
                    div()
                        .w_full()
                        .h(px(if split_active { 2.0 } else { 1.0 }))
                        .rounded(px(1.))
                        .bg(if wb.ext_host.left_split_resizing {
                            rgb(p.accent).into()
                        } else if wb.ext_host.left_split_hover {
                            Hsla {
                                a: 0.72,
                                ..rgb(p.accent).into()
                            }
                        } else {
                            Hsla {
                                a: 0.55,
                                ..rgb(p.edge).into()
                            }
                        }),
                )
                .into_any_element()
        } else {
            div()
                .h(px(1.))
                .flex_shrink_0()
                .mx(px(10.))
                .my(px(3.))
                .bg(Hsla {
                    a: 0.55,
                    ..rgb(p.edge).into()
                })
                .into_any_element()
        })
        // ── 下半区：抽屉区 + 术语库入口（贴底紧凑高度，可一键折叠成 28px 标题栏） ──
        .child(
            div()
                .flex_shrink_0()
                .w_full()
                .when(!collapsed, |d| d.h(px(drawer_section_h)))
                .flex()
                .flex_col()
                .child(
                    div()
                        .h(px(28.))
                        .px(px(8.))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(4.))
                        .child(
                            div()
                                .id("ext-drawer-section-toggle")
                                .flex_1()
                                .min_w_0()
                                .h(px(22.))
                                .px(px(4.))
                                .rounded(px(5.))
                                .cursor_pointer()
                                .hover(move |s| s.bg(rgb(p.hover)).text_color(rgb(p.ink)))
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .text_size(px((ui - 2.0).max(10.5)))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(p.muted))
                                .tooltip(move |w, c| {
                                    gpui_kit::component::tooltip::Tooltip::new(if collapsed {
                                        "展开抽屉区"
                                    } else {
                                        "折叠抽屉区"
                                    })
                                    .build(w, c)
                                })
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|s, _, _, c| {
                                        c.stop_propagation();
                                        s.ext_toggle_left_drawer_section_collapsed(c);
                                    }),
                                )
                                .child(
                                    icon(if collapsed {
                                        "chevron-right"
                                    } else {
                                        "chevron"
                                    })
                                    .with_size(px(11.)),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .child(format!("抽屉区 ({})", drawers.len())),
                                ),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .on_mouse_down(MouseButton::Left, |_, _, c| {
                                            c.stop_propagation()
                                        })
                                        .child(
                                            UiButton::new(
                                                "ext-open-glossary-mgr",
                                                if term_count > 0 {
                                                    format!("术语 {term_count}")
                                                } else {
                                                    "术语".to_owned()
                                                },
                                                p,
                                            )
                                            .tone(ButtonTone::Ghost)
                                            .scale(ButtonScale::Sm)
                                            .icon("sparkles")
                                            .tooltip("自定义术语库")
                                            .on_click(
                                                cx.listener(|s, _, w, c| {
                                                    s.ext_open_glossary_modal(None, None, w, c);
                                                }),
                                            ),
                                        ),
                                )
                                .child(
                                    div()
                                        .on_mouse_down(MouseButton::Left, |_, _, c| {
                                            c.stop_propagation()
                                        })
                                        .child(
                                            IconButton::new(
                                                "ext-drawer-add-btn",
                                                "plus",
                                                "新建抽屉",
                                                p,
                                            )
                                            .compact()
                                            .on_click(
                                                cx.listener(|s, _, w, c| {
                                                    s.ext_create_and_open_drawer(w, c);
                                                }),
                                            ),
                                        ),
                                ),
                        ),
                )
                .children(drawer_rows),
        )
        .into_any_element()
}
