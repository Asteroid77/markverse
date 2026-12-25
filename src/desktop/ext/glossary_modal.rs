//! Custom glossary manager & "Set as Term" modal dialog (`glossary_modal.rs`).
//!
//! Allows users to add/edit/delete custom terms across Inline / Document / Workspace / Global
//! scopes, insert terms into the active document, and toggle automatic highlighting for
//! unmarked glossary terms.

use crate::desktop::assets::icon;
use crate::desktop::theme::Palette;
use crate::desktop::ui::{
    ButtonScale, ButtonTone, FeedbackTone, UiButton, UiDialog, UiInlineNotice, UiSwitch,
    UiTextField,
};
use crate::desktop::workbench::Workbench;
use gpui_kit::{
    component::{
        Sizable,
        button::{Button, ButtonVariants},
    },
    prelude::*,
    *,
};
use markverse_ext_knowledge::glossary::TermScope;

pub(in crate::desktop) fn render_glossary_modal(
    wb: &Workbench,
    p: Palette,
    cx: &mut Context<Workbench>,
) -> Option<AnyElement> {
    if !wb.ext_host.glossary_modal_open {
        return None;
    }

    let auto_on = wb.ext_host.config.auto_highlight_glossary;
    let has_workspace = wb.folder.is_some();
    let has_selection = wb.ext_host.glossary_apply_selection.is_some();
    let active_scope = wb.ext_host.glossary_target_scope;
    let query = wb
        .ext_host
        .glossary_search_input
        .read(cx)
        .value()
        .to_lowercase();

    let all_entries: Vec<_> = wb
        .ext_host
        .glossary
        .all_entries()
        .iter()
        .filter(|e| {
            query.is_empty()
                || e.term.to_lowercase().contains(&query)
                || e.definition.to_lowercase().contains(&query)
        })
        .cloned()
        .collect();

    // Scope selector pills
    let scopes: Vec<(TermScope, &'static str, bool)> = vec![
        (TermScope::Inline, "行内自带", true),
        (TermScope::Document, "本文档", true),
        (TermScope::Workspace, "工作区库", has_workspace),
        (TermScope::Global, "全局库", true),
    ];

    let mut scope_row = div().flex().flex_wrap().items_center().gap(px(6.));
    for (scope, label, enabled) in scopes {
        let selected = active_scope == scope;
        scope_row = scope_row.child(
            Button::new(("ext-term-scope", scope as usize))
                .ghost()
                .cursor_pointer()
                .h(px(26.))
                .px(px(10.))
                .rounded(px(999.))
                .bg(if selected {
                    p.accent_soft(if p.dark { 0.24 } else { 0.14 })
                } else {
                    rgb(p.rail).into()
                })
                .border_1()
                .border_color(rgb(if selected { p.accent } else { p.edge }))
                .text_color(rgb(if !enabled {
                    p.muted
                } else if selected {
                    p.accent
                } else {
                    p.ink
                }))
                .child(div().text_size(px(12.)).child(label))
                .on_click(cx.listener(move |s, _, _, c| {
                    if enabled {
                        s.ext_host.glossary_target_scope = scope;
                        s.ext_host.glossary_error = None;
                        c.notify();
                    }
                })),
        );
    }

    let mut list_box = div()
        .id("ext-glossary-entries")
        .w_full()
        .max_h(px(210.))
        .overflow_y_scroll()
        .track_scroll(&wb.ext_host.glossary_list_scroll)
        .flex()
        .flex_col()
        .gap(px(4.));

    if all_entries.is_empty() {
        list_box = list_box.child(
            div()
                .py(px(18.))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(12.5))
                .text_color(rgb(p.muted))
                .child(if query.is_empty() {
                    "暂无自定义术语，可在上方添加第一条术语解释。"
                } else {
                    "没有匹配的术语。"
                }),
        );
    } else {
        for (idx, entry) in all_entries.into_iter().enumerate() {
            let edit_term = entry.term.clone();
            let edit_def = entry.definition.clone();
            let edit_scope = entry.scope;
            let insert_term = entry.term.clone();
            let del_term = entry.term.clone();
            let del_scope = entry.scope;

            list_box = list_box.child(
                div()
                    .id(("ext-glossary-row", idx))
                    .w_full()
                    .min_w_0()
                    .px(px(10.))
                    .py(px(7.))
                    .rounded(px(8.))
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
                    .items_start()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(p.ink))
                                            .child(entry.term.clone()),
                                    )
                                    .child(
                                        div()
                                            .px(px(5.))
                                            .py(px(1.))
                                            .rounded(px(999.))
                                            .bg(p.accent_soft(if p.dark { 0.2 } else { 0.1 }))
                                            .text_size(px(10.))
                                            .text_color(rgb(p.accent))
                                            .child(entry.scope.label_zh()),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .line_height(relative(1.4))
                                    .text_color(rgb(p.muted))
                                    .child(entry.definition.clone()),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap(px(2.))
                            .child(
                                Button::new(("ext-term-insert-row", idx))
                                    .ghost()
                                    .cursor_pointer()
                                    .h(px(24.))
                                    .px(px(6.))
                                    .rounded(px(5.))
                                    .text_color(rgb(p.accent))
                                    .tooltip("插入术语胶囊到正文光标处")
                                    .child(div().text_size(px(11.5)).child("插入"))
                                    .on_click(cx.listener(move |s, _, w, c| {
                                        s.ext_insert_term_into_active_doc(&insert_term, w, c);
                                    })),
                            )
                            .child(
                                Button::new(("ext-term-edit-row", idx))
                                    .ghost()
                                    .cursor_pointer()
                                    .w(px(24.))
                                    .h(px(24.))
                                    .p_0()
                                    .rounded(px(5.))
                                    .text_color(rgb(p.muted))
                                    .tooltip("编辑术语")
                                    .accessibility_label(format!("编辑术语 - {}", edit_term))
                                    .child(icon("edit").with_size(px(12.)))
                                    .on_click(cx.listener(move |s, _, w, c| {
                                        s.ext_host.glossary_target_scope = edit_scope;
                                        s.ext_host.glossary_editing_original =
                                            Some((edit_term.clone(), edit_scope));
                                        s.ext_host.glossary_term_input.update(c, |st, cx| {
                                            st.set_value(edit_term.clone(), w, cx)
                                        });
                                        s.ext_host.glossary_def_input.update(c, |st, cx| {
                                            st.set_value(edit_def.clone(), w, cx)
                                        });
                                        c.notify();
                                    })),
                            )
                            .child({
                                let pending_del = wb
                                    .ext_host
                                    .glossary_delete_confirm
                                    .as_ref()
                                    .is_some_and(|(t, sc)| t == &del_term && *sc == del_scope);
                                Button::new(("ext-term-del-row", idx))
                                    .ghost()
                                    .cursor_pointer()
                                    .h(px(24.))
                                    .px(px(if pending_del { 6. } else { 0. }))
                                    .w(px(if pending_del { 48. } else { 24. }))
                                    .rounded(px(5.))
                                    .text_color(rgb(if pending_del { 0xdc2626 } else { p.muted }))
                                    .tooltip(if pending_del {
                                        "再次点击确认删除该术语"
                                    } else {
                                        "删除术语"
                                    })
                                    .accessibility_label(format!("删除术语 - {}", del_term))
                                    .child(if pending_del {
                                        div().text_size(px(11.)).child("确认?").into_any_element()
                                    } else {
                                        icon("trash").with_size(px(12.)).into_any_element()
                                    })
                                    .on_click(cx.listener(move |s, _, w, c| {
                                        let confirmed = s
                                            .ext_host
                                            .glossary_delete_confirm
                                            .as_ref()
                                            .is_some_and(|(t, sc)| {
                                                t == &del_term && *sc == del_scope
                                            });
                                        if confirmed {
                                            s.ext_delete_custom_term(&del_term, del_scope, w, c);
                                        } else {
                                            s.ext_host.glossary_delete_confirm =
                                                Some((del_term.clone(), del_scope));
                                            c.notify();
                                        }
                                    }))
                            }),
                    ),
            );
        }
    }

    let body = div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(12.))
        // Auto-highlight toggle row
        .child(
            div()
                .px(px(10.))
                .py(px(8.))
                .rounded(px(8.))
                .bg(rgb(p.rail))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(10.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(p.ink))
                                .child("自动识别正文中未标记的术语"),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(rgb(p.muted))
                                .child("开启后，正文普通文本命中下方术语库时自动渲染为胶囊（跳过代码块与链接）"),
                        ),
                )
                .child(
                    UiSwitch::new(
                        "ext-glossary-auto-toggle",
                        auto_on,
                        "自动识别未标记术语",
                        p,
                    )
                    .on_click(cx.listener(|s, _, _, c| {
                        s.ext_toggle_auto_highlight_glossary(c);
                    })),
                ),
        )
        // Custom term form
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    div()
                        .text_size(px(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(p.ink))
                        .child(if has_selection {
                            "将选中文本设为术语胶囊"
                        } else {
                            "添加或更新自定义术语"
                        }),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div().w(px(170.)).flex_shrink_0().child(
                                UiTextField::new(
                                    "ext-glossary-term-input",
                                    &wb.ext_host.glossary_term_input,
                                    p,
                                )
                                .recessed()
                                .aria_label("术语名称"),
                            ),
                        )
                        .child(
                            div().flex_1().min_w_0().child(
                                UiTextField::new(
                                    "ext-glossary-def-input",
                                    &wb.ext_host.glossary_def_input,
                                    p,
                                )
                                .recessed()
                                .aria_label("精简解释"),
                            ),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(scope_row)
                        .child(
                            UiButton::new(
                                "ext-glossary-save-btn",
                                if has_selection { "应用并保存" } else { "保存术语" },
                                p,
                            )
                            .tone(ButtonTone::Primary)
                            .scale(ButtonScale::Sm)
                            .icon("check")
                            .on_click(cx.listener(|s, _, w, c| {
                                s.ext_save_custom_term(w, c);
                            })),
                        ),
                )
                .when_some(wb.ext_host.glossary_error.clone(), |d, err| {
                    d.child(UiInlineNotice::new(
                        "ext-glossary-err",
                        FeedbackTone::Error,
                        err,
                        p,
                    ))
                }),
        )
        // Divider + Search + List
        .child(div().h(px(1.)).w_full().bg(rgb(p.edge)))
        .child(
            UiTextField::new(
                "ext-glossary-search",
                &wb.ext_host.glossary_search_input,
                p,
            )
            .icon("search")
            .clearable()
            .recessed()
            .aria_label("搜索自定义术语"),
        )
        .child(list_box);

    let weak = cx.weak_entity();
    let dialog = UiDialog::new(
        "自定义术语库",
        p,
        wb.ext_host.glossary_modal_focus.clone(),
        1.0,
        true,
        move |w, c| {
            let _ = weak.update(c, |s, c| {
                s.ext_close_glossary_modal(w, c);
            });
        },
    )
    .width(560.)
    .dismiss_on_backdrop(true)
    .body_child(body)
    .footer_left(
        div()
            .text_size(px(11.5))
            .text_color(rgb(p.muted))
            .child("优先级：行内自带 > 本文档 > 工作区 .markverse/glossary.md > 全局库"),
    )
    .footer_right(
        UiButton::new("ext-glossary-close", "完成", p)
            .tone(ButtonTone::Secondary)
            .scale(ButtonScale::Sm)
            .on_click(cx.listener(|s, _, w, c| {
                s.ext_close_glossary_modal(w, c);
            })),
    );

    Some(dialog.into_any_element())
}
