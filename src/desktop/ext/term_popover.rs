//! Floating hover / pinned popover explaining a glossary term capsule.

use crate::desktop::assets::icon;
use crate::desktop::theme::Palette;
use crate::desktop::ui::dialog::{clamp_popover_above, clamp_popover_origin};
use crate::desktop::workbench::Workbench;
use gpui_kit::{
    component::{
        Sizable,
        button::{Button, ButtonVariants},
    },
    prelude::*,
    *,
};

const POPOVER_WIDTH: f32 = 320.0;

pub(in crate::desktop) fn render_term_popover(
    wb: &Workbench,
    viewport: Size<Pixels>,
    p: Palette,
    cx: &mut Context<Workbench>,
) -> Option<AnyElement> {
    let pop = wb.ext_host.term_popover.as_ref()?;
    if !pop.visible {
        return None;
    }

    let fp = p.floating();
    let resolved = pop.hit.resolved.clone();
    let prose_range = pop.hit.prose_range.clone();
    let anchor = pop.hit.anchor;
    let vh = f32::from(viewport.height);
    let place_above = f32::from(anchor.y) > vh * 0.62;

    let mut card = div()
        .id("ext-term-popover")
        .occlude()
        .w(px(POPOVER_WIDTH))
        .rounded(px(12.))
        .bg(rgb(fp.paper))
        .border_1()
        .border_color(rgb(fp.edge))
        .shadow_lg()
        .p(px(12.))
        .flex()
        .flex_col()
        .gap(px(8.))
        .on_mouse_down(MouseButton::Left, |_, _, c| c.stop_propagation())
        .on_hover(cx.listener(|s, hovered: &bool, _, c| {
            s.ext_set_term_popover_hover(*hovered, c);
        }));

    // Header: Term name + scope badge + pin indicator
    let scope_label = resolved.scope.label_zh();
    card = card.child(
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(13.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(fp.ink))
                    .child(resolved.term.clone()),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .px(px(6.))
                    .py(px(2.))
                    .rounded(px(999.))
                    .bg(fp.accent_soft(if fp.dark { 0.22 } else { 0.11 }))
                    .text_size(px(10.5))
                    .text_color(rgb(fp.accent))
                    .child(scope_label),
            ),
    );

    // Definition body
    let body_text = resolved
        .definition
        .clone()
        .unwrap_or_else(|| "该术语尚未填写解释，点击下方按钮即可补充自定义定义。".to_owned());
    let has_def = resolved.definition.is_some();
    card = card.child(
        div()
            .w_full()
            .text_size(px(12.5))
            .line_height(relative(1.55))
            .text_color(rgb(if has_def { fp.ink } else { fp.muted }))
            .child(body_text),
    );

    // Compact action footer
    let edit_term = resolved.term.clone();
    let edit_def = resolved.definition.clone();
    let edit_scope = resolved.scope;
    let edit_range = prose_range.clone();
    let copy_def = resolved.definition.clone();
    let copied = pop.copied;
    let from_drawer = pop.from_drawer;
    let is_readonly = wb
        .ext_target_writer(from_drawer)
        .is_some_and(|w| w.read(cx).read_only);

    let mut actions = div()
        .pt(px(4.))
        .border_t_1()
        .border_color(Hsla {
            a: 0.45,
            ..rgb(fp.edge).into()
        })
        .flex()
        .items_center()
        .justify_between()
        .gap(px(4.));

    let mut left_btns = div().flex().items_center().gap(px(2.));
    if let Some(def_str) = copy_def {
        left_btns = left_btns.child(
            Button::new("ext-term-copy")
                .ghost()
                .cursor_pointer()
                .h(px(24.))
                .px(px(6.))
                .rounded(px(5.))
                .text_color(rgb(if copied { fp.accent } else { fp.muted }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .text_size(px(11.5))
                        .child(icon(if copied { "check" } else { "copy" }).with_size(px(11.5)))
                        .child(if copied { "已复制" } else { "复制" }),
                )
                .on_click(cx.listener(move |s, _, _, c| {
                    c.write_to_clipboard(ClipboardItem::new_string(def_str.clone()));
                    if let Some(ref mut p_state) = s.ext_host.term_popover {
                        p_state.copied = true;
                    }
                    c.notify();
                })),
        );
    }

    left_btns = left_btns.child(
        Button::new("ext-term-edit")
            .ghost()
            .cursor_pointer()
            .h(px(24.))
            .px(px(6.))
            .rounded(px(5.))
            .text_color(rgb(fp.accent))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .text_size(px(11.5))
                    .child(icon("edit").with_size(px(11.5)))
                    .child(if has_def {
                        "编辑术语"
                    } else {
                        "补充解释"
                    }),
            )
            .on_click(cx.listener(move |s, _, w, c| {
                let range_for_apply =
                    if edit_scope == markverse_ext_knowledge::glossary::TermScope::Inline {
                        edit_range.clone()
                    } else {
                        None
                    };
                s.ext_open_glossary_modal_from(
                    Some((edit_term.clone(), edit_def.clone(), edit_scope)),
                    range_for_apply,
                    from_drawer,
                    w,
                    c,
                );
            })),
    );

    if !is_readonly && let Some(range) = prose_range {
        left_btns = left_btns.child(
            Button::new("ext-term-unlink")
                .ghost()
                .cursor_pointer()
                .h(px(24.))
                .px(px(6.))
                .rounded(px(5.))
                .text_color(rgb(fp.muted))
                .tooltip("移除正文中的术语标记（保留文字）")
                .child(div().text_size(px(11.5)).child("去标记"))
                .on_click(cx.listener(move |s, _, w, c| {
                    s.ext_unlink_term_hit_from(range.clone(), from_drawer, w, c);
                })),
        );
    }

    actions = actions.child(left_btns).child(
        Button::new("ext-term-close")
            .ghost()
            .cursor_pointer()
            .w(px(22.))
            .h(px(22.))
            .p_0()
            .rounded(px(5.))
            .text_color(rgb(fp.muted))
            .tooltip("关闭 (Esc)")
            .accessibility_label("关闭术语卡片")
            .child(icon("close").with_size(px(11.5)))
            .on_click(cx.listener(|s, _, _, c| {
                s.ext_clear_term_popover(c);
            })),
    );

    card = card.child(actions);

    let wrapper = if place_above {
        let (left, bottom_inset, _max_h) = clamp_popover_above(
            point(anchor.x - px(POPOVER_WIDTH / 2.0), anchor.y - px(10.)),
            POPOVER_WIDTH,
            viewport,
        );
        div().absolute().left(left).bottom(bottom_inset).child(card)
    } else {
        let origin = clamp_popover_origin(
            point(anchor.x - px(POPOVER_WIDTH / 2.0), anchor.y + px(14.)),
            POPOVER_WIDTH,
            180.0,
            viewport,
        );
        div().absolute().left(origin.x).top(origin.y).child(card)
    };

    Some(wrapper.into_any_element())
}
