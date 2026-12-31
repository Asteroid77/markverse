//! Custom glossary manager & "Set as Term" modal dialog (`glossary_modal.rs`).
//!
//! Allows users to add/edit/delete custom terms across Inline / Document / Workspace / Global
//! scopes, insert terms into the active document, and toggle automatic highlighting for
//! unmarked glossary terms.

use crate::desktop::controls::IconButton;
use crate::desktop::theme::Palette;
use crate::desktop::ui::{
    ButtonScale, ButtonTone, FeedbackTone, UiButton, UiDialog, UiInlineNotice, UiSegmented,
    UiSwitch, UiTextField,
};
use crate::desktop::workbench::Workbench;
use gpui_kit::{prelude::*, *};
use markverse_ext_knowledge::glossary::TermScope;

pub(in crate::desktop) fn render_glossary_modal(
    wb: &Workbench,
    p: Palette,
    window: &mut Window,
    cx: &mut Context<Workbench>,
) -> Option<AnyElement> {
    if !wb.ext_host.glossary_modal_open {
        return None;
    }

    let ui = f32::from(wb.prefs.ui_scale);
    let auto_on = wb.ext_host.config.auto_highlight_glossary;
    let has_workspace = wb.ext_writable_workspace_glossary_path().is_some();
    let has_selection = wb.ext_host.glossary_apply_selection.is_some();
    let active_scope = wb.ext_host.glossary_target_scope;
    let raw_query = wb
        .ext_host
        .glossary_search_input
        .read(cx)
        .value()
        .to_string();
    let entries_slice = wb.ext_host.glossary.all_entries();

    // Scope selector backed by author's native `UiSegmented` control
    let scope_options: Vec<(&'static str, TermScope)> = if has_workspace {
        vec![
            ("行内自带", TermScope::Inline),
            ("本文档", TermScope::Document),
            ("工作区库", TermScope::Workspace),
            ("全局库", TermScope::Global),
        ]
    } else {
        vec![
            ("行内自带", TermScope::Inline),
            ("本文档", TermScope::Document),
            ("全局库", TermScope::Global),
        ]
    };
    let effective_scope = if !has_workspace && active_scope == TermScope::Workspace {
        TermScope::Document
    } else {
        active_scope
    };
    let scope_row = UiSegmented::render(
        "ext-term-scope",
        &scope_options,
        effective_scope,
        p,
        |s: &mut Workbench, scope, _, c| {
            s.ext_host.glossary_target_scope = scope;
            s.ext_host.glossary_error = None;
            c.notify();
        },
        window,
        cx,
    );

    let list_box = wb
        .ext_host
        .with_filtered_glossary_indices(&raw_query, |matched_indices| {
            let mut list_box = div()
                .id("ext-glossary-entries")
                .w_full()
                .max_h(px(210.))
                .overflow_y_scroll()
                .track_scroll(&wb.ext_host.glossary_list_scroll)
                .flex()
                .flex_col()
                .gap(px(4.));

            if matched_indices.is_empty() {
                list_box = list_box.child(
                    div()
                        .py(px(18.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px((ui - 0.5).clamp(11.5, 14.5)))
                        .text_color(rgb(p.muted))
                        .child(if raw_query.is_empty() {
                            "暂无自定义术语，可在上方添加第一条术语解释。"
                        } else {
                            "没有匹配的术语。"
                        }),
                );
            } else {
                for (idx, &entry_idx) in matched_indices.iter().enumerate() {
                    let entry = &entries_slice[entry_idx];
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
                                                    .text_size(px((ui - 0.5).clamp(11.5, 14.5)))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(rgb(p.ink))
                                                    .child(entry.term.clone()),
                                            )
                                            .child(
                                                div()
                                                    .px(px(5.))
                                                    .py(px(1.))
                                                    .rounded(px(999.))
                                                    .bg(p.accent_soft(if p.dark {
                                                        0.2
                                                    } else {
                                                        0.1
                                                    }))
                                                    .text_size(px((ui - 3.0).max(10.0)))
                                                    .text_color(rgb(p.accent))
                                                    .child(entry.scope.label_zh()),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_size(px((ui - 1.0).clamp(11.0, 14.0)))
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
                                        UiButton::new(("ext-term-insert-row", idx), "插入", p)
                                            .tone(ButtonTone::Ghost)
                                            .scale(ButtonScale::Sm)
                                            .accent(true)
                                            .tooltip("插入术语胶囊到正文光标处")
                                            .on_click(cx.listener(move |s, _, w, c| {
                                                s.ext_insert_term_into_active_doc(
                                                    &insert_term,
                                                    w,
                                                    c,
                                                );
                                            })),
                                    )
                                    .child(
                                        IconButton::new(
                                            ("ext-term-edit-row", idx),
                                            "edit",
                                            format!("编辑术语 - {}", edit_term),
                                            p,
                                        )
                                        .compact()
                                        .quiet()
                                        .on_click(
                                            cx.listener(move |s, _, w, c| {
                                                // Clear any stale document selection so editing an existing
                                                // glossary entry never overwrites the user's selected text.
                                                s.ext_host.glossary_apply_selection = None;
                                                s.ext_host.glossary_target_scope = edit_scope;
                                                s.ext_host.glossary_editing_original =
                                                    Some((edit_term.clone(), edit_scope));
                                                s.ext_host
                                                    .glossary_term_input
                                                    .update(c, |st, cx| {
                                                        st.set_value(edit_term.clone(), w, cx)
                                                    });
                                                s.ext_host
                                                    .glossary_def_input
                                                    .update(c, |st, cx| {
                                                        st.set_value(edit_def.clone(), w, cx)
                                                    });
                                                c.notify();
                                            }),
                                        ),
                                    )
                                    .child({
                                        let pending_del = wb
                                            .ext_host
                                            .glossary_delete_confirm
                                            .as_ref()
                                            .is_some_and(|(t, sc)| {
                                                t == &del_term && *sc == del_scope
                                            });
                                        if pending_del {
                                            UiButton::new(("ext-term-del-row", idx), "确认?", p)
                                                .tone(ButtonTone::Danger)
                                                .scale(ButtonScale::Sm)
                                                .tooltip("再次点击确认删除该术语")
                                                .on_click(cx.listener(move |s, _, w, c| {
                                                    s.ext_delete_custom_term(
                                                        &del_term, del_scope, w, c,
                                                    );
                                                }))
                                                .into_any_element()
                                        } else {
                                            IconButton::new(
                                                ("ext-term-del-row", idx),
                                                "trash",
                                                format!("删除术语 - {}", del_term),
                                                p,
                                            )
                                            .compact()
                                            .quiet()
                                            .on_click(cx.listener(move |s, _, _, c| {
                                                s.ext_host.glossary_delete_confirm =
                                                    Some((del_term.clone(), del_scope));
                                                c.notify();
                                            }))
                                            .into_any_element()
                                        }
                                    }),
                            ),
                    );
                }
            }
            list_box
        });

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
                                .text_size(px((ui - 0.5).clamp(11.5, 14.5)))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(p.ink))
                                .child("自动识别正文中未标记的术语"),
                        )
                        .child(
                            div()
                                .text_size(px((ui - 1.5).clamp(10.5, 13.5)))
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
                        .text_size(px((ui - 1.0).clamp(11.0, 14.0)))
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
            .text_size(px((ui - 1.5).clamp(10.5, 13.5)))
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
