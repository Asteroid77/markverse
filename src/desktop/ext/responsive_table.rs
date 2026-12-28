//! Responsive narrow-width table renderer (`responsive_table.rs`).
//!
//! Morphs regular multi-column Markdown tables into clean, directly editable vertical
//! stacked cards (Header + `divide-y` 1/2-column key-value rows) whenever their own
//! container width becomes too tight for readable grid columns—without ever altering
//! the underlying Markdown document.

use crate::desktop::assets::icon;
use crate::desktop::prose_view::{
    BlockCtx, TableBoundsHook, TableRowBoundsProbe, render_block_node, render_preview_cell_content,
};
use crate::desktop::theme::Palette;
use crate::desktop::ui::{ButtonScale, ButtonTone, UiButton};
use crate::desktop::writer::Writer;
use crate::rich_editor::model::Node;
use gpui_kit::{component::Sizable, prelude::*, *};
use markverse_ext_knowledge::responsive_table::{
    TableFieldLayout, field_layout_for_header, kv_label_column_width, normalize_header_label,
    should_stack_table,
};

/// Resolve the live inner prose container width (in DIP) available to a table inside `writer`.
/// Uses the measured scroll viewport width once laid out, falling back to `ext_container_width_hint`
/// on the very first frame (e.g. when a floating drawer opens) to prevent a 1-frame grid flash.
pub(in crate::desktop) fn effective_table_container_width(writer: &Writer) -> f32 {
    let measured = f32::from(writer.scroll.bounds().size.width);
    let avail_w = if measured > 1.0 {
        measured
    } else {
        writer.ext_container_width_hint.unwrap_or(0.0)
    };
    if avail_w <= 1.0 {
        return 0.0;
    }
    crate::desktop::writer::effective_prose_column(writer.column, avail_w)
}

/// Return `Some(avail_col)` when the given table is eligible for automatic narrow stacked-card
/// presentation under the current container width and configuration.
pub(in crate::desktop) fn auto_stack_width_for_prose_table(
    writer: &Writer,
    col_count: usize,
    row_count: usize,
    has_merged_or_irregular: bool,
) -> Option<f32> {
    if !writer.ext_responsive_table_cards {
        return None;
    }
    let avail_col = effective_table_container_width(writer);
    should_stack_table(avail_col, col_count, row_count, has_merged_or_irregular)
        .then_some(avail_col)
}

/// Render a subtle single-line bar shown above a narrow table when the user manually
/// toggled it back to horizontal grid mode, offering a one-click return to stacked cards.
pub(in crate::desktop) fn render_grid_return_to_card_bar(
    my_table_id: usize,
    col_count: usize,
    data_rows: usize,
    prose_size: f32,
    p: Palette,
    cx: &mut Context<Writer>,
) -> AnyElement {
    let meta_size = (prose_size - 3.5).clamp(10.5, 13.0);
    div()
        .w_full()
        .h(px(30.))
        .px(px(10.))
        .mb(px(4.))
        .rounded(px(7.))
        .bg(Hsla {
            a: if p.dark { 0.45 } else { 0.65 },
            ..rgb(p.rail).into()
        })
        .border_1()
        .border_color(Hsla {
            a: 0.50,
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
                .truncate()
                .text_size(px(meta_size))
                .text_color(rgb(p.muted))
                .child(format!("窄屏横向表格 · {col_count}列 × {data_rows}行")),
        )
        .child(
            div()
                .flex_shrink_0()
                .on_mouse_down(MouseButton::Left, |_, _, c| c.stop_propagation())
                .child(
                    UiButton::new(("ext-tbl-to-card", my_table_id), "卡片视图", p)
                        .tone(ButtonTone::Ghost)
                        .scale(ButtonScale::Sm)
                        .icon("list")
                        .accent(true)
                        .tooltip("恢复窄屏垂直卡片视图")
                        .on_click(cx.listener(move |s, _, _, c| {
                            s.ext_table_force_grid.remove(&my_table_id);
                            c.notify();
                        })),
                ),
        )
        .into_any_element()
}

/// Render a regular Markdown table as editable vertical stacked cards inside a narrow `Writer`.
///
/// Layout contract:
/// - Single clean outer rounded frame (zero nested bordered boxes).
/// - Subtle top bar with table dimensions + ghost toggles (`编辑表头` / `表格视图`).
/// - Optional inline header editor revealed on demand or automatically whenever the caret
///   moves into row 0, eliminating any caret black hole.
/// - Each data row (`r_idx >= 1`) renders as:
///   - Header band: column 0 live editable cell as primary record identity + `col0_label · i/N`.
///   - Body fields: columns `1..K` separated by soft `divide-y` hairlines, automatically choosing
///     between 2-column key-value rows (`label | value`) and 1-column vertical stack based on
///     container width and individual header length.
#[allow(clippy::too_many_arguments)]
pub(in crate::desktop) fn render_stacked_prose_table(
    writer: &Writer,
    node: &Node,
    node_pos: usize,
    my_table_id: usize,
    avail_col: f32,
    is_active: bool,
    selected_cells: &[usize],
    bctx: BlockCtx,
    code_idx: &mut usize,
    task_idx: &mut usize,
    table_idx: &mut usize,
    cx: &mut Context<Writer>,
) -> AnyElement {
    let p = writer.palette;
    let prose_size = writer.prose_size;
    let label_size = (prose_size - 2.5).clamp(11.0, 14.0);
    let caption_size = (prose_size - 3.5).clamp(10.5, 13.0);
    let row_count = node.child_count();
    let header_row = node.child(0);
    let col_count = header_row.child_count();
    let data_row_count = row_count.saturating_sub(1);

    let col_specs: Vec<(SharedString, TableFieldLayout)> = (0..col_count)
        .map(|c| {
            let label = normalize_header_label(&header_row.child(c).text_content(), c);
            let layout = field_layout_for_header(avail_col, &label);
            (SharedString::from(label), layout)
        })
        .collect();
    let header_0 = col_specs
        .first()
        .map(|(lbl, _)| lbl.as_ref())
        .unwrap_or("项目")
        .to_owned();

    let r0_start = node_pos + 1;
    let r0_end = r0_start + header_row.node_size();
    let sel = writer.prose.selection();
    let sel_in_header = writer.caret_placed && sel.from() >= r0_start && sel.to() <= r0_end;
    let header_editor_pinned = writer.ext_table_edit_header.contains(&my_table_id);
    let show_header_editor = !writer.read_only && (sel_in_header || header_editor_pinned);

    let table_border_color = if is_active {
        Hsla {
            a: 0.42,
            ..rgb(p.accent).into()
        }
    } else {
        Hsla {
            a: 0.68,
            ..rgb(p.edge).into()
        }
    };
    let hairline = Hsla {
        a: if p.dark { 0.42 } else { 0.48 },
        ..rgb(p.edge).into()
    };
    let label_w = kv_label_column_width(avail_col);

    // ── Top control bar (low visual weight author UiButton ghost actions) ──
    let mut top_actions = div()
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap(px(2.))
        .on_mouse_down(MouseButton::Left, |_, _, c| c.stop_propagation());
    if !writer.read_only {
        top_actions = top_actions.child(
            UiButton::new(
                ("ext-tbl-hdr-edit", my_table_id),
                if show_header_editor {
                    "收起表头"
                } else {
                    "编辑表头"
                },
                p,
            )
            .tone(ButtonTone::Ghost)
            .scale(ButtonScale::Sm)
            .icon("edit")
            .active(show_header_editor)
            .tooltip(if show_header_editor {
                "收起表头字段编辑区"
            } else {
                "展开并原地编辑表头列名"
            })
            .on_click(cx.listener(move |s, _, w, c| {
                if show_header_editor {
                    s.ext_table_edit_header.remove(&my_table_id);
                    // If the caret/selection is still inside row 0 (`sel_in_header`), move it
                    // into row 1 so the header editor actually collapses immediately.
                    let cur_sel = s.prose.selection();
                    if s.caret_placed && cur_sel.from() >= r0_start && cur_sel.to() <= r0_end {
                        if !s.prose.focus_block(r0_end) {
                            s.caret_placed = false;
                        }
                        s.prose_overlay_dirty = true;
                        s.changed(w, c);
                    }
                    s.focus(w, c);
                } else {
                    s.ext_table_edit_header.insert(my_table_id);
                }
                c.notify();
            })),
        );
    }
    top_actions = top_actions.child(
        UiButton::new(("ext-tbl-to-grid", my_table_id), "表格视图", p)
            .tone(ButtonTone::Ghost)
            .scale(ButtonScale::Sm)
            .icon("table")
            .tooltip("临时切回传统多列网格视图")
            .on_click(cx.listener(move |s, _, _, c| {
                s.ext_table_force_grid.insert(my_table_id);
                c.notify();
            })),
    );

    let top_bar = div()
        .w_full()
        .h(px(32.))
        .px(px(10.))
        .rounded_t(px(8.))
        .bg(Hsla {
            a: if p.dark { 0.65 } else { 0.80 },
            ..rgb(p.rail).into()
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
                .items_center()
                .gap(px(5.))
                .text_size(px(caption_size))
                .text_color(rgb(p.muted))
                .child(icon("list").with_size(px(11.5)).flex_shrink_0())
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(if avail_col < 320.0 {
                            format!("{col_count}列 × {data_row_count}行")
                        } else {
                            format!("卡片视图 · {col_count}列 × {data_row_count}行")
                        }),
                ),
        )
        .child(top_actions);

    let mut container = div()
        .id(("pm-table-stacked", my_table_id))
        .relative()
        .w_full()
        .bg(rgb(p.paper))
        .rounded(px(9.))
        .p(px(1.))
        .flex()
        .flex_col()
        .child(
            div()
                .absolute()
                .inset_0()
                .rounded(px(9.))
                .border_1()
                .border_color(table_border_color),
        )
        .child(TableBoundsHook {
            table_pos: node_pos,
            layout: writer.prose_layout.clone(),
        })
        .child(top_bar);

    // ── Optional live editable header row (row 0) ──
    if show_header_editor {
        let mut hdr_box = div()
            .relative()
            .w_full()
            .border_t_1()
            .border_color(rgb(p.edge))
            .bg(p.accent_soft(if p.dark { 0.08 } else { 0.045 }))
            .flex()
            .flex_col()
            .child(TableRowBoundsProbe {
                table_pos: node_pos,
                row_idx: 0,
                layout: writer.prose_layout.clone(),
            })
            .child(
                div()
                    .w_full()
                    .px(px(12.))
                    .pt(px(6.))
                    .pb(px(3.))
                    .text_size(px(caption_size))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(p.accent))
                    .child("表头字段（修改即同步下方卡片标签）"),
            );

        let mut cpos = r0_start + 1;
        for c_idx in 0..col_count {
            let cell = header_row.child(c_idx).clone();
            let c_sz = cell.node_size();
            let cell_ctx = BlockCtx {
                in_table: true,
                in_table_header: true,
                show_empty_placeholder: false,
                ..bctx
            };
            let mut cell_content = div().w_full().flex().flex_col().gap(px(2.));
            let mut ipos = cpos + 1;
            for k in 0..cell.child_count() {
                let sub = cell.child(k).clone();
                let ssz = sub.node_size();
                cell_content = cell_content.child(render_block_node(
                    writer, &sub, ipos, cell_ctx, code_idx, task_idx, table_idx, cx,
                ));
                ipos += ssz;
            }
            let cell_selected = selected_cells.contains(&cpos);
            hdr_box = hdr_box.child(
                div()
                    .w_full()
                    .px(px(12.))
                    .py(px(5.))
                    .when(c_idx > 0, |d| d.border_t_1().border_color(hairline))
                    .when(cell_selected, |d| d.bg(p.selection_bg()))
                    .flex()
                    .items_start()
                    .gap(px(10.))
                    .child(
                        div()
                            .w(px(56.))
                            .flex_shrink_0()
                            .pt(px(1.))
                            .text_size(px(caption_size))
                            .text_color(rgb(p.muted))
                            .child(format!("列 {}", c_idx + 1)),
                    )
                    .child(div().flex_1().min_w_0().child(cell_content)),
            );
            cpos += c_sz;
        }
        container = container.child(hdr_box);
    }

    // ── Data rows (r_idx = 1..row_count) rendered as flat Header + divide-y key-value cards ──
    let mut rpos = r0_end;
    for r_idx in 1..row_count {
        let row = node.child(r_idx).clone();
        let r_sz = row.node_size();
        let is_last_row = r_idx + 1 == row_count;

        let mut row_card = div()
            .relative()
            .w_full()
            .border_t_1()
            .border_color(rgb(p.edge))
            .flex()
            .flex_col()
            .when(is_last_row, |d| d.rounded_b(px(8.)))
            .child(TableRowBoundsProbe {
                table_pos: node_pos,
                row_idx: r_idx,
                layout: writer.prose_layout.clone(),
            });

        let mut cpos = rpos + 1;
        for c_idx in 0..row.child_count() {
            let cell = row.child(c_idx).clone();
            let c_sz = cell.node_size();
            let is_primary = c_idx == 0;
            let cell_selected = selected_cells.contains(&cpos);

            let cell_ctx = BlockCtx {
                in_table: true,
                in_table_header: is_primary,
                show_empty_placeholder: false,
                ..bctx
            };
            let mut cell_content = div().w_full().min_w_0().flex().flex_col().gap(px(2.));
            let mut ipos = cpos + 1;
            for k in 0..cell.child_count() {
                let sub = cell.child(k).clone();
                let ssz = sub.node_size();
                cell_content = cell_content.child(render_block_node(
                    writer, &sub, ipos, cell_ctx, code_idx, task_idx, table_idx, cx,
                ));
                ipos += ssz;
            }

            if is_primary {
                // Card Header: column 0 primary identity + compact header/index caption
                let caption = format!("{header_0} · {r_idx}/{data_row_count}");
                row_card = row_card.child(
                    div()
                        .w_full()
                        .px(px(12.))
                        .py(px(7.))
                        .bg(if cell_selected {
                            p.selection_bg()
                        } else {
                            Hsla {
                                a: if p.dark { 0.45 } else { 0.58 },
                                ..rgb(p.rail).into()
                            }
                        })
                        .flex()
                        .items_start()
                        .justify_between()
                        .gap(px(10.))
                        .child(div().flex_1().min_w_0().child(cell_content))
                        .child(
                            div()
                                .flex_shrink_0()
                                .max_w(px(116.))
                                .pt(px(2.))
                                .truncate()
                                .text_size(px(caption_size))
                                .text_color(rgb(p.muted))
                                .child(caption),
                        ),
                );
            } else {
                // Card Body Field: 2-column key-value row or 1-column vertical stack
                let (label, layout_mode) = col_specs.get(c_idx).cloned().unwrap_or_else(|| {
                    let fallback = format!("列 {}", c_idx + 1);
                    let mode = field_layout_for_header(avail_col, &fallback);
                    (SharedString::from(fallback), mode)
                });
                let is_last_field = c_idx + 1 == row.child_count();

                let field_el = match layout_mode {
                    TableFieldLayout::TwoColumnKv => div()
                        .w_full()
                        .px(px(12.))
                        .py(px(6.))
                        .border_t_1()
                        .border_color(hairline)
                        .when(cell_selected, |d| d.bg(p.selection_bg()))
                        .when(is_last_row && is_last_field, |d| d.rounded_b(px(8.)))
                        .flex()
                        .items_start()
                        .gap(px(10.))
                        .child(
                            div()
                                .w(px(label_w))
                                .flex_shrink_0()
                                .pt(px(1.))
                                .text_size(px(label_size))
                                .line_height(relative(1.48))
                                .text_color(rgb(p.muted))
                                .child(label),
                        )
                        .child(div().flex_1().min_w_0().child(cell_content)),
                    TableFieldLayout::StackedSingleColumn => div()
                        .w_full()
                        .px(px(12.))
                        .py(px(6.))
                        .border_t_1()
                        .border_color(hairline)
                        .when(cell_selected, |d| d.bg(p.selection_bg()))
                        .when(is_last_row && is_last_field, |d| d.rounded_b(px(8.)))
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .w_full()
                                .text_size(px(caption_size))
                                .line_height(relative(1.4))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(p.muted))
                                .child(label),
                        )
                        .child(div().w_full().min_w_0().child(cell_content)),
                };
                row_card = row_card.child(field_el);
            }

            cpos += c_sz;
        }

        container = container.child(row_card);
        rpos += r_sz;
    }

    container.into_any_element()
}

/// Render a detached read-only Markdown table (e.g. inside a glossary term popover or
/// narrow preview bubble) as compact vertical stacked cards using the same pure layout rules.
pub(in crate::desktop) fn render_stacked_preview_table(
    node: &Node,
    avail_col: f32,
    p: Palette,
    prose_size: f32,
    mono: &SharedString,
    cx: &App,
) -> AnyElement {
    let row_count = node.child_count();
    let header_row = node.child(0);
    let col_count = header_row.child_count();
    let data_row_count = row_count.saturating_sub(1);
    let col_specs: Vec<(SharedString, TableFieldLayout)> = (0..col_count)
        .map(|c| {
            let label = normalize_header_label(&header_row.child(c).text_content(), c);
            let layout = field_layout_for_header(avail_col, &label);
            (SharedString::from(label), layout)
        })
        .collect();
    let header_0 = col_specs
        .first()
        .map(|(lbl, _)| lbl.as_ref())
        .unwrap_or("项目")
        .to_owned();

    let hairline = Hsla {
        a: if p.dark { 0.42 } else { 0.48 },
        ..rgb(p.edge).into()
    };
    let label_w = kv_label_column_width(avail_col);
    let cell_size = (prose_size - 0.5).max(11.5);
    let pv_label_size = (prose_size - 1.5).clamp(10.5, 13.0);
    let pv_caption_size = (prose_size - 2.5).clamp(10.0, 12.0);

    let mut box_el = div()
        .w_full()
        .my(px(4.))
        .rounded(px(8.))
        .border_1()
        .border_color(rgb(p.edge))
        .overflow_hidden()
        .flex()
        .flex_col();

    for r_idx in 1..row_count {
        let row = node.child(r_idx);
        let mut card = div()
            .w_full()
            .when(r_idx > 1, |d| d.border_t_1().border_color(rgb(p.edge)))
            .flex()
            .flex_col();

        for c_idx in 0..row.child_count() {
            let cell = row.child(c_idx);
            let is_primary = c_idx == 0;
            let content = render_preview_cell_content(cell, p, cell_size, is_primary, mono, cx);

            if is_primary {
                let caption = format!("{header_0} · {r_idx}/{data_row_count}");
                card = card.child(
                    div()
                        .w_full()
                        .px(px(10.))
                        .py(px(6.))
                        .bg(Hsla {
                            a: if p.dark { 0.50 } else { 0.68 },
                            ..rgb(p.rail).into()
                        })
                        .flex()
                        .items_start()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(cell_size))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(p.heading_ink()))
                                .child(content),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .max_w(px(96.))
                                .truncate()
                                .text_size(px(pv_caption_size))
                                .text_color(rgb(p.muted))
                                .child(caption),
                        ),
                );
            } else {
                let (label, layout_mode) = col_specs.get(c_idx).cloned().unwrap_or_else(|| {
                    let fallback = format!("列 {}", c_idx + 1);
                    let mode = field_layout_for_header(avail_col, &fallback);
                    (SharedString::from(fallback), mode)
                });
                let row_el = match layout_mode {
                    TableFieldLayout::TwoColumnKv => div()
                        .w_full()
                        .px(px(10.))
                        .py(px(5.))
                        .border_t_1()
                        .border_color(hairline)
                        .flex()
                        .items_start()
                        .gap(px(8.))
                        .child(
                            div()
                                .w(px(label_w))
                                .flex_shrink_0()
                                .text_size(px(pv_label_size))
                                .line_height(relative(1.45))
                                .text_color(rgb(p.muted))
                                .child(label),
                        )
                        .child(div().flex_1().min_w_0().child(content)),
                    TableFieldLayout::StackedSingleColumn => div()
                        .w_full()
                        .px(px(10.))
                        .py(px(5.))
                        .border_t_1()
                        .border_color(hairline)
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .w_full()
                                .text_size(px(pv_caption_size))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(p.muted))
                                .child(label),
                        )
                        .child(div().w_full().min_w_0().child(content)),
                };
                card = card.child(row_el);
            }
        }
        box_el = box_el.child(card);
    }

    box_el.into_any_element()
}
