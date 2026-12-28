//! Interactive HTML Chart import / edit / replace modal dialog (`chart_modal.rs`).
//!
//! Reuses host `UiDialog`, `UiTextField`, `UiButton`, `IconButton`, and `UiInlineNotice`
//! with 100% host `Palette` & `ui_scale` alignment.

use crate::desktop::theme::Palette;
use crate::desktop::ui::{
    ButtonScale, ButtonTone, FeedbackTone, UiButton, UiDialog, UiInlineNotice, UiTextField,
};
use crate::desktop::workbench::Workbench;
use gpui_kit::{prelude::*, *};

pub(in crate::desktop) fn render_chart_modal(
    wb: &Workbench,
    p: Palette,
    _window: &mut Window,
    cx: &mut Context<Workbench>,
) -> Option<AnyElement> {
    if !wb.ext_host.chart_modal_open {
        return None;
    }

    let ui = f32::from(wb.prefs.ui_scale);
    let label_fs = (ui - 1.5).clamp(11.0, 13.5);
    let hint_fs = (ui - 2.0).clamp(10.5, 13.0);
    let is_edit = wb.ext_host.chart_modal_editing_id.is_some();
    let can_remove_ref = is_edit && wb.ext_host.chart_modal_edit_delete_target.is_some();
    let submitting = wb.ext_host.chart_modal_submitting;
    let existing_charts = if !is_edit {
        wb.ext_host.chart_modal_existing.as_slice()
    } else {
        &[]
    };

    let selected_file_label = wb
        .ext_host
        .chart_modal_source_path
        .as_ref()
        .map(|path| {
            path.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| {
            if is_edit {
                "保持当前已归档 HTML 不变".to_owned()
            } else {
                "尚未选择 HTML 图表文件".to_owned()
            }
        });

    let mut content = div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(10.))
        // File picker row
        .child(
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .text_size(px(label_fs))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(p.muted))
                        .child(if is_edit {
                            "图表 HTML 文件（留空保持原文件，可一键替换为新版）"
                        } else {
                            "图表 HTML 文件（将自动归档至 .markverse/charts/）"
                        }),
                )
                .child(
                    div()
                        .w_full()
                        .px(px(10.))
                        .py(px(7.))
                        .rounded(px(8.))
                        .bg(Hsla {
                            a: if p.dark { 0.45 } else { 0.6 },
                            ..rgb(p.rail).into()
                        })
                        .border_1()
                        .border_color(Hsla {
                            a: 0.5,
                            ..rgb(p.edge).into()
                        })
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px((ui - 0.5).clamp(11.5, 14.5)))
                                .text_color(rgb(if wb.ext_host.chart_modal_source_path.is_some() {
                                    p.ink
                                } else {
                                    p.muted
                                }))
                                .truncate()
                                .child(selected_file_label),
                        )
                        .child(
                            UiButton::new(
                                "ext-chart-pick-file",
                                if is_edit {
                                    "替换 HTML…"
                                } else {
                                    "选择文件…"
                                },
                                p,
                            )
                            .tone(ButtonTone::Secondary)
                            .scale(ButtonScale::Sm)
                            .on_click(cx.listener(|s, _, w, c| {
                                s.ext_prompt_chart_html_file(w, c);
                            })),
                        ),
                ),
        )
        // ID + Height row
        .child(
            div()
                .w_full()
                .flex()
                .items_start()
                .gap(px(10.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(
                            div()
                                .text_size(px(label_fs))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(p.muted))
                                .child("图表 ID（对应 ![标题](chart:ID)）"),
                        )
                        .child(if is_edit {
                            div()
                                .h(px(32.))
                                .px(px(10.))
                                .rounded(px(7.))
                                .bg(Hsla {
                                    a: 0.45,
                                    ..rgb(p.rail).into()
                                })
                                .border_1()
                                .border_color(Hsla {
                                    a: 0.45,
                                    ..rgb(p.edge).into()
                                })
                                .flex()
                                .items_center()
                                .text_size(px((ui - 0.5).clamp(11.5, 14.5)))
                                .text_color(rgb(p.muted))
                                .child(
                                    wb.ext_host
                                        .chart_modal_editing_id
                                        .clone()
                                        .unwrap_or_default(),
                                )
                                .into_any_element()
                        } else {
                            UiTextField::new("ext-chart-id-input", &wb.ext_host.chart_id_input, p)
                                .recessed()
                                .aria_label("图表 ID")
                                .into_any_element()
                        }),
                )
                .child(
                    div()
                        .w(px(116.))
                        .flex_shrink_0()
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(
                            div()
                                .text_size(px(label_fs))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(p.muted))
                                .child("默认高度 (px)"),
                        )
                        .child(
                            UiTextField::new(
                                "ext-chart-height-input",
                                &wb.ext_host.chart_height_input,
                                p,
                            )
                            .recessed()
                            .aria_label("图表默认高度"),
                        ),
                ),
        )
        // Title row
        .child(
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .text_size(px(label_fs))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(p.muted))
                        .child("显示标题"),
                )
                .child(
                    UiTextField::new("ext-chart-title-input", &wb.ext_host.chart_title_input, p)
                        .recessed()
                        .aria_label("图表显示标题"),
                ),
        )
        // Caption row
        .child(
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .text_size(px(label_fs))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(p.muted))
                        .child("底部图注说明（可选，不污染正文源码）"),
                )
                .child(
                    UiTextField::new(
                        "ext-chart-caption-input",
                        &wb.ext_host.chart_caption_input,
                        p,
                    )
                    .recessed()
                    .aria_label("图表底部图注"),
                ),
        );

    if let Some(ref err) = wb.ext_host.chart_modal_error {
        content = content.child(UiInlineNotice::new(
            "ext-chart-err",
            FeedbackTone::Error,
            err.clone(),
            p,
        ));
    }

    // Quick-insert section for already-archived charts in `.markverse/charts/`
    if !is_edit && !existing_charts.is_empty() {
        let mut quick_list = div()
            .id("ext-chart-existing-list")
            .w_full()
            .max_h(px(140.))
            .overflow_y_scroll()
            .track_scroll(&wb.ext_host.chart_list_scroll)
            .flex()
            .flex_col()
            .gap(px(4.));

        for (idx, item) in existing_charts.iter().enumerate() {
            let cid = item.meta.id.clone();
            let ctitle = item.meta.title.clone();
            quick_list = quick_list.child(
                div()
                    .id(("ext-chart-quick", idx))
                    .w_full()
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(px(7.))
                    .bg(Hsla {
                        a: if p.dark { 0.4 } else { 0.55 },
                        ..rgb(p.rail).into()
                    })
                    .border_1()
                    .border_color(Hsla {
                        a: 0.45,
                        ..rgb(p.edge).into()
                    })
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(1.))
                            .child(
                                div()
                                    .text_size(px((ui - 0.5).clamp(11.5, 14.0)))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(p.ink))
                                    .truncate()
                                    .child(item.meta.title.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(hint_fs))
                                    .text_color(rgb(p.muted))
                                    .child(format!("chart:{}", item.meta.id)),
                            ),
                    )
                    .child(
                        UiButton::new(("ext-chart-quick-ins", idx), "直接插入", p)
                            .tone(ButtonTone::Ghost)
                            .scale(ButtonScale::Sm)
                            .on_click(cx.listener(move |s, _, w, c| {
                                s.ext_insert_existing_chart(&cid, &ctitle, w, c);
                            })),
                    ),
            );
        }

        content = content.child(
            div()
                .w_full()
                .pt(px(6.))
                .border_t_1()
                .border_color(Hsla {
                    a: 0.45,
                    ..rgb(p.edge).into()
                })
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    div()
                        .text_size(px(label_fs))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(p.muted))
                        .child("或直接复用本工作区已归档的图表"),
                )
                .child(quick_list),
        );
    }

    let footer_right = div()
        .flex()
        .items_center()
        .gap(px(8.))
        .child(
            UiButton::new("ext-chart-cancel", "取消", p)
                .tone(ButtonTone::Secondary)
                .scale(ButtonScale::Sm)
                .on_click(cx.listener(|s, _, w, c| s.ext_close_chart_modal(w, c))),
        )
        .child(
            UiButton::new(
                "ext-chart-submit",
                if submitting {
                    "处理中…"
                } else if is_edit {
                    "保存修改"
                } else {
                    "导入并插入"
                },
                p,
            )
            .tone(ButtonTone::Primary)
            .scale(ButtonScale::Sm)
            .icon("check")
            .disabled(submitting)
            .on_click(cx.listener(|s, _, w, c| s.ext_submit_chart_modal(w, c))),
        );

    let footer_left: AnyElement = if can_remove_ref {
        UiButton::new("ext-chart-remove-ref", "移除此引用", p)
            .tone(ButtonTone::Ghost)
            .scale(ButtonScale::Sm)
            .icon("trash")
            .tooltip("仅从当前文档移除该图表引用（不删除 .markverse/charts/ 归档文件）")
            .on_click(cx.listener(|s, _, w, c| s.ext_remove_chart_reference(w, c)))
            .into_any_element()
    } else {
        div()
            .text_size(px(hint_fs))
            .text_color(rgb(p.muted))
            .child(if is_edit {
                "替换 HTML 后正文的 ![标题](chart:id) 无需改动"
            } else {
                "归档至 .markverse/charts/，正文仅留 ![标题](chart:id)"
            })
            .into_any_element()
    };

    let weak = cx.weak_entity();
    let dialog = UiDialog::new(
        if is_edit {
            "编辑 / 替换交互图表"
        } else {
            "插入交互图表"
        },
        p,
        wb.ext_host.chart_modal_focus.clone(),
        1.0,
        true,
        move |w, c| {
            let _ = weak.update(c, |s, c| {
                s.ext_close_chart_modal(w, c);
            });
        },
    )
    .width(560.)
    .dismiss_on_backdrop(true)
    .body_child(content)
    .footer_left(footer_left)
    .footer_right(footer_right);

    Some(dialog.into_any_element())
}
