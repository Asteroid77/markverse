//! Native GPUI compact interactive-chart card renderer for `![title](chart:<id>)`.
//!
//! 100% aligned with host `Palette`, `assets::icon`, `IconButton`, `UiButton`, and `prose_size`.
//! Resolves chart metadata in O(1) from `writer.ext_charts` (zero disk I/O and zero background
//! browser processes per frame). Clicking the card or "打开交互图 ↗" immediately opens the
//! interactive HTML chart in a borderless Chromium `--app` window.

use super::chart_preview::open_chart_interactive;
use crate::desktop::assets::icon;
use crate::desktop::controls::IconButton;
use crate::desktop::theme::Palette;
use crate::desktop::ui::{ButtonScale, ButtonTone, UiButton};
use crate::desktop::writer::{Changed, Writer};
use gpui_kit::{component::Sizable, prelude::*, *};

/// Render a `![title](chart:<id>)` node as a compact, restrained interactive-chart card.
#[allow(clippy::too_many_arguments)]
pub(in crate::desktop) fn render_chart_card(
    writer: &Writer,
    chart_id: &str,
    alt_title: &str,
    node_pos: usize,
    delete_pos: Option<usize>,
    p: Palette,
    cx: &mut Context<Writer>,
) -> AnyElement {
    let resolved = writer.ext_charts.get(chart_id);

    let is_selected =
        !writer.read_only && delete_pos.is_some() && writer.selected_image == delete_pos;
    let sel = writer.prose.selection();
    let in_range_selection = writer
        .prose
        .is_block_selected(delete_pos.unwrap_or(node_pos))
        || (!sel.empty() && sel.from() <= node_pos && node_pos < sel.to());
    let highlighted = is_selected || in_range_selection;

    let prose = writer.prose_size;
    let title_fs = (prose - 1.5).clamp(12.5, 15.5);
    let meta_fs = (prose - 3.0).clamp(11.0, 13.5);
    let raw_avail = {
        let sb_w = f32::from(writer.scroll.bounds().size.width);
        if sb_w > 1.0 {
            sb_w
        } else {
            writer.ext_container_width_hint.unwrap_or(720.0)
        }
    };
    let avail_w = crate::desktop::writer::effective_prose_column(writer.column, raw_avail)
        .clamp(220.0, 960.0);
    let stack_actions = avail_w < 430.0;
    let dark = p.dark;

    // Case 1: Chart entry or HTML file missing -> restrained warning card with direct fix action.
    let Some(chart) = resolved else {
        let missing_id = chart_id.to_owned();
        let display_title = if alt_title.trim().is_empty() {
            chart_id.to_owned()
        } else {
            alt_title.trim().to_owned()
        };
        let warn_border = Hsla {
            a: if p.dark { 0.55 } else { 0.45 },
            ..rgb(p.warning()).into()
        };
        let warn_bg = Hsla {
            a: if p.dark { 0.11 } else { 0.07 },
            ..rgb(p.warning()).into()
        };
        let warn_tile = Hsla {
            a: if p.dark { 0.22 } else { 0.14 },
            ..rgb(p.warning()).into()
        };

        let left_info = div()
            .flex_1()
            .min_w_0()
            .flex()
            .items_start()
            .gap(px(10.))
            .child(
                div()
                    .w(px(30.))
                    .h(px(30.))
                    .flex_shrink_0()
                    .rounded(px(7.))
                    .bg(warn_tile)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        icon("diagram")
                            .with_size(px(15.))
                            .text_color(rgb(p.warning())),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .min_w_0()
                            .text_size(px(title_fs))
                            .line_height(px(title_fs * 1.4))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(p.heading_ink()))
                            .child(display_title),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .text_size(px(meta_fs))
                            .line_height(px(meta_fs * 1.45))
                            .text_color(rgb(p.muted))
                            .child(format!(
                                "未找到图表文件 chart:{chart_id}，可重新关联 HTML 文件"
                            )),
                    ),
            );

        let mut inner = div()
            .flex_1()
            .min_w_0()
            .px(px(12.))
            .py(px(10.))
            .flex()
            .gap(px(10.));
        inner = if stack_actions {
            inner.flex_col().items_stretch()
        } else {
            inner.items_center().justify_between()
        };
        inner = inner.child(left_info);

        if !writer.read_only {
            let id_for_btn = missing_id.clone();
            let mut action_row = div()
                .flex()
                .items_center()
                .gap(px(6.))
                .flex_shrink_0()
                .when(stack_actions, |d| d.justify_end())
                .on_mouse_down(MouseButton::Left, |_, _, c| c.stop_propagation())
                .child(
                    UiButton::new(("ext-chart-relocate", node_pos), "关联 HTML…", p)
                        .tone(ButtonTone::Secondary)
                        .scale(ButtonScale::Sm)
                        .on_click(cx.listener(move |_, _, _, c| {
                            c.emit(Changed::EditChart {
                                id: id_for_btn.clone(),
                                node_pos,
                                delete_pos,
                            });
                        })),
                );
            if let Some(del_pos) = delete_pos {
                action_row = action_row.child(
                    IconButton::new(
                        ("ext-chart-missing-del", node_pos),
                        "trash",
                        "移除图表引用",
                        p,
                    )
                    .compact()
                    .quiet()
                    .on_click(cx.listener(move |s, _, w, c| {
                        if !s.read_only && s.prose.delete_block_at(del_pos) {
                            s.selected_image = None;
                            s.after_prose_edit(w, c);
                        }
                    })),
                );
            }
            inner = inner.child(action_row);
        }

        return div()
            .id(("ext-chart-missing", node_pos))
            .w_full()
            .my(px(8.))
            .rounded(px(9.))
            .overflow_hidden()
            .border_1()
            .border_color(if highlighted {
                rgb(p.accent).into()
            } else {
                warn_border
            })
            .bg(warn_bg)
            .flex()
            .items_stretch()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |s, _, w, c| {
                    if !s.read_only
                        && let Some(del_pos) = delete_pos
                    {
                        s.selected_image = Some(del_pos);
                        s.focus(w, c);
                        c.notify();
                    }
                    c.stop_propagation();
                }),
            )
            .child(
                div()
                    .w(px(3.))
                    .my(px(9.))
                    .ml(px(7.))
                    .flex_shrink_0()
                    .rounded_full()
                    .bg(rgb(p.warning())),
            )
            .child(inner)
            .into_any_element();
    };

    let display_title = if !chart.meta.title.trim().is_empty() {
        chart.meta.title.clone()
    } else if !alt_title.trim().is_empty() {
        alt_title.trim().to_owned()
    } else {
        chart.meta.id.clone()
    };
    let caption = chart.meta.caption.trim().to_owned();
    let has_caption = !caption.is_empty();

    let html_for_card = chart.html_path.clone();
    let html_for_btn = chart.html_path.clone();
    let id_for_edit = chart.meta.id.clone();

    let card_bg = if in_range_selection {
        p.selection_bg()
    } else {
        Hsla {
            a: if p.dark { 0.56 } else { 0.72 },
            ..rgb(p.rail).into()
        }
    };
    let card_hover_bg = Hsla {
        a: if p.dark { 0.78 } else { 0.96 },
        ..rgb(p.rail).into()
    };
    let card_border: Hsla = if highlighted {
        rgb(p.accent).into()
    } else {
        Hsla {
            a: if p.dark { 0.65 } else { 0.72 },
            ..rgb(p.edge).into()
        }
    };
    let card_hover_border: Hsla = if highlighted {
        rgb(p.accent).into()
    } else {
        p.accent_soft(if p.dark { 0.58 } else { 0.45 })
    };
    let accent_bar = Hsla {
        a: if highlighted {
            1.0
        } else if p.dark {
            0.85
        } else {
            0.78
        },
        ..rgb(p.accent).into()
    };

    let mut text_stack = div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(3.))
        .child(
            div()
                .min_w_0()
                .text_size(px(title_fs))
                .line_height(px(title_fs * 1.4))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(p.heading_ink()))
                .child(display_title.clone()),
        );
    if has_caption {
        text_stack = text_stack.child(
            div()
                .min_w_0()
                .text_size(px(meta_fs))
                .line_height(px(meta_fs * 1.5))
                .text_color(rgb(p.muted))
                .child(caption),
        );
    }

    let left_info = div()
        .flex_1()
        .min_w_0()
        .flex()
        .when(has_caption, |d| d.items_start())
        .when(!has_caption, |d| d.items_center())
        .gap(px(10.))
        .child(
            div()
                .w(px(30.))
                .h(px(30.))
                .flex_shrink_0()
                .when(has_caption, |d| d.mt(px(1.)))
                .rounded(px(7.))
                .bg(p.accent_soft(if p.dark { 0.20 } else { 0.11 }))
                .flex()
                .items_center()
                .justify_center()
                .child(icon("diagram").with_size(px(15.)).text_color(rgb(p.accent))),
        )
        .child(text_stack);

    let mut actions = div()
        .flex()
        .items_center()
        .gap(px(4.))
        .flex_shrink_0()
        .when(stack_actions, |d| d.justify_end())
        .on_mouse_down(MouseButton::Left, |_, _, c| c.stop_propagation())
        .child(
            UiButton::new(("ext-chart-open-btn", node_pos), "打开交互图 ↗", p)
                .tone(ButtonTone::Secondary)
                .scale(ButtonScale::Sm)
                .accent(true)
                .tooltip(format!("在独立交互窗口中打开「{display_title}」"))
                .on_click(cx.listener(move |_, _, _, c| {
                    if let Err(err) = open_chart_interactive(&html_for_btn, dark) {
                        c.emit(Changed::ChartNotice(err));
                    }
                })),
        );

    if !writer.read_only {
        actions = actions.child(
            IconButton::new(
                ("ext-chart-edit", node_pos),
                "edit",
                format!("编辑或替换图表 - {display_title}"),
                p,
            )
            .compact()
            .quiet()
            .on_click(cx.listener(move |_, _, _, c| {
                c.emit(Changed::EditChart {
                    id: id_for_edit.clone(),
                    node_pos,
                    delete_pos,
                });
            })),
        );
    }

    let mut inner = div()
        .flex_1()
        .min_w_0()
        .px(px(13.))
        .py(px(if has_caption { 11. } else { 9. }))
        .flex()
        .gap(px(10.));
    inner = if stack_actions {
        inner.flex_col().items_stretch()
    } else {
        inner.items_center().justify_between()
    };
    inner = inner.child(left_info).child(actions);

    div()
        .id(("ext-chart-card", node_pos))
        .w_full()
        .my(px(8.))
        .rounded(px(9.))
        .overflow_hidden()
        .border_1()
        .border_color(card_border)
        .bg(card_bg)
        .cursor_pointer()
        .hover(move |s| s.bg(card_hover_bg).border_color(card_hover_border))
        .flex()
        .items_stretch()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |s, ev: &MouseDownEvent, w, c| {
                let select_only =
                    ev.modifiers.shift || ev.modifiers.control || ev.modifiers.platform;
                if select_only {
                    if !s.read_only
                        && let Some(del_pos) = delete_pos
                    {
                        s.selected_image = Some(del_pos);
                        s.focus(w, c);
                        c.notify();
                    }
                    c.stop_propagation();
                    return;
                }
                if let Err(err) = open_chart_interactive(&html_for_card, dark) {
                    c.emit(Changed::ChartNotice(err));
                }
                c.stop_propagation();
            }),
        )
        .child(
            div()
                .w(px(3.))
                .my(px(9.))
                .ml(px(7.))
                .flex_shrink_0()
                .rounded_full()
                .bg(accent_bar),
        )
        .child(inner)
        .into_any_element()
}

#[cfg(all(test, feature = "render-check"))]
mod tests {
    use crate::desktop::{self, Workbench, assets::Assets};
    use crate::preferences::AppearanceMode;
    use gpui_kit::{
        AnyWindowHandle, AppContext, Entity, HeadlessAppContext, px, size, test::TestWindowExt,
    };
    use markverse_ext_knowledge::{chart_store::import_chart, drawer_store::create_drawer_with_id};
    use std::{fs, path::PathBuf, sync::Arc};

    #[::core::prelude::v1::test]
    fn compact_chart_card_and_narrow_drawer_render_cleanly() {
        let dir = std::env::temp_dir().join(format!("mv-chart-card-visual-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let doc = dir.join("demo.md");
        let main_md = concat!(
            "# 交互图表卡片验收\n\n",
            "正文里直接点击下方卡片或右侧按钮即可弹出独立交互图表窗口。\n\n",
            "![美光高位派发与毛利拐点实例](chart:mu-distribution)\n\n",
            "![黄金 21 年宏观回测](chart:gold-macro)\n\n",
            "![待关联图表占位](chart:missing-demo)\n",
        );
        fs::write(&doc, main_md).unwrap();

        let html1 = dir.join("mu.html");
        fs::write(
            &html1,
            "<html><head><title>美光高位派发</title></head><body>ok</body></html>",
        )
        .unwrap();
        let html2 = dir.join("gold.html");
        fs::write(
            &html2,
            "<html><head><title>黄金回测</title></head><body>ok</body></html>",
        )
        .unwrap();

        import_chart(
            &doc,
            Some(&dir),
            &html1,
            Some("mu-distribution"),
            "美光高位派发与毛利拐点实例",
            "2026-06~10 主升与派发节奏对比（含毛利率实绩副图与历史分位线）",
            760,
            true,
        )
        .unwrap();
        import_chart(
            &doc,
            Some(&dir),
            &html2,
            Some("gold-macro"),
            "黄金 21 年宏观周期回测（2005–2026）",
            "",
            760,
            true,
        )
        .unwrap();

        let drawer_md = concat!(
            "## 高位派发复盘\n\n",
            "![美光高位派发与毛利拐点实例](chart:mu-distribution)\n\n",
            "![黄金 21 年宏观回测](chart:gold-macro)\n\n",
            "| 标的 | 阶段 | 关键量价信号 | 应对策略 |\n",
            "| :--- | :--- | :--- | :--- |\n",
            "| 中际旭创 | 高位震荡 | 放量滞涨 + 日内长上影 | 分批减仓并下移止盈线 |\n",
            "| 美光科技 | 二次冲顶 | 财报兑现后高开低走 | 跌破 20 日线果断离场 |\n",
        );
        create_drawer_with_id(
            &doc,
            Some(&dir),
            Some("dist-case"),
            "高位派发流程实例",
            drawer_md,
        )
        .unwrap();

        let dump_dir = std::env::var_os("MV_DUMP_SHOTS").map(PathBuf::from);
        let platform = gpui_kit::platform::current_platform(!cfg!(target_os = "windows"));
        let mut cx = if dump_dir.is_some() {
            HeadlessAppContext::with_platform(
                platform.text_system(),
                Arc::new(Assets),
                gpui_kit::platform::current_headless_renderer,
            )
        } else {
            HeadlessAppContext::with_asset_source(platform.text_system(), Arc::new(Assets))
        };
        cx.update(|c| {
            c.set_reduce_motion(true);
            desktop::init(c);
        });

        let built = std::rc::Rc::new(std::cell::RefCell::new(None::<Entity<Workbench>>));
        let built_clone = built.clone();
        let handle: AnyWindowHandle = cx
            .open_window(size(px(1220.), px(780.)), move |w, c| {
                let wb = c.new(|c| Workbench::empty_preview(w, c));
                *built_clone.borrow_mut() = Some(wb.clone());
                c.new(|c| gpui_kit::base::Root::new(wb, w, c))
            })
            .unwrap()
            .into();
        let wb = built.borrow_mut().take().unwrap();

        let snap = |cx: &mut HeadlessAppContext, name: &str| {
            cx.update_window(handle, |_, w, c| w.render_frame(c))
                .unwrap();
            if let Some(ref out) = dump_dir {
                let _ = fs::create_dir_all(out);
                cx.capture_screenshot(handle)
                    .expect("GPU headless renderer")
                    .save(out.join(name))
                    .unwrap();
            }
        };

        cx.update_window(handle, |_, w, c| {
            wb.update(c, |s, c| {
                s.folder = Some(dir.clone());
                s.tabs[0].path = Some(doc.clone());
                s.tabs[0].name = "demo.md".into();
                s.tabs[0].writer.update(c, |wr, c| {
                    wr.replace_document_source(main_md, w, c);
                });
                s.ext_sync_active_context(c);
                assert_eq!(s.ext_host.charts.len(), 2);
                assert_eq!(s.ext_host.drawers.len(), 1);
                s.set_appearance(AppearanceMode::Light, w, c);
            });
            w.render_frame(c);
        })
        .unwrap();
        snap(&mut cx, "verify_chart_card_light.png");

        // Open 520px drawer showing chart cards + stacked table
        cx.update_window(handle, |_, w, c| {
            wb.update(c, |s, c| {
                s.ext_host.config.drawer_width = 520.0;
                s.ext_open_drawer("dist-case", w, c);
                assert_eq!(s.ext_host.open_drawer_id.as_deref(), Some("dist-case"));
            });
            w.render_frame(c);
        })
        .unwrap();
        snap(&mut cx, "verify_chart_card_drawer_520_light.png");

        // Shrink drawer to 360px narrowest width and inspect stacked card actions + table
        cx.update_window(handle, |_, w, c| {
            wb.update(c, |s, c| {
                s.ext_host.config.drawer_width = 360.0;
                s.ext_sync_drawer_writer_prefs(c);
                c.notify();
            });
            w.render_frame(c);
        })
        .unwrap();
        snap(&mut cx, "verify_chart_card_drawer_360_light.png");

        // Dark mode with 520px drawer + main cards visible side-by-side
        cx.update_window(handle, |_, w, c| {
            wb.update(c, |s, c| {
                s.ext_host.config.drawer_width = 520.0;
                s.set_appearance(AppearanceMode::Dark, w, c);
                s.ext_sync_drawer_writer_prefs(c);
                c.notify();
            });
            w.render_frame(c);
        })
        .unwrap();
        snap(&mut cx, "verify_chart_card_drawer_520_dark.png");

        let _ = fs::remove_dir_all(&dir);
    }
}
