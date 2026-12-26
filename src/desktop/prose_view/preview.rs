//! Detached read-only Markdown AST preview renderer and table column share estimator.

use super::inline::{
    collect_inline_spans, detect_callout, split_wrappable_prose, trim_leading_spans,
};
use crate::desktop::assets::icon;
use crate::desktop::theme::Palette;
use crate::rich_editor::model::Node;
use gpui_kit::{
    component::{ActiveTheme, Sizable},
    prelude::*,
    *,
};
use serde_json::Value;

/// Reusable detached native Markdown AST renderer for live Inline AI diff previews
/// and M4 AI Companion Chat bubbles (completely isolated from `ProseLayout`).
/// Estimate the longest single-line visual width (in CJK-em units) of a table cell.
fn table_cell_visual_units(text: &str) -> f32 {
    text.split('\n')
        .map(|line| {
            line.trim()
                .chars()
                .map(|c| if c.is_ascii() { 0.58 } else { 1.0 })
                .sum::<f32>()
        })
        .fold(0.0_f32, f32::max)
}

/// Compute normalized column width shares (summing to `1.0`) from actual cell content.
///
/// Short columns stay compact (with a readable floor) while long prose/description
/// columns receive proportionally more width, without storing any layout metadata in
/// the underlying plain-text Markdown file. Empty tables remain evenly distributed.
pub(super) fn compute_table_col_shares(table: &Node) -> Vec<f32> {
    let mut col_max: Vec<f32> = Vec::new();
    for r in 0..table.child_count() {
        let row = table.child(r);
        let mut col_cursor = 0usize;
        for c in 0..row.child_count() {
            let cell = row.child(c);
            let colspan = cell
                .attrs()
                .get("colspan")
                .and_then(Value::as_u64)
                .unwrap_or(1)
                .max(1) as usize;
            let needed = col_cursor + colspan;
            if col_max.len() < needed {
                col_max.resize(needed, 0.0);
            }
            let units = table_cell_visual_units(&cell.text_content());
            if colspan == 1 {
                col_max[col_cursor] = col_max[col_cursor].max(units);
            } else {
                let per_col = units / (colspan as f32);
                for slot in &mut col_max[col_cursor..needed] {
                    *slot = slot.max(per_col);
                }
            }
            col_cursor = needed;
        }
    }
    if col_max.is_empty() {
        return Vec::new();
    }
    const MIN_WEIGHT: f32 = 4.5;
    const LINEAR_KNEE: f32 = 14.0;
    const MAX_RAW_UNITS: f32 = 48.0;
    let weights: Vec<f32> = col_max
        .into_iter()
        .map(|raw| {
            let capped = raw.min(MAX_RAW_UNITS);
            let shaped = if capped <= LINEAR_KNEE {
                capped
            } else {
                LINEAR_KNEE + (capped - LINEAR_KNEE).powf(0.78)
            };
            shaped.max(MIN_WEIGHT)
        })
        .collect();
    let total: f32 = weights.iter().sum();
    if total <= 0.0 {
        let eq = 1.0 / (weights.len() as f32);
        vec![eq; weights.len()]
    } else {
        weights.into_iter().map(|w| w / total).collect()
    }
}

pub(in crate::desktop) fn render_markdown_preview_blocks(
    doc: &Node,
    p: Palette,
    prose_size: f32,
    lh_ratio: f32,
    cx: &App,
) -> AnyElement {
    render_markdown_preview_blocks_in_width(doc, p, prose_size, lh_ratio, None, cx)
}

pub(in crate::desktop) fn render_markdown_preview_blocks_in_width(
    doc: &Node,
    p: Palette,
    prose_size: f32,
    lh_ratio: f32,
    max_width_hint: Option<f32>,
    cx: &App,
) -> AnyElement {
    let mono = cx.theme().mono_font_family.clone();
    let mut col = div().w_full().flex().flex_col().gap(px(8.));
    for i in 0..doc.child_count() {
        col = col.child(render_preview_node(
            doc.child(i),
            p,
            prose_size,
            lh_ratio,
            &mono,
            0,
            max_width_hint,
            cx,
        ));
    }
    col.into_any_element()
}

pub(in crate::desktop) fn render_preview_cell_content(
    cell: &Node,
    p: Palette,
    cell_size: f32,
    is_hdr: bool,
    mono: &SharedString,
    cx: &App,
) -> AnyElement {
    let mut col = div().w_full().min_w_0().flex().flex_col().gap(px(2.));
    if cell.child_count() > 0 {
        for k in 0..cell.child_count() {
            let child = cell.child(k);
            let (ctext, cspans) = collect_inline_spans(child);
            if cspans.iter().any(|sp| sp.math || sp.code) {
                col = col.child(render_preview_rich_inline_flow(
                    &ctext, &cspans, p, cell_size, 1.5, mono, cx,
                ));
            } else {
                col = col.child(render_preview_inline_text(child, 0, p, is_hdr));
            }
        }
    } else {
        col = col.child(cell.text_content());
    }
    col.into_any_element()
}

/// Render a paragraph containing inline `$...$` LaTeX math or inline `` `code` `` chips
/// as a smoothly wrapping native flow (true 2D LaTeX + monospace rounded code chips).
fn render_preview_rich_inline_flow(
    text: &str,
    spans: &[super::text_element::StyledSpan],
    p: Palette,
    prose_size: f32,
    lh_ratio: f32,
    mono: &SharedString,
    cx: &App,
) -> AnyElement {
    let mut lines: Vec<Vec<AnyElement>> = vec![Vec::new()];
    let mut off = 0usize;
    let mut i = 0usize;
    let base_ink: Hsla = rgb(p.prose_ink()).into();

    while i < spans.len() {
        let sp = &spans[i];
        if sp.math {
            let math_start = off;
            while i < spans.len() && spans[i].math {
                off = (off + spans[i].len).min(text.len());
                i += 1;
            }
            let raw_math = &text[math_start..off];
            let ink = sp.color_override.map(|c| rgb(c).into()).unwrap_or(base_ink);
            if let Some(cur) = lines.last_mut() {
                let mut h = std::collections::hash_map::DefaultHasher::new();
                std::hash::Hash::hash(raw_math, &mut h);
                std::hash::Hash::hash(&math_start, &mut h);
                let scroll_id = std::hash::Hasher::finish(&h) as usize;
                cur.push(crate::desktop::math_preview::render_inline_math(
                    scroll_id, raw_math, prose_size, ink, cx,
                ));
            }
            continue;
        }

        let end = (off + sp.len).min(text.len());
        let slice = &text[off..end];
        off = end;
        i += 1;

        for (li, part) in slice.split('\n').enumerate() {
            if li > 0 {
                lines.push(Vec::new());
            }
            if part.is_empty() {
                continue;
            }
            let fg: Hsla = if let Some(c) = sp.color_override {
                rgb(c).into()
            } else if sp.link {
                rgb(p.accent).into()
            } else if sp.bold || sp.code {
                rgb(p.heading_ink()).into()
            } else {
                base_ink
            };

            if sp.code {
                // Keep short inline code chips atomic; allow very long code spans to wrap safely
                let mut code_border: Hsla = rgb(p.edge).into();
                code_border.a = if p.dark { 0.55 } else { 0.72 };
                let is_short = part.chars().count() <= 24;
                if let Some(cur) = lines.last_mut() {
                    cur.push(
                        div()
                            .when(is_short, |d| d.flex_shrink_0())
                            .when(!is_short, |d| d.min_w_0())
                            .max_w_full()
                            .mx(px(1.5))
                            .px(px(5.))
                            .py(px(0.5))
                            .rounded(px(4.))
                            .bg(p.code_bg(false))
                            .border_1()
                            .border_color(code_border)
                            .font_family(mono.clone())
                            .text_size(px((prose_size * 0.88).max(11.)))
                            .line_height(relative(1.42))
                            .text_color(fg)
                            .child(part.to_owned())
                            .into_any_element(),
                    );
                }
                continue;
            }

            for tok in split_wrappable_prose(part) {
                let mut el = div()
                    .flex_shrink_0()
                    .text_size(px(prose_size))
                    .line_height(relative(lh_ratio))
                    .text_color(fg)
                    .when(sp.bold, |d| d.font_weight(FontWeight::BOLD))
                    .when(sp.italic, |d| d.italic())
                    .when(sp.underline || sp.link, |d| d.underline())
                    .when(sp.strike, |d| d.line_through());
                if sp.highlight {
                    el = el.px(px(2.)).rounded(px(3.)).bg(p.highlight_bg(false));
                } else if let Some(bg) = sp.bg_override {
                    el = el.px(px(2.)).rounded(px(3.)).bg(Hsla {
                        a: if p.dark { 0.42 } else { 0.72 },
                        ..rgb(bg).into()
                    });
                }
                if let Some(cur) = lines.last_mut() {
                    cur.push(el.child(tok.to_owned()).into_any_element());
                }
            }
        }
    }

    let mut col = div().w_full().flex().flex_col().gap(px(2.));
    for line in lines {
        col = col.child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .children(line),
        );
    }
    col.into_any_element()
}

/// Render inline rich text (`bold`, `italic`, `code`, `strike`, `underline`, `link`,
/// `highlight`, `math`, custom text/bg colors) from a ProseMirror textblock using the
/// exact same [`collect_inline_spans`] + [`Palette`] tokens as the main editor.
fn render_preview_inline_text(
    node: &Node,
    skip_bytes: usize,
    p: Palette,
    is_heading: bool,
) -> StyledText {
    let (mut text, mut spans) = collect_inline_spans(node);
    if skip_bytes > 0 {
        trim_leading_spans(&mut text, &mut spans, skip_bytes);
    }
    let mut highlights: Vec<(std::ops::Range<usize>, HighlightStyle)> = Vec::new();
    let mut cursor = 0usize;
    for sp in spans {
        let end = (cursor + sp.len).min(text.len());
        if end > cursor {
            let mut hs = HighlightStyle::default();
            let mut any = false;
            if sp.bold {
                hs.font_weight = Some(FontWeight::BOLD);
                any = true;
            }
            if sp.italic {
                hs.font_style = Some(FontStyle::Italic);
                any = true;
            }
            if sp.strike {
                hs.strikethrough = Some(StrikethroughStyle {
                    thickness: px(1.),
                    color: None,
                });
                any = true;
            }
            if sp.underline || sp.link {
                hs.underline = Some(UnderlineStyle {
                    thickness: px(1.),
                    color: None,
                    wavy: false,
                });
                any = true;
            }
            if sp.link {
                hs.color = Some(rgb(p.accent).into());
                any = true;
            }
            if sp.code {
                hs.background_color = Some(p.code_bg(false));
                if !is_heading {
                    hs.color = Some(rgb(p.ink).into());
                }
                any = true;
            }
            if sp.math {
                hs.background_color = Some(p.accent_soft(if p.dark { 0.16 } else { 0.09 }));
                hs.color = Some(rgb(p.accent).into());
                any = true;
            }
            if sp.highlight {
                hs.background_color = Some(p.highlight_bg(false));
                any = true;
            }
            if let Some(hex) = sp.color_override {
                hs.color = Some(rgb(hex).into());
                any = true;
            }
            if let Some(hex) = sp.bg_override {
                hs.background_color = Some(Hsla {
                    a: if p.dark { 0.42 } else { 0.72 },
                    ..rgb(hex).into()
                });
                any = true;
            }
            if any {
                highlights.push((cursor..end, hs));
            }
        }
        cursor = end;
    }
    StyledText::new(text).with_highlights(highlights)
}

#[allow(clippy::too_many_arguments)]
fn render_preview_node(
    node: &Node,
    p: Palette,
    prose_size: f32,
    lh_ratio: f32,
    mono: &SharedString,
    skip_prefix_bytes: usize,
    max_width_hint: Option<f32>,
    cx: &App,
) -> AnyElement {
    match node.ty().name() {
        "heading" => {
            let level = node
                .attrs()
                .get("level")
                .and_then(Value::as_u64)
                .unwrap_or(2) as u8;
            let (scale, weight, top_pad) = match level {
                1 => (1.60, FontWeight::BOLD, 6.),
                2 => (1.32, FontWeight::BOLD, 10.),
                3 => (1.15, FontWeight::SEMIBOLD, 8.),
                _ => (1.02, FontWeight::SEMIBOLD, 4.),
            };
            div()
                .w_full()
                .pt(px(top_pad))
                .text_size(px(prose_size * scale))
                .font_weight(weight)
                .line_height(relative(1.32))
                .text_color(rgb(p.heading_ink()))
                .child(render_preview_inline_text(node, skip_prefix_bytes, p, true))
                .into_any_element()
        }
        "codeBlock" => {
            let lang = node
                .attrs()
                .get("language")
                .and_then(Value::as_str)
                .unwrap_or("");
            let code_text = node.text_content();
            let code_el: AnyElement = if !lang.is_empty() && !code_text.is_empty() {
                thread_local! {
                    static PREVIEW_CODE_HL: crate::desktop::highlight::Highlights =
                        crate::desktop::highlight::Highlights::default();
                }
                let mut h = std::collections::hash_map::DefaultHasher::new();
                std::hash::Hash::hash(lang, &mut h);
                std::hash::Hash::hash(&code_text, &mut h);
                let key = std::hash::Hasher::finish(&h) as usize;
                let tokens =
                    PREVIEW_CODE_HL.with(|cache| cache.tokens(key, lang, &code_text, p.dark));
                if let Some(tokens) = tokens {
                    let highlights: Vec<(std::ops::Range<usize>, HighlightStyle)> = tokens
                        .iter()
                        .filter(|t| t.range.end <= code_text.len() && t.range.start < t.range.end)
                        .map(|t| {
                            (
                                t.range.clone(),
                                HighlightStyle {
                                    color: Some(rgb(t.rgb).into()),
                                    font_weight: t.bold.then_some(FontWeight::BOLD),
                                    font_style: t.italic.then_some(FontStyle::Italic),
                                    ..Default::default()
                                },
                            )
                        })
                        .collect();
                    StyledText::new(code_text)
                        .with_highlights(highlights)
                        .into_any_element()
                } else {
                    code_text.into_any_element()
                }
            } else {
                code_text.into_any_element()
            };
            div()
                .w_full()
                .rounded(px(8.))
                .bg(rgb(p.rail))
                .border_1()
                .border_color(Hsla {
                    a: 0.72,
                    ..rgb(p.edge).into()
                })
                .px(px(12.))
                .py(px(10.))
                .flex()
                .flex_col()
                .gap(px(4.))
                .when(!lang.is_empty(), |d| {
                    d.child(
                        div()
                            .text_size(px(11.))
                            .font_family(mono.clone())
                            .text_color(rgb(p.muted))
                            .child(lang.to_owned()),
                    )
                })
                .child(
                    div()
                        .text_size(px((prose_size * 0.87).clamp(11.5, 14.5)))
                        .font_family(mono.clone())
                        .line_height(relative(1.55))
                        .text_color(rgb(p.ink))
                        .child(code_el),
                )
                .into_any_element()
        }
        "blockquote" => {
            let callout = detect_callout(node, p);
            let mut inner = div().w_full().flex().flex_col().gap(px(4.));
            for i in 0..node.child_count() {
                let child = node.child(i);
                if i == 0
                    && let Some((_, _, prefix_len)) = callout
                {
                    if node.child_count() > 1 && prefix_len >= child.text_content().len() {
                        continue;
                    }
                    inner = inner.child(render_preview_node(
                        child,
                        p,
                        prose_size,
                        lh_ratio,
                        mono,
                        prefix_len,
                        max_width_hint,
                        cx,
                    ));
                    continue;
                }
                inner = inner.child(render_preview_node(
                    child,
                    p,
                    prose_size,
                    lh_ratio,
                    mono,
                    0,
                    max_width_hint,
                    cx,
                ));
            }
            if let Some((label, color_hex, _)) = callout {
                div()
                    .w_full()
                    .my(px(4.))
                    .px(px(14.))
                    .py(px(10.))
                    .rounded(px(8.))
                    .bg(Hsla {
                        a: if p.dark { 0.12 } else { 0.06 },
                        ..rgb(color_hex).into()
                    })
                    .border_1()
                    .border_color(Hsla {
                        a: 0.24,
                        ..rgb(color_hex).into()
                    })
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::NORMAL)
                            .text_color(rgb(color_hex))
                            .child(label),
                    )
                    .child(inner)
                    .into_any_element()
            } else {
                div()
                    .w_full()
                    .my(px(2.))
                    .pl(px(12.))
                    .py(px(2.))
                    .border_l_2()
                    .border_color(rgb(p.edge))
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(inner)
                    .into_any_element()
            }
        }
        "bulletList" | "orderedList" | "taskList" => {
            let ordered = node.ty().name() == "orderedList";
            let is_task = node.ty().name() == "taskList";
            let start = node
                .attrs()
                .get("start")
                .and_then(Value::as_u64)
                .unwrap_or(1);
            let mut list = div().w_full().flex().flex_col().gap(px(4.));
            for i in 0..node.child_count() {
                let item = node.child(i);
                let checked = is_task
                    && item
                        .attrs()
                        .get("checked")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                let marker_el: AnyElement = if is_task {
                    let on_accent = if p.dark { 0x111111 } else { 0xffffff };
                    div()
                        .mt(px((prose_size * lh_ratio - 15.) * 0.5))
                        .size(px(15.))
                        .flex_shrink_0()
                        .rounded(px(4.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(checked, |d| {
                            d.bg(rgb(p.accent))
                                .text_color(rgb(on_accent))
                                .child(icon("check").with_size(px(10.5)))
                        })
                        .when(!checked, |d| {
                            d.border_1().border_color(Hsla {
                                a: 0.72,
                                ..rgb(p.muted).into()
                            })
                        })
                        .into_any_element()
                } else if ordered {
                    div()
                        .flex_shrink_0()
                        .min_w(px(16.))
                        .text_size(px(prose_size))
                        .line_height(relative(lh_ratio))
                        .text_color(rgb(p.muted))
                        .child(format!("{}.", start + i as u64))
                        .into_any_element()
                } else {
                    div()
                        .flex_shrink_0()
                        .pl(px(4.))
                        .text_size(px(prose_size))
                        .line_height(relative(lh_ratio))
                        .text_color(rgb(p.muted))
                        .child("•")
                        .into_any_element()
                };
                let mut body = div().flex_1().min_w_0().flex().flex_col().gap(px(3.));
                for j in 0..item.child_count() {
                    body = body.child(render_preview_node(
                        item.child(j),
                        p,
                        prose_size,
                        lh_ratio,
                        mono,
                        0,
                        max_width_hint,
                        cx,
                    ));
                }
                list = list.child(
                    div()
                        .w_full()
                        .flex()
                        .items_start()
                        .gap(px(8.))
                        .child(marker_el)
                        .child(body),
                );
            }
            list.into_any_element()
        }
        "table" => {
            if let Some(avail_w) = max_width_hint {
                let row_count = node.child_count();
                let header_cols = if row_count > 0 {
                    node.child(0).child_count()
                } else {
                    0
                };
                let mut irregular = header_cols == 0;
                for r in 0..row_count {
                    let row = node.child(r);
                    if row.child_count() != header_cols {
                        irregular = true;
                        break;
                    }
                    for c in 0..row.child_count() {
                        let attrs = row.child(c).attrs();
                        if attrs.get("colspan").and_then(Value::as_u64).unwrap_or(1) > 1
                            || attrs.get("rowspan").and_then(Value::as_u64).unwrap_or(1) > 1
                        {
                            irregular = true;
                            break;
                        }
                    }
                }
                if markverse_ext_knowledge::responsive_table::should_stack_table(
                    avail_w,
                    header_cols,
                    row_count,
                    irregular,
                ) {
                    return crate::desktop::ext::responsive_table::render_stacked_preview_table(
                        node, avail_w, p, prose_size, mono, cx,
                    );
                }
            }
            let col_shares = compute_table_col_shares(node);
            let mut table = div()
                .w_full()
                .my(px(4.))
                .rounded(px(8.))
                .border_1()
                .border_color(rgb(p.edge))
                .overflow_hidden()
                .flex()
                .flex_col();
            for r in 0..node.child_count() {
                let row = node.child(r);
                let is_hdr = r == 0;
                let mut row_el = div()
                    .w_full()
                    .flex()
                    .when(is_hdr, |d| d.bg(rgb(p.rail)))
                    .when(r > 0, |d| d.border_t_1().border_color(rgb(p.edge)));
                let col_count = row.child_count();
                let mut col_cursor = 0usize;
                for c_idx in 0..col_count {
                    let cell = row.child(c_idx);
                    let colspan = cell
                        .attrs()
                        .get("colspan")
                        .and_then(Value::as_u64)
                        .unwrap_or(1)
                        .max(1) as usize;
                    let share: f32 = if !col_shares.is_empty() {
                        let end = (col_cursor + colspan).min(col_shares.len());
                        col_shares[col_cursor.min(end)..end].iter().sum()
                    } else {
                        1.0 / (col_count.max(1) as f32)
                    };
                    col_cursor += colspan;
                    let mut cell_body = div()
                        .w(relative(share))
                        .flex_shrink_0()
                        .min_w_0()
                        .px(px(10.))
                        .py(px(7.))
                        .when(c_idx > 0, |d| d.border_l_1().border_color(rgb(p.edge)))
                        .text_size(px((prose_size - 1.).max(12.)))
                        .line_height(relative(1.5))
                        .when(is_hdr, |d| d.font_weight(FontWeight::SEMIBOLD))
                        .text_color(rgb(p.ink))
                        .flex()
                        .flex_col()
                        .gap(px(2.));
                    let cell_size = (prose_size - 1.).max(11.5);
                    cell_body = cell_body.child(render_preview_cell_content(
                        cell, p, cell_size, is_hdr, mono, cx,
                    ));
                    row_el = row_el.child(cell_body);
                }
                table = table.child(row_el);
            }
            table.into_any_element()
        }
        "rawBlock"
            if node
                .attrs()
                .get("kind")
                .and_then(Value::as_str)
                .is_some_and(|k| k == "math") =>
        {
            let raw = node.text_content();
            let mut h = std::collections::hash_map::DefaultHasher::new();
            std::hash::Hash::hash(&raw, &mut h);
            let id = std::hash::Hasher::finish(&h) as usize;
            crate::desktop::math_preview::render_math_block_detached(id, &raw, prose_size, p, cx)
        }
        "horizontalRule" => div()
            .w_full()
            .h(px(1.))
            .my(px(6.))
            .bg(rgb(p.edge))
            .into_any_element(),
        _ => {
            let (mut text, mut spans) = collect_inline_spans(node);
            if skip_prefix_bytes > 0 {
                trim_leading_spans(&mut text, &mut spans, skip_prefix_bytes);
            }
            let needs_rich_flow = spans.iter().any(|sp| sp.math || sp.code);
            if needs_rich_flow {
                render_preview_rich_inline_flow(&text, &spans, p, prose_size, lh_ratio, mono, cx)
            } else {
                div()
                    .w_full()
                    .text_size(px(prose_size))
                    .line_height(relative(lh_ratio))
                    .text_color(rgb(p.prose_ink()))
                    .child(render_preview_inline_text(
                        node,
                        skip_prefix_bytes,
                        p,
                        false,
                    ))
                    .into_any_element()
            }
        }
    }
}
