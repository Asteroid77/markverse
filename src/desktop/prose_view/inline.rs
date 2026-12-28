//! Inline span extraction, inline/block math rendering, syntax-highlighted code spans, and callouts.

use super::text_element::{StyledSpan, TextBlockElement};
use crate::desktop::assets::icon;
use crate::desktop::theme::Palette;
use crate::desktop::writer::{Changed, Writer};
use crate::rich_editor::model::Node;
use gpui_kit::{
    component::{
        ActiveTheme, Sizable,
        button::{Button, ButtonVariants},
    },
    prelude::*,
    *,
};
use serde_json::Value;

/// Flatten a ProseMirror textblock node's inline children into plain UTF-8 text
/// and matching `StyledSpan`s (handling hardBreak as `\n`).
pub(super) fn collect_inline_spans(node: &Node) -> (String, Vec<StyledSpan>) {
    collect_inline_spans_with_glossary(node, None, false)
}

/// Flatten inline children with optional glossary resolution for explicit `[term](term:...)`
/// links and optional auto-highlighting of unmarked glossary terms.
pub(super) fn collect_inline_spans_with_glossary(
    node: &Node,
    glossary: Option<&markverse_ext_knowledge::glossary::GlossaryIndex>,
    auto_highlight: bool,
) -> (String, Vec<StyledSpan>) {
    let mut text = String::new();
    let mut spans = Vec::new();
    for i in 0..node.child_count() {
        let child = node.child(i);
        if child.is_text() {
            let s = child.text().unwrap_or("");
            if s.is_empty() {
                continue;
            }
            text.push_str(s);
            let mut sp = StyledSpan {
                len: s.len(),
                bold: false,
                italic: false,
                strike: false,
                underline: false,
                code: false,
                math: false,
                math_delim: false,
                syntax_delim: false,
                kbd: false,
                kbd_delim: false,
                highlight: false,
                link: false,
                term: None,
                color_override: None,
                bg_override: None,
            };
            let mut link_href: Option<&str> = None;
            for mark in child.marks() {
                match mark.ty().name() {
                    "bold" | "strong" => sp.bold = true,
                    "italic" | "em" => sp.italic = true,
                    "strike" => sp.strike = true,
                    "underline" => sp.underline = true,
                    "code" => sp.code = true,
                    "highlight" => sp.highlight = true,
                    "link" => {
                        sp.link = true;
                        link_href = mark.attrs().get("href").and_then(Value::as_str);
                    }
                    "raw" if mark.attrs().get("kind").and_then(Value::as_str) == Some("math") => {
                        sp.math = true;
                    }
                    "textStyle" => {
                        if let Some(hex) = mark
                            .attrs()
                            .get("color")
                            .and_then(Value::as_str)
                            .and_then(parse_hex_rgb)
                        {
                            sp.color_override = Some(hex);
                        }
                        if let Some(hex) = mark
                            .attrs()
                            .get("backgroundColor")
                            .and_then(Value::as_str)
                            .and_then(parse_hex_rgb)
                        {
                            sp.bg_override = Some(hex);
                        }
                    }
                    _ => {}
                }
            }
            if let Some(href) = link_href
                && markverse_ext_knowledge::glossary::parse_term_href(href).is_some()
            {
                let resolved = glossary
                    .map(|idx| idx.is_explicit_resolved(s, href))
                    .unwrap_or_else(|| {
                        markverse_ext_knowledge::glossary::GlossaryIndex::default()
                            .is_explicit_resolved(s, href)
                    });
                sp.term = Some(if resolved {
                    crate::desktop::ext::TermSpanKind::ExplicitResolved
                } else {
                    crate::desktop::ext::TermSpanKind::ExplicitUnresolved
                });
                sp.link = false;
            }
            if sp.math && s.starts_with('$') && s.ends_with('$') && s.len() >= 3 {
                let delim_len = if s.starts_with("$$") && s.ends_with("$$") && s.len() >= 5 {
                    2
                } else {
                    1
                };
                let mut open = sp.clone();
                open.len = delim_len;
                open.math_delim = true;
                let mut body = sp.clone();
                body.len = s.len() - delim_len * 2;
                let mut close = sp;
                close.len = delim_len;
                close.math_delim = true;
                spans.push(open);
                spans.push(body);
                spans.push(close);
            } else if !sp.math && !sp.code && !sp.link && sp.term.is_none() {
                push_spans_with_inline_math_and_glossary(
                    s,
                    sp,
                    glossary,
                    auto_highlight,
                    &mut spans,
                );
            } else {
                spans.push(sp);
            }
        } else if child.ty().name() == "hardBreak" {
            text.push('\n');
            spans.push(StyledSpan {
                len: 1,
                bold: false,
                italic: false,
                strike: false,
                underline: false,
                code: false,
                math: false,
                math_delim: false,
                syntax_delim: false,
                kbd: false,
                kbd_delim: false,
                highlight: false,
                link: false,
                term: None,
                color_override: None,
                bg_override: None,
            });
        }
    }
    apply_inline_kbd_spans(&text, &mut spans);
    (text, spans)
}

/// Detect paired `<kbd>...</kbd>` tags across flattened inline spans (skipping code/math)
/// so keyboard shortcuts render as crisp keycap pills in unfocused prose and table cells
/// without mutating a single byte of the underlying Markdown.
fn apply_inline_kbd_spans(text: &str, spans: &mut Vec<StyledSpan>) {
    if !text.contains('<') {
        return;
    }
    let lower = text.to_ascii_lowercase();
    if !lower.contains("<kbd>") || !lower.contains("</kbd>") {
        return;
    }

    // Build byte-offset ranges of existing spans to respect `code`/`math` boundaries.
    let mut ranges: Vec<(usize, usize, StyledSpan)> = Vec::with_capacity(spans.len());
    let mut off = 0usize;
    for sp in spans.iter() {
        let end = (off + sp.len).min(text.len());
        ranges.push((off, end, sp.clone()));
        off = end;
    }

    let is_protected = |byte_pos: usize| -> bool {
        ranges
            .iter()
            .find(|(s, e, _)| byte_pos >= *s && byte_pos < *e)
            .is_some_and(|(_, _, sp)| sp.code || sp.math)
    };

    // Find valid non-overlapping `<kbd>...</kbd>` byte ranges.
    let mut kbd_ranges: Vec<(usize, usize, usize, usize)> = Vec::new();
    let mut search = 0usize;
    while let Some(rel_open) = lower[search..].find("<kbd>") {
        let open_start = search + rel_open;
        let open_end = open_start + 5;
        if is_protected(open_start) {
            search = open_end;
            continue;
        }
        let Some(rel_close) = lower[open_end..].find("</kbd>") else {
            break;
        };
        let close_start = open_end + rel_close;
        let close_end = close_start + 6;
        let inner = &text[open_end..close_start];
        if !inner.trim().is_empty()
            && !inner.contains('\n')
            && !lower[open_end..close_start].contains("<kbd>")
        {
            kbd_ranges.push((open_start, open_end, close_start, close_end));
            search = close_end;
        } else {
            search = open_end;
        }
    }
    if kbd_ranges.is_empty() {
        return;
    }

    // Collect all cut boundaries (original span boundaries + kbd open/close boundaries).
    let mut cuts: Vec<usize> = Vec::with_capacity(ranges.len() * 2 + kbd_ranges.len() * 4);
    for (s, e, _) in &ranges {
        cuts.push(*s);
        cuts.push(*e);
    }
    for &(os, oe, cs, ce) in &kbd_ranges {
        cuts.push(os);
        cuts.push(oe);
        cuts.push(cs);
        cuts.push(ce);
    }
    cuts.sort_unstable();
    cuts.dedup();

    let mut out: Vec<StyledSpan> = Vec::with_capacity(cuts.len());
    for pair in cuts.windows(2) {
        let seg_s = pair[0];
        let seg_e = pair[1];
        if seg_s >= seg_e {
            continue;
        }
        let Some((_, _, base)) = ranges.iter().find(|(s, e, _)| seg_s >= *s && seg_e <= *e) else {
            continue;
        };
        let mut sp = base.clone();
        sp.len = seg_e - seg_s;
        for &(os, oe, cs, ce) in &kbd_ranges {
            if (seg_s >= os && seg_e <= oe) || (seg_s >= cs && seg_e <= ce) {
                sp.kbd = true;
                sp.kbd_delim = true;
                break;
            } else if seg_s >= oe && seg_e <= cs {
                sp.kbd = true;
                sp.kbd_delim = false;
                break;
            }
        }
        out.push(sp);
    }
    *spans = out;
}

/// Map a ProseMirror offset relative to `node`'s content start into a UTF-8 byte offset
/// inside the flattened `text` produced by `collect_inline_spans_with_glossary` (handling
/// non-text inline atoms such as inline images and optional trimmed leading prefix bytes).
fn pm_offset_to_rendered_byte(
    node: &Node,
    text: &str,
    hide_prefix_bytes: usize,
    rel_pm: usize,
) -> usize {
    if hide_prefix_bytes == 0 && node.content().size() == crate::rich_editor::model::utf16_len(text)
    {
        return super::layout::u16_to_byte(text, rel_pm).min(text.len());
    }
    let mut pm_off = 0usize;
    let mut raw_byte = 0usize;
    for i in 0..node.child_count() {
        let child = node.child(i);
        let sz = child.node_size();
        if let Some(s) = child.text() {
            if rel_pm <= pm_off + sz {
                let inside_u16 = rel_pm.saturating_sub(pm_off);
                let b = raw_byte + super::layout::u16_to_byte(s, inside_u16);
                return b.saturating_sub(hide_prefix_bytes).min(text.len());
            }
            raw_byte += s.len();
        } else if child.ty().name() == "hardBreak" {
            if rel_pm <= pm_off {
                return raw_byte.saturating_sub(hide_prefix_bytes).min(text.len());
            }
            raw_byte += 1;
            if rel_pm <= pm_off + sz {
                return raw_byte.saturating_sub(hide_prefix_bytes).min(text.len());
            }
        } else if rel_pm <= pm_off + sz {
            return raw_byte.saturating_sub(hide_prefix_bytes).min(text.len());
        }
        pm_off += sz;
    }
    raw_byte.saturating_sub(hide_prefix_bytes).min(text.len())
}

/// Overlay subtle syntax-delimiter and inner-body hints onto `spans` when an
/// active Typora-style inline source reveal intersects this textblock.
pub(super) fn apply_inline_reveal_spans(
    node: &Node,
    text: &str,
    spans: &mut Vec<StyledSpan>,
    raw_content_start: usize,
    hide_prefix_bytes: usize,
    reveal: &crate::prose_engine::InlineRevealHighlight,
) {
    let raw_content_end = raw_content_start + node.content().size();
    if reveal.range.end <= raw_content_start
        || reveal.range.start >= raw_content_end
        || text.is_empty()
    {
        return;
    }
    let to_byte = |doc_pos: usize| -> usize {
        let rel_pm = doc_pos.clamp(raw_content_start, raw_content_end) - raw_content_start;
        pm_offset_to_rendered_byte(node, text, hide_prefix_bytes, rel_pm)
    };
    let rev_s = to_byte(reveal.range.start);
    let rev_e = to_byte(reveal.range.end);
    if rev_s >= rev_e {
        return;
    }
    let body_bytes = reveal
        .body_range
        .as_ref()
        .map(|r| (to_byte(r.start), to_byte(r.end)))
        .filter(|(s, e)| s < e);
    let delim_bytes: Vec<(usize, usize)> = reveal
        .delims
        .iter()
        .map(|r| (to_byte(r.start), to_byte(r.end)))
        .filter(|(s, e)| s < e)
        .collect();

    let mut ranges: Vec<(usize, usize, StyledSpan)> = Vec::with_capacity(spans.len());
    let mut off = 0usize;
    for sp in spans.iter() {
        let end = (off + sp.len).min(text.len());
        ranges.push((off, end, sp.clone()));
        off = end;
    }

    let mut cuts: Vec<usize> = Vec::with_capacity(ranges.len() * 2 + delim_bytes.len() * 2 + 4);
    for (s, e, _) in &ranges {
        cuts.push(*s);
        cuts.push(*e);
    }
    cuts.push(rev_s);
    cuts.push(rev_e);
    if let Some((bs, be)) = body_bytes {
        cuts.push(bs);
        cuts.push(be);
    }
    for &(ds, de) in &delim_bytes {
        cuts.push(ds);
        cuts.push(de);
    }
    cuts.sort_unstable();
    cuts.dedup();

    let hint = reveal.body_hint;
    let mut out: Vec<StyledSpan> = Vec::with_capacity(cuts.len());
    for pair in cuts.windows(2) {
        let seg_s = pair[0];
        let seg_e = pair[1];
        if seg_s >= seg_e {
            continue;
        }
        let Some((_, _, base)) = ranges.iter().find(|(s, e, _)| seg_s >= *s && seg_e <= *e) else {
            continue;
        };
        let mut sp = base.clone();
        sp.len = seg_e - seg_s;
        if seg_s >= rev_s && seg_e <= rev_e {
            sp.term = None;
            let is_delim = delim_bytes
                .iter()
                .any(|&(ds, de)| seg_s >= ds && seg_e <= de);
            if is_delim {
                sp.syntax_delim = true;
                sp.bold = false;
                sp.italic = false;
                sp.strike = false;
                sp.underline = false;
                sp.code = false;
                sp.highlight = false;
                sp.link = false;
            } else if body_bytes.is_some_and(|(bs, be)| seg_s >= bs && seg_e <= be) {
                sp.bold |= hint.bold;
                sp.italic |= hint.italic;
                sp.strike |= hint.strike;
                sp.underline |= hint.underline;
                sp.code |= hint.code;
                sp.highlight |= hint.highlight;
                sp.link |= hint.link;
            }
        }
        out.push(sp);
    }
    *spans = out;
}

pub(super) fn parse_hex_rgb(raw: &str) -> Option<u32> {
    let s = raw.trim().strip_prefix('#')?;
    match s.len() {
        3 => {
            let r = u8::from_str_radix(&s[0..1], 16).ok()? * 0x11;
            let g = u8::from_str_radix(&s[1..2], 16).ok()? * 0x11;
            let b = u8::from_str_radix(&s[2..3], 16).ok()? * 0x11;
            Some(((r as u32) << 16) | ((g as u32) << 8) | (b as u32))
        }
        6 => u32::from_str_radix(s, 16).ok(),
        8 => u32::from_str_radix(&s[..6], 16).ok(),
        _ => None,
    }
}

fn push_plain_text_with_glossary(
    s: &str,
    base: StyledSpan,
    glossary: Option<&markverse_ext_knowledge::glossary::GlossaryIndex>,
    auto_highlight: bool,
    out: &mut Vec<StyledSpan>,
) {
    if s.is_empty() {
        return;
    }
    if auto_highlight
        && let Some(idx) = glossary
        && !idx.is_empty()
    {
        let hits = markverse_ext_knowledge::glossary::find_auto_term_ranges(s, &[], idx);
        if !hits.is_empty() {
            let mut cursor = 0usize;
            for (byte_range, _) in hits {
                if byte_range.start > cursor {
                    let mut before = base.clone();
                    before.len = byte_range.start - cursor;
                    out.push(before);
                }
                let mut matched = base.clone();
                matched.len = byte_range.end - byte_range.start;
                matched.term = Some(crate::desktop::ext::TermSpanKind::AutoMatched);
                out.push(matched);
                cursor = byte_range.end;
            }
            if cursor < s.len() {
                let mut tail = base;
                tail.len = s.len() - cursor;
                out.push(tail);
            }
            return;
        }
    }
    let mut full = base;
    full.len = s.len();
    out.push(full);
}

/// Two-stage pipeline for plain text spans: first isolate currency-safe inline `$...$` / `$$...$$`
/// math ranges using the single canonical Markdown matcher, then apply optional auto-glossary
/// highlighting ONLY to the non-math prose slices so math symbols are never polluted while
/// terms sharing a line with formulas or currency literals still highlight cleanly.
fn push_spans_with_inline_math_and_glossary(
    s: &str,
    base: StyledSpan,
    glossary: Option<&markverse_ext_knowledge::glossary::GlossaryIndex>,
    auto_highlight: bool,
    out: &mut Vec<StyledSpan>,
) {
    let ranges = crate::rich_editor::formats::find_inline_math_ranges(s);
    if ranges.is_empty() {
        push_plain_text_with_glossary(s, base, glossary, auto_highlight, out);
        return;
    }
    let mut cursor = 0usize;
    for (start, end, dlen) in ranges {
        if start > cursor {
            push_plain_text_with_glossary(
                &s[cursor..start],
                base.clone(),
                glossary,
                auto_highlight,
                out,
            );
        }
        let inner_len = end.saturating_sub(start + dlen * 2);
        let mut open = base.clone();
        open.len = dlen;
        open.math = true;
        open.math_delim = true;
        let mut body = base.clone();
        body.len = inner_len;
        body.math = true;
        let mut close = base.clone();
        close.len = dlen;
        close.math = true;
        close.math_delim = true;
        out.push(open);
        out.push(body);
        out.push(close);
        cursor = end;
    }
    if cursor < s.len() {
        push_plain_text_with_glossary(&s[cursor..], base, glossary, auto_highlight, out);
    }
}

/// Split a plain text span around currency-safe inline `$...$` / `$$...$$` math
/// expressions so hand-typed or plain-pasted LaTeX renders live without mutating
/// document bytes.
#[allow(dead_code)]
pub(super) fn push_spans_with_inline_math(s: &str, base: StyledSpan, out: &mut Vec<StyledSpan>) {
    push_spans_with_inline_math_and_glossary(s, base, None, false, out);
}

/// True when an entire paragraph consists solely of a single `$...$` math span
/// (including multi-line `$...\n...$` spans created via the inline-math action).
pub(super) fn is_standalone_math_paragraph(text: &str, runs_spec: &[StyledSpan]) -> bool {
    let trimmed = text.trim();
    if trimmed.len() < 3 || !trimmed.starts_with('$') || !trimmed.ends_with('$') {
        return false;
    }
    let mut off = 0usize;
    let mut saw_math = false;
    for sp in runs_spec {
        let end = (off + sp.len).min(text.len());
        let slice = &text[off..end];
        off = end;
        if sp.math {
            saw_math = true;
        } else if !slice.trim().is_empty() {
            return false;
        }
    }
    saw_math
}

/// Split a non-math prose chunk into small wrappable tokens (words for Latin,
/// short runs/clauses for CJK) so `flex_wrap` wraps naturally alongside inline math.
pub(super) fn split_wrappable_prose(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut cjk_run = 0usize;
    let bytes = s.as_bytes();
    let mut idx = 0usize;
    while idx < bytes.len() {
        let ch = s[idx..].chars().next().unwrap();
        let clen = ch.len_utf8();
        let next = idx + clen;
        if ch.is_whitespace() {
            if next > start {
                out.push(&s[start..next]);
                start = next;
                cjk_run = 0;
            }
        } else if !ch.is_ascii() {
            cjk_run += 1;
            let is_punct = matches!(
                ch,
                '，' | '。' | '、' | '；' | '：' | '！' | '？' | '）' | '】' | '》' | '」'
            );
            if is_punct || cjk_run >= 4 {
                out.push(&s[start..next]);
                start = next;
                cjk_run = 0;
            }
        } else if cjk_run > 0 {
            out.push(&s[start..idx]);
            start = idx;
            cjk_run = 0;
        }
        idx = next;
    }
    if start < s.len() {
        out.push(&s[start..]);
    }
    out
}

#[derive(Clone)]
enum InlineMathTokenAction {
    Drawer {
        id: String,
        title: String,
    },
    Term {
        resolved: markverse_ext_knowledge::glossary::ResolvedTerm,
        prose_range: Option<std::ops::Range<usize>>,
        hover_key: String,
    },
    Link {
        href: String,
    },
}

/// Render an unfocused paragraph containing inline `$...$` math spans as a
/// live-rendered prose + 2D math flow. Clicking focuses the paragraph for editing,
/// while inline `drawer:` triggers, `term:` capsules, and links remain directly interactive.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_inline_math_paragraph(
    writer: &Writer,
    text: &str,
    runs_spec: &[StyledSpan],
    node_pos: usize,
    content_start: usize,
    font_size: Pixels,
    line_height: Pixels,
    base_weight: FontWeight,
    text_color: Hsla,
    in_table: bool,
    p: Palette,
    cx: &mut Context<Writer>,
) -> AnyElement {
    let prose_font = crate::desktop::theme::resolve_prose_font(
        writer.prose_font,
        &writer.prose_font_family,
        &writer.code_font_family,
        cx,
    );
    let mono_font = cx.theme().mono_font_family.clone();
    let fs_f32 = f32::from(font_size);

    let selected = writer.prose.is_block_selected(node_pos);
    let content_u16_len = text.encode_utf16().count();
    let content_end = content_start + content_u16_len;

    // Map any Ctrl+F search matches intersecting this paragraph into local byte ranges.
    let mut local_matches: Vec<(std::ops::Range<usize>, bool)> = Vec::new();
    if !writer.search_matches.is_empty() {
        let first_idx = writer
            .search_matches
            .partition_point(|r| r.end <= content_start);
        for (offset, m) in writer.search_matches[first_idx..].iter().enumerate() {
            if m.start >= content_end {
                break;
            }
            if m.start >= m.end {
                continue;
            }
            let b_from_u16 = m.start.max(content_start) - content_start;
            let b_to_u16 = m.end.min(content_end) - content_start;
            let s_byte = super::layout::u16_to_byte(text, b_from_u16);
            let e_byte = super::layout::u16_to_byte(text, b_to_u16);
            if s_byte < e_byte {
                let is_active = writer.search_active_match == Some(first_idx + offset);
                local_matches.push((s_byte..e_byte, is_active));
            }
        }
    }

    let mut lines: Vec<Vec<AnyElement>> = vec![Vec::new()];
    let mut off = 0usize;
    let mut u16_off = 0usize;
    let mut i = 0usize;
    while i < runs_spec.len() {
        let sp = &runs_spec[i];
        if sp.math {
            let math_start = off;
            while i < runs_spec.len() && runs_spec[i].math {
                off = (off + runs_spec[i].len).min(text.len());
                i += 1;
            }
            let raw_math = &text[math_start..off];
            u16_off += raw_math.encode_utf16().count();
            let ink = sp
                .color_override
                .map(|c| rgb(c).into())
                .unwrap_or(text_color);
            let math_match = local_matches
                .iter()
                .filter(|(r, _)| r.start < off && r.end > math_start)
                .fold(None, |acc: Option<bool>, (_, active)| {
                    Some(acc.unwrap_or(false) || *active)
                });
            if let Some(cur) = lines.last_mut() {
                let scroll_id = node_pos.wrapping_mul(10007).wrapping_add(math_start);
                let math_el = crate::desktop::math_preview::render_inline_math(
                    scroll_id, raw_math, fs_f32, ink, cx,
                );
                cur.push(if let Some(is_active) = math_match {
                    div()
                        .flex_shrink_0()
                        .rounded(px(3.))
                        .bg(if is_active {
                            p.search_active_match_bg()
                        } else {
                            p.search_match_bg()
                        })
                        .when(is_active, |d| {
                            d.border_1().border_color(p.search_active_match_border())
                        })
                        .child(math_el)
                        .into_any_element()
                } else if selected {
                    div()
                        .flex_shrink_0()
                        .rounded(px(3.))
                        .bg(p.selection_bg())
                        .child(math_el)
                        .into_any_element()
                } else {
                    math_el
                });
            }
            continue;
        }

        if sp.kbd {
            let kbd_start = off;
            let mut inner_text = String::new();
            let mut saw_body = false;
            while i < runs_spec.len() && runs_spec[i].kbd {
                let is_delim = runs_spec[i].kbd_delim;
                if saw_body && is_delim {
                    // Consume closing `</kbd>` delimiter and stop so adjacent `<kbd>A</kbd><kbd>B</kbd>`
                    // render as two separate keycap badges.
                    off = (off + runs_spec[i].len).min(text.len());
                    i += 1;
                    break;
                }
                let seg_end = (off + runs_spec[i].len).min(text.len());
                if !is_delim {
                    saw_body = true;
                    inner_text.push_str(&text[off..seg_end]);
                }
                off = seg_end;
                i += 1;
            }
            u16_off += text[kbd_start..off].encode_utf16().count();
            let kbd_match = local_matches
                .iter()
                .filter(|(r, _)| r.start < off && r.end > kbd_start)
                .fold(None, |acc: Option<bool>, (_, active)| {
                    Some(acc.unwrap_or(false) || *active)
                });
            if !inner_text.is_empty()
                && let Some(cur) = lines.last_mut()
            {
                let bg = if let Some(is_active) = kbd_match {
                    if is_active {
                        p.search_active_match_bg()
                    } else {
                        p.search_match_bg()
                    }
                } else if selected {
                    p.selection_bg()
                } else {
                    rgb(p.rail).into()
                };
                let keycap = div()
                    .flex_shrink_0()
                    .mx(px(2.))
                    .px(px(6.))
                    .py(px(1.5))
                    .rounded(px(5.))
                    .bg(bg)
                    .border_1()
                    .border_b_2()
                    .border_color(Hsla {
                        a: if p.dark { 0.85 } else { 0.90 },
                        ..rgb(p.edge).into()
                    })
                    .shadow_xs()
                    .font_family(mono_font.clone())
                    .text_size(px((fs_f32 * 0.82).clamp(10.5, 16.0)))
                    .line_height(px((fs_f32 * 1.25).clamp(14.0, 22.0)))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(p.ink))
                    .child(inner_text)
                    .into_any_element();
                cur.push(keycap);
            }
            continue;
        }

        let slice_start = off;
        let slice_u16_start = u16_off;
        let end = (off + sp.len).min(text.len());
        let slice = &text[off..end];
        off = end;
        u16_off += slice.encode_utf16().count();
        i += 1;

        let span_action: Option<InlineMathTokenAction> = if sp.link {
            let pm_pos = content_start + slice_u16_start;
            writer
                .prose
                .link_info_at(pm_pos)
                .and_then(|(_, _, label, href)| {
                    if let Some(drawer_id) =
                        markverse_ext_knowledge::drawer_store::parse_drawer_href(&href)
                    {
                        Some(InlineMathTokenAction::Drawer {
                            id: drawer_id,
                            title: label,
                        })
                    } else if !href.trim().is_empty()
                        && !href.to_ascii_lowercase().starts_with("javascript:")
                    {
                        Some(InlineMathTokenAction::Link { href })
                    } else {
                        None
                    }
                })
        } else if let Some(term_kind) = sp.term {
            let pm_pos = content_start + slice_u16_start;
            let resolved_pair = match term_kind {
                crate::desktop::ext::TermSpanKind::AutoMatched => {
                    writer.ext_glossary.lookup(slice).map(|entry| {
                        (
                            markverse_ext_knowledge::glossary::ResolvedTerm {
                                term: entry.term.clone(),
                                definition: Some(entry.definition.clone()),
                                scope: entry.scope,
                                explicit: false,
                            },
                            pm_pos..(content_start + u16_off),
                        )
                    })
                }
                crate::desktop::ext::TermSpanKind::ExplicitResolved
                | crate::desktop::ext::TermSpanKind::ExplicitUnresolved => writer
                    .prose
                    .link_info_at(pm_pos)
                    .and_then(|(s, e, label, href)| {
                        writer
                            .ext_glossary
                            .resolve_explicit(&label, &href)
                            .map(|r| (r, s..e))
                    }),
            };
            resolved_pair.map(|(resolved, prose_range)| {
                let hover_key = format!("{}:{:?}", resolved.term, resolved.definition);
                InlineMathTokenAction::Term {
                    resolved,
                    prose_range: Some(prose_range),
                    hover_key,
                }
            })
        } else {
            None
        };

        let mut part_start = slice_start;
        for (li, part) in slice.split('\n').enumerate() {
            if li > 0 {
                lines.push(Vec::new());
                part_start += 1;
            }
            let part_end = part_start + part.len();
            if part.is_empty() {
                continue;
            }
            let fg: Hsla = if let Some(c) = sp.color_override {
                rgb(c).into()
            } else if sp.link {
                rgb(p.accent).into()
            } else if matches!(
                sp.term,
                Some(crate::desktop::ext::TermSpanKind::ExplicitUnresolved)
            ) {
                rgb(p.warning()).into()
            } else if sp.term.is_some() {
                rgb(p.heading_ink()).into()
            } else {
                text_color
            };

            // Split `part` into sub-slices aligned with any intersecting search matches.
            let mut segments: Vec<(&str, Option<bool>)> = Vec::new();
            let mut cursor = part_start;
            for (mr, is_active) in &local_matches {
                if mr.end <= cursor {
                    continue;
                }
                if mr.start >= part_end {
                    break;
                }
                let hit_start = mr.start.max(cursor);
                let hit_end = mr.end.min(part_end);
                if hit_start > cursor {
                    segments.push((&text[cursor..hit_start], None));
                }
                if hit_end > hit_start {
                    segments.push((&text[hit_start..hit_end], Some(*is_active)));
                }
                cursor = hit_end;
            }
            if cursor < part_end {
                segments.push((&text[cursor..part_end], None));
            }

            let mut tok_seq = 0usize;
            for (seg_str, search_hit) in segments {
                for tok in split_wrappable_prose(seg_str) {
                    tok_seq += 1;
                    let mut el = div()
                        .flex_shrink_0()
                        .font_family(if sp.code {
                            mono_font.clone()
                        } else {
                            prose_font.clone()
                        })
                        .text_size(if sp.code {
                            px(fs_f32 * 0.88)
                        } else {
                            font_size
                        })
                        .line_height(line_height)
                        .font_weight(if sp.bold {
                            FontWeight::BOLD
                        } else if sp.term.is_some() && !sp.code {
                            FontWeight::MEDIUM
                        } else {
                            base_weight
                        })
                        .text_color(fg)
                        .when(sp.italic, |d| d.italic())
                        .when(sp.underline || sp.link, |d| d.underline())
                        .when(sp.strike, |d| d.line_through());
                    if let Some(is_active) = search_hit {
                        el = el
                            .rounded(px(3.))
                            .bg(if is_active {
                                p.search_active_match_bg()
                            } else {
                                p.search_match_bg()
                            })
                            .when(is_active, |d| {
                                d.border_1().border_color(p.search_active_match_border())
                            });
                    } else if selected {
                        el = el.bg(p.selection_bg());
                    } else if let Some(tk) = sp.term {
                        let resolved = tk != crate::desktop::ext::TermSpanKind::ExplicitUnresolved;
                        let bg = if resolved {
                            p.accent_soft(if p.dark { 0.14 } else { 0.075 })
                        } else {
                            Hsla {
                                a: if p.dark { 0.15 } else { 0.09 },
                                ..rgb(p.warning()).into()
                            }
                        };
                        let border_c = Hsla {
                            a: if resolved {
                                if p.dark { 0.68 } else { 0.56 }
                            } else {
                                0.78
                            },
                            ..rgb(if resolved { p.accent } else { p.warning() }).into()
                        };
                        el = el
                            .px(px(2.))
                            .rounded_t(px(4.))
                            .bg(bg)
                            .border_b(px(1.5))
                            .border_dashed()
                            .border_color(border_c);
                    } else if sp.code {
                        el = el.px(px(4.)).rounded(px(4.)).bg(Hsla {
                            a: if p.dark { 0.65 } else { 0.80 },
                            ..rgb(p.rail).into()
                        });
                    } else if sp.highlight {
                        el = el.px(px(2.)).rounded(px(3.)).bg(p.highlight_bg(false));
                    } else if let Some(bg) = sp.bg_override {
                        el = el.px(px(2.)).rounded(px(3.)).bg(Hsla {
                            a: if p.dark { 0.42 } else { 0.72 },
                            ..rgb(bg).into()
                        });
                    }
                    let token_el: AnyElement = match &span_action {
                        Some(InlineMathTokenAction::Drawer { id, title }) => {
                            let elem_id = node_pos
                                .wrapping_mul(131071)
                                .wrapping_add(part_start.wrapping_mul(67))
                                .wrapping_add(tok_seq);
                            let drawer_id = id.clone();
                            let drawer_title = title.clone();
                            el.id(("inline-math-drawer", elem_id))
                                .cursor_pointer()
                                .on_mouse_down(MouseButton::Left, |_, _, c| c.stop_propagation())
                                .on_click(cx.listener(move |s, _, w, c| {
                                    c.stop_propagation();
                                    s.prose_overlay_dirty = true;
                                    s.changed(w, c);
                                    c.emit(Changed::OpenDrawerLink {
                                        id: drawer_id.clone(),
                                        title: drawer_title.clone(),
                                    });
                                }))
                                .child(tok.to_owned())
                                .into_any_element()
                        }
                        Some(InlineMathTokenAction::Term {
                            resolved,
                            prose_range,
                            hover_key,
                        }) => {
                            let elem_id = node_pos
                                .wrapping_mul(131071)
                                .wrapping_add(part_start.wrapping_mul(67))
                                .wrapping_add(tok_seq);
                            let click_resolved = resolved.clone();
                            let click_range = prose_range.clone();
                            let move_resolved = resolved.clone();
                            let move_range = prose_range.clone();
                            let move_key = hover_key.clone();
                            let leave_key = hover_key.clone();
                            el.id(("inline-math-term", elem_id))
                                .cursor_pointer()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |s, ev: &MouseDownEvent, w, c| {
                                        c.stop_propagation();
                                        s.prose_overlay_dirty = true;
                                        // Call `changed` before emitting `ClickTerm` so `Changed::Text`
                                        // clears any prior popover instead of wiping the newly pinned one.
                                        s.changed(w, c);
                                        c.emit(Changed::ClickTerm(crate::desktop::ext::TermHit {
                                            resolved: click_resolved.clone(),
                                            prose_range: click_range.clone(),
                                            anchor: ev.position,
                                        }));
                                    }),
                                )
                                .on_mouse_move(cx.listener(move |s, ev: &MouseMoveEvent, _, c| {
                                    c.stop_propagation();
                                    if s.ext_last_hovered_term.as_deref() != Some(move_key.as_str())
                                    {
                                        s.ext_last_hovered_term = Some(move_key.clone());
                                        c.emit(Changed::HoverTerm(Some(
                                            crate::desktop::ext::TermHit {
                                                resolved: move_resolved.clone(),
                                                prose_range: move_range.clone(),
                                                anchor: ev.position,
                                            },
                                        )));
                                    }
                                }))
                                .on_hover(cx.listener(move |s, hovered: &bool, _, c| {
                                    if !*hovered
                                        && s.ext_last_hovered_term.as_deref()
                                            == Some(leave_key.as_str())
                                    {
                                        s.ext_last_hovered_term = None;
                                        c.emit(Changed::HoverTerm(None));
                                    }
                                }))
                                .child(tok.to_owned())
                                .into_any_element()
                        }
                        Some(InlineMathTokenAction::Link { href }) => {
                            let elem_id = node_pos
                                .wrapping_mul(131071)
                                .wrapping_add(part_start.wrapping_mul(67))
                                .wrapping_add(tok_seq);
                            let target_href = href.clone();
                            el.id(("inline-math-link", elem_id))
                                .when(writer.read_only, |d| d.cursor_pointer())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |s, ev: &MouseDownEvent, _, c| {
                                        if s.read_only
                                            || ev.modifiers.control
                                            || ev.modifiers.platform
                                        {
                                            c.stop_propagation();
                                            if target_href.starts_with("https://")
                                                || target_href.starts_with("http://")
                                            {
                                                c.open_url(&target_href);
                                            } else {
                                                c.emit(Changed::OpenTarget(target_href.clone()));
                                            }
                                        }
                                    }),
                                )
                                .child(tok.to_owned())
                                .into_any_element()
                        }
                        None => el.child(tok.to_owned()).into_any_element(),
                    };
                    if let Some(cur) = lines.last_mut() {
                        cur.push(token_el);
                    }
                }
            }
            part_start = part_end;
        }
    }

    let mut box_el = div()
        .id(("inline-math-para", node_pos))
        .w_full()
        .py(px(if in_table { 0. } else { 1. }))
        .flex()
        .flex_col()
        .gap(px(2.))
        .when(!writer.read_only, |d| {
            d.cursor_text()
                .on_mouse_down(MouseButton::Left, |_, _, c| c.stop_propagation())
                .on_click(cx.listener(move |s, _, w, c| {
                    if !s.read_only && s.prose.focus_block(node_pos) {
                        s.caret_placed = true;
                        s.changed(w, c);
                        s.focus(w, c);
                    }
                }))
        });

    for line_items in lines {
        let mut row = div().w_full().flex().flex_row().flex_wrap().items_center();
        for item in line_items {
            row = row.child(item);
        }
        box_el = box_el.child(row);
    }
    box_el.into_any_element()
}

/// Compact 2D live preview strip shown directly underneath a paragraph or heading
/// containing inline `$...$` math while the user's caret is inside that block.
/// Disappears automatically once focus leaves the block and full inline 2D rendering takes over.
pub(super) fn render_inline_math_live_preview(
    text: &str,
    runs_spec: &[StyledSpan],
    node_pos: usize,
    font_size: Pixels,
    prose_size: f32,
    p: Palette,
    cx: &App,
) -> Option<AnyElement> {
    let mut formulas: Vec<(usize, &str)> = Vec::new();
    let mut off = 0usize;
    let mut i = 0usize;
    while i < runs_spec.len() {
        if runs_spec[i].math {
            let start = off;
            while i < runs_spec.len() && runs_spec[i].math {
                off = (off + runs_spec[i].len).min(text.len());
                i += 1;
            }
            let raw = &text[start..off];
            if !raw.trim().is_empty() {
                formulas.push((start, raw));
            }
        } else {
            off = (off + runs_spec[i].len).min(text.len());
            i += 1;
        }
    }
    if formulas.is_empty() {
        return None;
    }

    let preview_fs = (f32::from(font_size) * 0.94).clamp(12.5, 22.0);
    let label_fs = (prose_size * 0.72).clamp(10.5, 12.5);
    let ink: Hsla = rgb(p.prose_ink()).into();
    let sep_color = Hsla {
        a: 0.48,
        ..rgb(p.edge).into()
    };

    let mut strip = div()
        .id(("inline-math-live-strip", node_pos))
        .w_full()
        .mt(px(4.))
        .px(px(10.))
        .py(px(5.))
        .rounded(px(7.))
        .bg(Hsla {
            a: if p.dark { 0.45 } else { 0.62 },
            ..rgb(p.rail).into()
        })
        .border_1()
        .border_color(Hsla {
            a: 0.48,
            ..rgb(p.edge).into()
        })
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_x(px(8.))
        .gap_y(px(4.))
        .on_mouse_down(MouseButton::Left, |_, _, c| c.stop_propagation())
        .child(
            div()
                .flex_shrink_0()
                .text_size(px(label_fs))
                .text_color(rgb(p.muted))
                .child("公式预览"),
        );

    for (idx, (math_start, raw_math)) in formulas.into_iter().enumerate() {
        if idx > 0 {
            strip = strip.child(
                div()
                    .flex_shrink_0()
                    .w(px(1.))
                    .h(px((preview_fs * 0.88).max(11.)))
                    .bg(sep_color),
            );
        }
        let scroll_id = node_pos
            .wrapping_mul(10007)
            .wrapping_add(math_start)
            .wrapping_add(0x51a7_0000);
        strip = strip.child(crate::desktop::math_preview::render_inline_math(
            scroll_id, raw_math, preview_fs, ink, cx,
        ));
    }

    Some(strip.into_any_element())
}

/// Unified LaTeX editor card used for both `$$ ... $$` math blocks and
/// standalone `$ ... $` math paragraphs while actively focused, with syntax
/// highlighting on top and a live 2D rendered preview underneath.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_math_editor_card(
    writer: &Writer,
    block_id: usize,
    node_pos: usize,
    content_start: usize,
    content_end: usize,
    text: String,
    dimmed: bool,
    p: Palette,
    cx: &mut Context<Writer>,
) -> AnyElement {
    let runs_spec = collect_code_spans(writer, block_id, "latex", &text);
    let font_size = px(writer.code_size.clamp(12., 18.));
    let line_height = font_size * 1.62;
    let copied = writer
        .copied_code
        .is_some_and(|(i, t)| i == node_pos && t.elapsed() < std::time::Duration::from_secs(2));
    let inner_trimmed = crate::desktop::math_preview::strip_math_fences(&text);
    let copy_text = if inner_trimmed.is_empty() {
        text.clone()
    } else {
        format!("$$\n{inner_trimmed}\n$$")
    };
    let live_preview =
        crate::desktop::math_preview::render_math_live_preview(writer, &text, node_pos, p, cx);

    div()
        .w_full()
        .my(px(10.))
        .bg(rgb(p.rail))
        .border_1()
        .border_color(Hsla {
            a: 0.72,
            ..rgb(p.accent).into()
        })
        .rounded(px(9.))
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(
            div()
                .h(px(32.))
                .px(px(8.))
                .border_b_1()
                .border_color(Hsla {
                    a: 0.50,
                    ..rgb(p.edge).into()
                })
                .on_mouse_down(MouseButton::Left, |_, _, c| c.stop_propagation())
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .px(px(6.))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(p.muted))
                        .font_family(cx.theme().mono_font_family.clone())
                        .child("LaTeX"),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(2.))
                        .child(
                            Button::new(("copy-math", node_pos))
                                .cursor_pointer()
                                .ghost()
                                .h(px(24.))
                                .px(px(7.))
                                .rounded(px(5.))
                                .text_size(px(11.5))
                                .text_color(rgb(if copied { p.accent } else { p.muted }))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(4.))
                                        .child(
                                            icon(if copied { "check" } else { "copy" })
                                                .with_size(px(12.5)),
                                        )
                                        .child(if copied {
                                            crate::i18n::current().copied
                                        } else {
                                            crate::i18n::current().copy
                                        }),
                                )
                                .on_click(cx.listener(move |s, _, w, c| {
                                    c.write_to_clipboard(ClipboardItem::new_string(
                                        copy_text.clone(),
                                    ));
                                    s.copied_code = Some((node_pos, std::time::Instant::now()));
                                    c.notify();
                                    s.focus(w, c);
                                })),
                        )
                        .when(!writer.read_only, |d| {
                            d.child(
                                Button::new(("continue-math", node_pos))
                                    .cursor_pointer()
                                    .ghost()
                                    .h(px(24.))
                                    .px(px(7.))
                                    .rounded(px(5.))
                                    .text_size(px(11.5))
                                    .text_color(rgb(p.muted))
                                    .label(crate::i18n::current().code_continue_writing)
                                    .on_click(cx.listener(move |s, _, w, c| {
                                        if !s.read_only && s.prose.continue_after_block(node_pos) {
                                            s.after_prose_edit(w, c);
                                        }
                                        s.focus(w, c);
                                    })),
                            )
                        }),
                ),
        )
        .child(
            div()
                .w_full()
                .px(px(12.))
                .py(px(10.))
                .child(TextBlockElement {
                    writer: cx.entity(),
                    layout: writer.prose_layout.clone(),
                    content_start,
                    content_end,
                    text,
                    runs_spec,
                    placeholder: None,
                    font_size,
                    line_height,
                    base_weight: FontWeight::NORMAL,
                    is_code: true,
                    tabular_numerals: true,
                    soft_wrap: true,
                    gutter_width: px(0.),
                    dimmed,
                    align: TextAlign::Left,
                    text_color: rgb(p.ink).into(),
                }),
        )
        .child(live_preview)
        .into_any_element()
}

/// Build `StyledSpan`s from `syntect` syntax highlighting for a code block.
pub(super) fn collect_code_spans(
    writer: &Writer,
    block_id: usize,
    lang: &str,
    text: &str,
) -> Vec<StyledSpan> {
    if text.is_empty() {
        return Vec::new();
    }
    let Some(tokens) = writer
        .highlights
        .tokens(block_id, lang, text, writer.palette.dark)
    else {
        return vec![StyledSpan {
            len: text.len(),
            bold: false,
            italic: false,
            strike: false,
            underline: false,
            code: false,
            math: false,
            math_delim: false,
            syntax_delim: false,
            kbd: false,
            kbd_delim: false,
            highlight: false,
            link: false,
            term: None,
            color_override: None,
            bg_override: None,
        }];
    };
    let mut out = Vec::new();
    let mut cursor = 0usize;
    for tok in tokens.iter() {
        if tok.range.start > cursor {
            out.push(StyledSpan {
                len: tok.range.start - cursor,
                bold: false,
                italic: false,
                strike: false,
                underline: false,
                code: false,
                math: false,
                math_delim: false,
                syntax_delim: false,
                kbd: false,
                kbd_delim: false,
                highlight: false,
                link: false,
                term: None,
                color_override: None,
                bg_override: None,
            });
        }
        if tok.range.end > tok.range.start {
            out.push(StyledSpan {
                len: tok.range.end - tok.range.start,
                bold: tok.bold,
                italic: tok.italic,
                strike: false,
                underline: false,
                code: false,
                math: false,
                math_delim: false,
                syntax_delim: false,
                kbd: false,
                kbd_delim: false,
                highlight: false,
                link: false,
                term: None,
                color_override: Some(tok.rgb),
                bg_override: None,
            });
        }
        cursor = tok.range.end;
    }
    if cursor < text.len() {
        out.push(StyledSpan {
            len: text.len() - cursor,
            bold: false,
            italic: false,
            strike: false,
            underline: false,
            code: false,
            math: false,
            math_delim: false,
            syntax_delim: false,
            kbd: false,
            kbd_delim: false,
            highlight: false,
            link: false,
            term: None,
            color_override: None,
            bg_override: None,
        });
    }
    out
}

/// Detect GitHub-style Callout prefix inside a blockquote (`[!NOTE]`, `[!TIP]`, `[!WARNING]`, `[!CAUTION]`, `[!IMPORTANT]`).
pub(super) fn detect_callout(node: &Node, p: Palette) -> Option<(&'static str, u32, usize)> {
    let first = node.child_count().gt(&0).then(|| node.child(0))?;
    if first.ty().name() != "paragraph" {
        return None;
    }
    let txt = first.text_content();
    let leading_ws = txt.len() - txt.trim_start().len();
    let trimmed = &txt[leading_ws..];
    let t = crate::i18n::current();
    let (marker, label, color) = if trimmed.starts_with("[!NOTE]") {
        ("[!NOTE]", t.callout_note, p.info())
    } else if trimmed.starts_with("[!TIP]") {
        ("[!TIP]", t.callout_tip, p.success())
    } else if trimmed.starts_with("[!IMPORTANT]") {
        ("[!IMPORTANT]", t.callout_important, p.important())
    } else if trimmed.starts_with("[!WARNING]") {
        ("[!WARNING]", t.callout_warning, p.warning())
    } else if trimmed.starts_with("[!CAUTION]") {
        ("[!CAUTION]", t.callout_caution, p.danger())
    } else {
        return None;
    };
    let mut skip = leading_ws + marker.len();
    let rest = &txt[skip..];
    if rest.starts_with(['\n', ' ']) {
        skip += 1;
    }
    if txt[..skip].is_ascii() {
        Some((label, color, skip))
    } else {
        None
    }
}

pub(super) fn trim_leading_spans(text: &mut String, spans: &mut Vec<StyledSpan>, skip: usize) {
    if skip == 0 || skip > text.len() || !text.is_char_boundary(skip) {
        return;
    }
    text.drain(..skip);
    let mut rem = skip;
    let mut out = Vec::with_capacity(spans.len());
    for mut sp in spans.drain(..) {
        if rem == 0 {
            out.push(sp);
        } else if sp.len <= rem {
            rem -= sp.len;
        } else {
            sp.len -= rem;
            rem = 0;
            out.push(sp);
        }
    }
    *spans = out;
}

#[cfg(test)]
mod tests {
    use super::collect_inline_spans_with_glossary;
    use markverse_ext_knowledge::glossary::{GlossaryIndex, TermEntry, TermScope};

    #[test]
    fn inline_math_and_auto_glossary_pipeline_preserves_both_without_polluting_math() {
        let idx = GlossaryIndex::build(
            Vec::new(),
            vec![
                TermEntry {
                    id: Some("pe".into()),
                    term: "PE".into(),
                    definition: "市盈率".into(),
                    scope: TermScope::Workspace,
                },
                TermEntry {
                    id: None,
                    term: "自由现金流".into(),
                    definition: "FCF".into(),
                    scope: TermScope::Workspace,
                },
            ],
            Vec::new(),
        );

        // Unmarked plain text containing both `$PE$` (math) and `自由现金流` / `PE` (prose terms).
        let eng = crate::prose_engine::ProseEngine::from_markdown(
            "按动态公式 \\$PE\\$ 计算，结合 PE 与自由现金流验证",
        );
        let para = eng.doc().child(0);
        let (text, spans) = collect_inline_spans_with_glossary(para, Some(&idx), true);

        let mut off = 0usize;
        let mut saw_math_pe = false;
        let mut saw_term_pe = false;
        let mut saw_term_fcf = false;
        for sp in &spans {
            let slice = &text[off..off + sp.len];
            off += sp.len;
            if sp.math && slice == "PE" {
                saw_math_pe = true;
                assert!(
                    sp.term.is_none(),
                    "math body must never be highlighted as term"
                );
            }
            if sp.term == Some(crate::desktop::ext::TermSpanKind::AutoMatched) && slice == "PE" {
                saw_term_pe = true;
                assert!(!sp.math);
            }
            if sp.term == Some(crate::desktop::ext::TermSpanKind::AutoMatched)
                && slice == "自由现金流"
            {
                saw_term_fcf = true;
                assert!(!sp.math);
            }
        }
        assert_eq!(off, text.len());
        assert!(saw_math_pe, "expected inline math body PE: {text:?}");
        assert!(saw_term_pe, "expected auto-highlighted prose PE: {text:?}");
        assert!(
            saw_term_fcf,
            "expected auto-highlighted prose 自由现金流: {text:?}"
        );
    }
}
