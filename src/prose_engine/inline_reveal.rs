//! Typora-style local inline Markdown source reveal for [`ProseEngine`].
//!
//! When enabled in interactive visual editing, moving a collapsed caret strictly
//! inside a wrapped inline mark (`bold`, `italic`, `strike`, `code`, `highlight`,
//! `underline`, or `link`) temporarily unwraps ONLY that mark span into editable
//! Markdown source (`**text**`, `` `code` ``, `[label](href)`, etc.) without
//! polluting undo history or marking the document dirty. Moving the caret out
//! (or pressing `Escape` / `Enter` / running a formatting command) reparses the
//! edited source back into ProseMirror marks as a single clean undoable edit
//! (or restores the exact original slice with zero history/dirty impact if
//! nothing was modified).

use super::ProseEngine;
use crate::rich_editor::{
    formats::DocFormat,
    model::{Fragment, Mark, Node, Slice, utf16_len},
    state::{TextSelection, TransactionOrigin},
};
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

const MAX_LOCAL_UNDO: usize = 64;

/// Visual styling hints for the inner body of an actively revealed inline span
/// so text retains a subtle preview of its formatting while delimiters are shown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RevealedStyleHint {
    pub bold: bool,
    pub italic: bool,
    pub strike: bool,
    pub underline: bool,
    pub code: bool,
    pub highlight: bool,
    pub link: bool,
}

/// Read-only highlight descriptor consumed by `prose_view` to paint faint syntax
/// delimiters (`**`, `` ` ``, `[`, `](url)`, etc.) without leaking AST internals.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InlineRevealHighlight {
    /// Document UTF-16 range of the entire revealed raw Markdown string.
    pub range: Range<usize>,
    /// Document UTF-16 range strictly inside the outermost matched syntax delimiters
    /// (receiving `body_hint` styling). `None` if outer delimiters are currently open/broken,
    /// ensuring trailing text outside a closing delimiter never inherits a fake code pill.
    pub body_range: Option<Range<usize>>,
    /// Document UTF-16 ranges of syntax delimiter tokens inside `range`.
    pub delims: Vec<Range<usize>>,
    /// Visual style hint for non-delimiter body characters inside `body_range`.
    pub body_hint: RevealedStyleHint,
}

#[derive(Clone, Debug)]
struct LocalSnapshot {
    text: String,
    anchor_rel: usize,
    head_rel: usize,
}

#[derive(Clone, Debug)]
struct RevealSegment {
    orig_start: usize,
    orig_end: usize,
    raw_start: usize,
    raw_end: usize,
    mark_count: usize,
}

pub(super) struct InlineRevealState {
    /// Start position of the revealed text in the live document (UTF-16).
    pub(super) from: usize,
    /// End position of the revealed text in the live document (UTF-16).
    pub(super) to: usize,
    /// Original range in `doc_before` before unwrapping.
    orig_from: usize,
    orig_to: usize,
    /// Exact ProseMirror inline slice replaced when entering reveal.
    orig_slice: Slice,
    /// Full document snapshot prior to unwrapping (returned by `write_markdown`
    /// while `!edited` so merely moving the caret into a mark never dirties the doc).
    pub(super) doc_before: Node,
    /// Original raw Markdown text generated when opening reveal.
    orig_raw: String,
    /// Exact child-by-child UTF-16 correspondence between `orig_slice` and `orig_raw`
    /// (keeps caret enter/exit accurate even when nested inner marks like `` `code` ``
    /// or `[link](url)` live inside a revealed outer mark).
    segments: Vec<RevealSegment>,
    /// Outer marks that strictly enclosed the revealed span and remain attached
    /// to the revealed text node (re-applied on commit).
    outer_marks: Vec<Mark>,
    /// True once the user has modified the revealed raw text away from `orig_raw`.
    pub(super) edited: bool,
    /// Character-level local undo stack while editing inside the revealed span.
    local_undo: Vec<LocalSnapshot>,
    /// Character-level local redo stack while editing inside the revealed span.
    local_redo: Vec<LocalSnapshot>,
    /// Visual style hint derived from the common unwrapped wrapper marks.
    hint: RevealedStyleHint,
}

fn is_reference_link_mark(mark: &Mark) -> bool {
    mark.ty().name() == "link"
        && mark
            .attrs()
            .get("reference")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|s| !s.is_empty())
}

fn is_revealable_mark(mark: &Mark) -> bool {
    if is_reference_link_mark(mark) {
        return false;
    }
    matches!(
        mark.ty().name(),
        "bold"
            | "strong"
            | "italic"
            | "em"
            | "strike"
            | "code"
            | "highlight"
            | "underline"
            | "link"
    )
}

fn style_hint_from_marks(marks: &[Mark]) -> RevealedStyleHint {
    let mut hint = RevealedStyleHint::default();
    for m in marks {
        match m.ty().name() {
            "bold" | "strong" => hint.bold = true,
            "italic" | "em" => hint.italic = true,
            "strike" => hint.strike = true,
            "underline" => hint.underline = true,
            "code" => hint.code = true,
            "highlight" => hint.highlight = true,
            "link" => hint.link = true,
            _ => {}
        }
    }
    hint
}

/// Find the contiguous UTF-16 range `[start, end)` within textblock `parent`
/// (relative to `block_start`) over which `target_mark` is continuously present
/// around `rel_pos`.
fn mark_extent_in_block(
    parent: &Node,
    rel_pos: usize,
    target_mark: &Mark,
) -> Option<(usize, usize)> {
    let mut spans: Vec<(usize, usize, bool)> = Vec::with_capacity(parent.child_count());
    let mut off = 0usize;
    for i in 0..parent.child_count() {
        let child = parent.child(i);
        let end = off + child.node_size();
        let has = child.is_text() && child.marks().iter().any(|m| m == target_mark);
        spans.push((off, end, has));
        off = end;
    }
    // Locate a child covering `rel_pos` that carries `target_mark`.
    let anchor_idx = spans
        .iter()
        .position(|&(s, e, has)| has && rel_pos >= s && rel_pos <= e)?;
    let mut lo = anchor_idx;
    while lo > 0 && spans[lo - 1].2 {
        lo -= 1;
    }
    let mut hi = anchor_idx;
    while hi + 1 < spans.len() && spans[hi + 1].2 {
        hi += 1;
    }
    Some((spans[lo].0, spans[hi].1))
}

/// Peel symmetric outer wrappers in up to 4 layers (e.g. `**[text](url)**`, `***text***`),
/// returning `(outer_delims, remaining_inner_slice, inner_left_u16, inner_right_u16, inside_code)`.
fn compute_outer_delim_ranges_u16(
    raw: &str,
    hint: RevealedStyleHint,
) -> (Vec<Range<usize>>, &str, usize, usize, bool) {
    let mut out: Vec<Range<usize>> = Vec::new();
    let total_u16 = utf16_len(raw);
    if total_u16 < 2 {
        return (out, raw, 0, total_u16, false);
    }

    let mut slice = raw;
    let mut left_u16 = 0usize;
    let mut right_u16 = total_u16;
    let mut inside_code = false;

    for _ in 0..4 {
        let cur_len = slice.len();
        if cur_len < 2 {
            break;
        }
        // Check `[label](url)` link wrapper.
        if slice.starts_with('[')
            && slice.ends_with(')')
            && let Some(mid) = find_link_middle(slice)
        {
            let close_start_u16 = left_u16 + utf16_len(&slice[..mid]);
            out.push(left_u16..left_u16 + 1);
            out.push(close_start_u16..right_u16);
            slice = &slice[1..mid];
            left_u16 += 1;
            right_u16 = close_start_u16;
            continue;
        }
        // Check `<u>...</u>` underline wrapper.
        if slice.len() > 7 && slice.starts_with("<u>") && slice.ends_with("</u>") {
            out.push(left_u16..left_u16 + 3);
            out.push(right_u16 - 4..right_u16);
            slice = &slice[3..slice.len() - 4];
            left_u16 += 3;
            right_u16 -= 4;
            continue;
        }
        // Check backtick code span (variable backtick count).
        if slice.starts_with('`') && slice.ends_with('`') {
            let open_ticks = slice.bytes().take_while(|&b| b == b'`').count();
            let close_ticks = slice.bytes().rev().take_while(|&b| b == b'`').count();
            let ticks = open_ticks.min(close_ticks);
            if ticks > 0 && slice.len() > ticks * 2 {
                out.push(left_u16..left_u16 + ticks);
                out.push(right_u16 - ticks..right_u16);
                left_u16 += ticks;
                right_u16 -= ticks;
                inside_code = true;
                break;
            }
        }
        // Check symmetric 2-char markers: `**`, `__`, `~~`, `==`.
        let mut matched_pair = false;
        for marker in ["**", "__", "~~", "=="] {
            if slice.len() > marker.len() * 2
                && slice.starts_with(marker)
                && slice.ends_with(marker)
            {
                let m_u16 = marker.len();
                out.push(left_u16..left_u16 + m_u16);
                out.push(right_u16 - m_u16..right_u16);
                slice = &slice[marker.len()..slice.len() - marker.len()];
                left_u16 += m_u16;
                right_u16 -= m_u16;
                matched_pair = true;
                break;
            }
        }
        if matched_pair {
            continue;
        }
        // Check 1-char italic markers `*` or `_`.
        for marker in ["*", "_"] {
            if slice.len() > 2 && slice.starts_with(marker) && slice.ends_with(marker) {
                out.push(left_u16..left_u16 + 1);
                out.push(right_u16 - 1..right_u16);
                slice = &slice[1..slice.len() - 1];
                left_u16 += 1;
                right_u16 -= 1;
                matched_pair = true;
                break;
            }
        }
        if !matched_pair {
            break;
        }
    }

    // If user is mid-edit and temporarily broke the closing delimiter on a link,
    // still softly highlight the leading `[` or `](...` cue if present.
    if out.is_empty() && hint.link && raw.starts_with('[') {
        out.push(0..1);
        if let Some(mid) = raw.rfind("](") {
            out.push(utf16_len(&raw[..mid])..total_u16);
        }
    }

    out.sort_by_key(|r| r.start);
    (out, slice, left_u16, right_u16, inside_code)
}

/// Find the byte end (exclusive) of a Markdown link destination starting at `(`
/// (supporting one or more levels of balanced parentheses and `\` escapes).
fn find_link_dest_end(s: &str, open_paren: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    if bytes.get(open_paren) != Some(&b'(') {
        return None;
    }
    let mut depth = 0i32;
    let mut i = open_paren;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => {
                i += 2;
                continue;
            }
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i + 1);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Scan unambiguous nested inline delimiters (`code` backticks, `[label](url)` links,
/// `<u>...</u>`, `**...**`, `~~...~~`, `==...==`) inside a non-code revealed outer span
/// so nested markup delimiters render in the same subtle syntax color.
fn collect_inner_delim_ranges_u16(
    slice: &str,
    base_u16: usize,
    depth: u8,
    out: &mut Vec<Range<usize>>,
) {
    if depth >= 2 || slice.len() < 3 {
        return;
    }
    let bytes = slice.as_bytes();
    let mut i = 0usize;
    let mut u16_pos = base_u16;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && i + 1 < bytes.len() {
            let ch = slice[i + 1..].chars().next().unwrap();
            u16_pos += 1 + ch.len_utf16();
            i += 1 + ch.len_utf8();
            continue;
        }
        // Inline code span: exact matching run of backticks.
        if b == b'`' {
            let ticks = bytes[i..].iter().take_while(|&&c| c == b'`').count();
            let mut j = i + ticks;
            let mut found_close = None;
            while j < bytes.len() {
                if bytes[j] == b'`' {
                    let run = bytes[j..].iter().take_while(|&&c| c == b'`').count();
                    if run == ticks {
                        found_close = Some(j);
                        break;
                    }
                    j += run;
                } else {
                    j += 1;
                }
            }
            if let Some(close_byte) = found_close
                && close_byte > i + ticks
            {
                let close_u16 = u16_pos + ticks + utf16_len(&slice[i + ticks..close_byte]);
                out.push(u16_pos..u16_pos + ticks);
                out.push(close_u16..close_u16 + ticks);
                u16_pos = close_u16 + ticks;
                i = close_byte + ticks;
                continue;
            }
            u16_pos += ticks;
            i += ticks;
            continue;
        }
        // Inline link `[label](dest)`.
        if b == b'[' {
            let mut bracket_depth = 0i32;
            let mut j = i + 1;
            let mut mid_byte = None;
            while j + 1 < bytes.len() {
                match bytes[j] {
                    b'\\' => {
                        j += 2;
                        continue;
                    }
                    b'[' => bracket_depth += 1,
                    b']' => {
                        if bracket_depth == 0 && bytes[j + 1] == b'(' {
                            mid_byte = Some(j);
                            break;
                        }
                        bracket_depth = (bracket_depth - 1).max(0);
                    }
                    _ => {}
                }
                j += 1;
            }
            if let Some(mid) = mid_byte
                && let Some(end_byte) = find_link_dest_end(slice, mid + 1)
            {
                let label = &slice[i + 1..mid];
                let mid_u16 = u16_pos + 1 + utf16_len(label);
                let end_u16 = mid_u16 + utf16_len(&slice[mid..end_byte]);
                out.push(u16_pos..u16_pos + 1);
                collect_inner_delim_ranges_u16(label, u16_pos + 1, depth + 1, out);
                out.push(mid_u16..end_u16);
                u16_pos = end_u16;
                i = end_byte;
                continue;
            }
        }
        // Underline `<u>...</u>`.
        if slice[i..].starts_with("<u>")
            && let Some(rel_close) = slice[i + 3..].find("</u>")
            && rel_close > 0
        {
            let inner = &slice[i + 3..i + 3 + rel_close];
            let close_u16 = u16_pos + 3 + utf16_len(inner);
            out.push(u16_pos..u16_pos + 3);
            collect_inner_delim_ranges_u16(inner, u16_pos + 3, depth + 1, out);
            out.push(close_u16..close_u16 + 4);
            u16_pos = close_u16 + 4;
            i = i + 3 + rel_close + 4;
            continue;
        }
        // Symmetric 2-char markers `**`, `~~`, `==`.
        let mut matched_sym = false;
        for marker in ["**", "~~", "=="] {
            if slice[i..].starts_with(marker)
                && let Some(rel_close) = slice[i + 2..].find(marker)
                && rel_close > 0
            {
                let inner = &slice[i + 2..i + 2 + rel_close];
                if !inner.starts_with(char::is_whitespace) && !inner.ends_with(char::is_whitespace)
                {
                    let close_u16 = u16_pos + 2 + utf16_len(inner);
                    out.push(u16_pos..u16_pos + 2);
                    collect_inner_delim_ranges_u16(inner, u16_pos + 2, depth + 1, out);
                    out.push(close_u16..close_u16 + 2);
                    u16_pos = close_u16 + 2;
                    i = i + 2 + rel_close + 2;
                    matched_sym = true;
                    break;
                }
            }
        }
        if matched_sym {
            continue;
        }
        let ch = slice[i..].chars().next().unwrap();
        u16_pos += ch.len_utf16();
        i += ch.len_utf8();
    }
}

/// Compute UTF-16 delimiter sub-ranges (relative to `raw`) for visual syntax styling,
/// covering both peeled outer wrappers and any nested inner syntax tokens, plus the
/// interior body range strictly inside closed outer delimiters.
fn compute_delim_and_body_ranges_u16(
    raw: &str,
    hint: RevealedStyleHint,
) -> (Vec<Range<usize>>, Option<Range<usize>>) {
    let (mut out, slice, left_u16, right_u16, inside_code) =
        compute_outer_delim_ranges_u16(raw, hint);
    let body_range = if !out.is_empty() && left_u16 < right_u16 {
        Some(left_u16..right_u16)
    } else {
        None
    };
    if !inside_code && !slice.is_empty() {
        collect_inner_delim_ranges_u16(slice, left_u16, 0, &mut out);
        out.sort_by_key(|r| r.start);
    }
    (out, body_range)
}

/// Locate the byte index of `](` separating link text and destination in `[...](...)`.
fn find_link_middle(s: &str) -> Option<usize> {
    if !s.starts_with('[') || !s.ends_with(')') {
        return None;
    }
    let bytes = s.as_bytes();
    let mut depth = 0i32;
    let mut i = 1usize;
    while i + 1 < bytes.len() {
        match bytes[i] {
            b'\\' => {
                i += 2;
                continue;
            }
            b'[' => depth += 1,
            b']' => {
                if depth == 0 && bytes[i + 1] == b'(' {
                    return Some(i);
                }
                depth = (depth - 1).max(0);
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Compute how many leading UTF-16 outer syntax delimiter characters precede the
/// visible text inside `raw` (used as fallback when mapping carets into/out of reveal).
fn leading_delimiter_u16(raw: &str, hint: RevealedStyleHint) -> usize {
    let (delims, _, _, _, _) = compute_outer_delim_ranges_u16(raw, hint);
    let mut cursor = 0usize;
    for r in delims {
        if r.start == cursor {
            cursor = r.end;
        } else {
            break;
        }
    }
    cursor
}

fn u16_to_byte_offset(s: &str, target_u16: usize) -> usize {
    let mut acc = 0usize;
    for (idx, ch) in s.char_indices() {
        if acc >= target_u16 {
            return idx;
        }
        acc += ch.len_utf16();
    }
    s.len()
}

/// Build an exact child-by-child UTF-16 offset map between `stripped` text nodes
/// and their serialized Markdown string `raw`, skipping closing delimiters (`](...)`,
/// closing backticks, `</u>`) between children so subsequent children never false-match
/// inside link URLs or syntax tokens.
fn build_reveal_segment_map(stripped: &[Node], raw: &str, open_u16: usize) -> Vec<RevealSegment> {
    let mut segments = Vec::with_capacity(stripped.len());
    let mut raw_byte = u16_to_byte_offset(raw, open_u16);
    let mut raw_u16 = open_u16;
    let mut orig_u16 = 0usize;

    for (idx, node) in stripped.iter().enumerate() {
        let Some(txt) = node.text() else {
            return Vec::new();
        };
        let txt_u16 = utf16_len(txt);
        let Some(rel) = raw[raw_byte..].find(txt) else {
            return Vec::new();
        };
        let seg_raw_start = raw_u16 + utf16_len(&raw[raw_byte..raw_byte + rel]);
        let seg_raw_end = seg_raw_start + txt_u16;
        segments.push(RevealSegment {
            orig_start: orig_u16,
            orig_end: orig_u16 + txt_u16,
            raw_start: seg_raw_start,
            raw_end: seg_raw_end,
            mark_count: node.marks().len(),
        });
        raw_byte += rel + txt.len();
        raw_u16 = seg_raw_end;
        orig_u16 += txt_u16;

        let next_marks = stripped.get(idx + 1).map(|n| n.marks()).unwrap_or(&[]);
        // Advance past closing backticks when exiting an inline `code` span.
        let ended_code = node.marks().iter().any(|m| m.ty().name() == "code")
            && !next_marks.iter().any(|m| m.ty().name() == "code");
        if ended_code {
            let skip_ws = usize::from(raw[raw_byte..].starts_with(" `"));
            let ticks = raw[raw_byte + skip_ws..]
                .bytes()
                .take_while(|&b| b == b'`')
                .count();
            if ticks > 0 {
                let adv = skip_ws + ticks;
                raw_byte += adv;
                raw_u16 += adv;
            }
        }
        // Advance past `</u>` when exiting an `underline` span.
        let ended_underline = node.marks().iter().any(|m| m.ty().name() == "underline")
            && !next_marks.iter().any(|m| m.ty().name() == "underline");
        if ended_underline && raw[raw_byte..].starts_with("</u>") {
            raw_byte += 4;
            raw_u16 += 4;
        }
        // Advance past `](url)` when exiting a `link` span so later children cannot
        // match text inside the link destination.
        let ended_link = node
            .marks()
            .iter()
            .find(|m| m.ty().name() == "link")
            .is_some_and(|lm| !next_marks.contains(lm));
        if ended_link
            && raw[raw_byte..].starts_with("](")
            && let Some(dest_end) = find_link_dest_end(&raw[raw_byte..], 1)
        {
            raw_u16 += utf16_len(&raw[raw_byte..raw_byte + dest_end]);
            raw_byte += dest_end;
        }
    }
    segments
}

fn map_orig_to_raw(
    segments: &[RevealSegment],
    orig_u16: usize,
    open_u16: usize,
    raw_u16_len: usize,
) -> usize {
    if segments.is_empty() {
        return (open_u16 + orig_u16).min(raw_u16_len);
    }
    if let Some(seg) = segments
        .iter()
        .find(|s| orig_u16 > s.orig_start && orig_u16 < s.orig_end)
    {
        return (seg.raw_start + (orig_u16 - seg.orig_start)).min(raw_u16_len);
    }
    let left = segments.iter().find(|s| s.orig_end == orig_u16);
    let right = segments.iter().find(|s| s.orig_start == orig_u16);
    let mapped = match (left, right) {
        (Some(l), Some(r)) => {
            if l.mark_count <= r.mark_count {
                l.raw_end
            } else {
                r.raw_start
            }
        }
        (Some(l), None) => l.raw_end,
        (None, Some(r)) => r.raw_start,
        (None, None) => open_u16 + orig_u16,
    };
    mapped.min(raw_u16_len)
}

fn map_raw_to_orig(
    segments: &[RevealSegment],
    raw_rel_u16: usize,
    open_u16: usize,
    orig_len: usize,
) -> usize {
    if segments.is_empty() {
        return raw_rel_u16.saturating_sub(open_u16).min(orig_len);
    }
    if raw_rel_u16 <= segments[0].raw_start {
        return 0;
    }
    for seg in segments {
        if raw_rel_u16 < seg.raw_start {
            return seg.orig_start.min(orig_len);
        }
        if raw_rel_u16 <= seg.raw_end {
            return (seg.orig_start + (raw_rel_u16 - seg.raw_start)).min(orig_len);
        }
    }
    orig_len
}

/// Serialize a single unwrapped inline `Fragment` (already stripped of `outer_marks`)
/// into minimal inline Markdown source, verifying round-trip fidelity per `serialize_block`
/// contract and falling back to full escaping (`minimal = false`) if literal syntax tokens
/// such as `==` or `$` would otherwise re-parse as formatting marks.
fn serialize_inline_fragment(
    markdown: &crate::rich_editor::formats::MarkdownFormat,
    schema: &crate::rich_editor::model::Schema,
    fragment: &Fragment,
) -> Option<String> {
    let para_ty = schema.node_type("paragraph")?;
    let para = para_ty
        .create_checked(None, fragment.clone(), Vec::new())
        .ok()?;
    let raw = markdown.serialize_block(&para, true);
    let trimmed = raw.trim_end_matches(['\r', '\n']);
    if trimmed.is_empty() || trimmed.contains('\n') {
        return None;
    }
    if parse_inline_markdown_fragment(markdown, schema, trimmed, &[]) == *fragment {
        return Some(trimmed.to_owned());
    }
    let escaped = markdown.serialize_block(&para, false);
    let escaped_trimmed = escaped.trim_end_matches(['\r', '\n']);
    if !escaped_trimmed.is_empty()
        && !escaped_trimmed.contains('\n')
        && parse_inline_markdown_fragment(markdown, schema, escaped_trimmed, &[]) == *fragment
    {
        return Some(escaped_trimmed.to_owned());
    }
    Some(trimmed.to_owned())
}

/// Parse an edited inline Markdown string back into inline ProseMirror nodes,
/// shielding against accidental block triggers (e.g. `1. `, `- `, `# `, `> `)
/// via an ASCII sentinel prefix `"p "` that is stripped from the resulting paragraph.
fn parse_inline_markdown_fragment(
    markdown: &crate::rich_editor::formats::MarkdownFormat,
    schema: &crate::rich_editor::model::Schema,
    raw: &str,
    outer_marks: &[Mark],
) -> Fragment {
    if raw.is_empty() {
        return Fragment::empty();
    }
    // Prefix `"p "` prevents CommonMark block starters (`# `, `- `, `1. `, `> `, `---`)
    // and guarantees a whitespace left boundary for left-flanking emphasis delimiters.
    let wrapped = format!("p {raw}");
    let parsed_nodes: Vec<Node> = markdown
        .parse(schema, &wrapped)
        .ok()
        .filter(|doc| doc.child_count() == 1 && doc.child(0).ty().name() == "paragraph")
        .and_then(|doc| {
            let para = doc.child(0);
            let mut nodes = Vec::with_capacity(para.child_count());
            let mut to_strip = 2usize; // UTF-8 & UTF-16 length of `"p "`
            for i in 0..para.child_count() {
                let child = para.child(i).clone();
                if to_strip > 0 {
                    if let Some(txt) = child.text() {
                        if txt.len() <= to_strip {
                            to_strip -= txt.len();
                            continue;
                        }
                        if txt.is_char_boundary(to_strip) {
                            let rest = &txt[to_strip..];
                            to_strip = 0;
                            if !rest.is_empty() {
                                nodes.push(schema.text(rest, child.marks().to_vec()));
                            }
                            continue;
                        }
                    }
                    return None;
                }
                nodes.push(child);
            }
            (to_strip == 0).then_some(nodes)
        })
        .unwrap_or_else(|| vec![schema.text(raw, Vec::new())]);

    if outer_marks.is_empty() {
        return Fragment::from(parsed_nodes);
    }

    let with_outer: Vec<Node> = parsed_nodes
        .into_iter()
        .map(|node| {
            let mut marks = node.marks().to_vec();
            for om in outer_marks {
                // Respect schema mark exclusions (e.g. do not layer bold/italic onto code
                // if the schema excludes them).
                let excluded = marks.iter().any(|existing| {
                    existing.ty().excludes(om.ty()) || om.ty().excludes(existing.ty())
                });
                if !excluded {
                    marks = om.add_to_set(&marks);
                }
            }
            node.mark(marks)
        })
        .collect();
    Fragment::from(with_outer)
}

impl ProseEngine {
    pub fn inline_reveal_enabled(&self) -> bool {
        self.inline_reveal_enabled
    }

    /// Enable or disable Typora-style local inline Markdown source reveal.
    /// Disabling immediately commits any active revealed span cleanly.
    pub fn set_inline_reveal(&mut self, enabled: bool) {
        if self.inline_reveal_enabled == enabled {
            return;
        }
        self.inline_reveal_enabled = enabled;
        if !enabled {
            self.commit_inline_reveal();
        }
    }

    /// Whether an inline mark is currently unwrapped into raw Markdown source.
    pub fn has_inline_reveal(&self) -> bool {
        self.inline_reveal.is_some()
    }

    /// Zero-allocation document UTF-16 range of the active inline reveal span,
    /// used by `prose_view` to skip highlight construction on non-intersecting blocks.
    pub fn inline_reveal_range(&self) -> Option<Range<usize>> {
        let state = self.inline_reveal.as_ref()?;
        let max = self.state.doc().content().size();
        let from = state.from.min(max);
        let to = state.to.min(max);
        (from < to).then_some(from..to)
    }

    /// Active reveal syntax-delimiter highlight ranges for `prose_view`.
    pub fn inline_reveal_highlight(&self) -> Option<InlineRevealHighlight> {
        let state = self.inline_reveal.as_ref()?;
        let doc = self.state.doc();
        let max = doc.content().size();
        let from = state.from.min(max);
        let to = state.to.min(max);
        if from >= to {
            return None;
        }
        let raw = doc.text_between(from, to, None, None);
        let (raw_delims, raw_body) = compute_delim_and_body_ranges_u16(&raw, state.hint);
        let delims = raw_delims
            .into_iter()
            .map(|r| (from + r.start).min(to)..(from + r.end).min(to))
            .filter(|r| r.start < r.end)
            .collect();
        let body_range = raw_body
            .map(|r| (from + r.start).min(to)..(from + r.end).min(to))
            .filter(|r| r.start < r.end);
        Some(InlineRevealHighlight {
            range: from..to,
            body_range,
            delims,
            body_hint: state.hint,
        })
    }

    /// Build a canonical document tree reflecting any active inline reveal edits
    /// (used by `write_markdown()` so saves/snapshots never leak unparsed reveal
    /// state when untouched and always save the latest parsed edits when modified).
    pub(super) fn canonical_doc_for_markdown(&self) -> Option<Node> {
        let state = self.inline_reveal.as_ref()?;
        if !state.edited {
            return Some(state.doc_before.clone());
        }
        // Build the live raw text excluding any transient IME preedit if present.
        let (doc, raw_to) = match &self.preedit_saved {
            Some(saved) => (
                &saved.doc_before,
                saved.reveal_to_before.unwrap_or(state.to),
            ),
            None => (self.state.doc(), state.to),
        };
        let max = doc.content().size();
        let from = state.from.min(max);
        let to = raw_to.max(from).min(max);
        let raw = if from < to {
            doc.text_between(from, to, None, None)
        } else {
            String::new()
        };
        let frag = parse_inline_markdown_fragment(
            &self.markdown,
            self.state.schema(),
            &raw,
            &state.outer_marks,
        );
        // Apply onto `doc_before` using `orig_from..orig_to` so untouched blocks keep Arc identity.
        let base_doc = &state.doc_before;
        let orig_from = state.orig_from.min(base_doc.content().size());
        let orig_to = state.orig_to.min(base_doc.content().size());
        if let Ok(replaced) = base_doc.replace(orig_from, orig_to, &Slice::new(frag, 0, 0)) {
            return Some(replaced);
        }
        let mut tr = self.state.tr();
        tr.set_add_to_history(false);
        let _ = tr.replace_with(from, to, Fragment::empty());
        Some(tr.doc().clone())
    }

    /// Adjust the active reveal span bounds when transient IME preedit inserts or
    /// removes characters inside it.
    pub(super) fn adjust_inline_reveal_for_preedit(&mut self, from: usize, delta: isize) {
        if let Some(state) = self.inline_reveal.as_mut()
            && from >= state.from
            && from <= state.to
        {
            state.to = state.to.saturating_add_signed(delta).max(state.from);
        }
    }

    /// True if the current selection lies completely inside the active reveal span.
    pub(super) fn selection_inside_inline_reveal(&self) -> bool {
        let Some(state) = self.inline_reveal.as_ref() else {
            return false;
        };
        let sel = self.state.selection();
        sel.from() >= state.from && sel.to() <= state.to
    }

    /// True when typing `text` at a collapsed caret sitting on the OUTER boundary
    /// (`state.from` or `state.to`) of a syntactically closed revealed span (e.g.
    /// `` `hooks.rs`| `` or `|**bold**`) should first collapse the reveal and insert
    /// outside the mark instead of stretching the revealed span/code pill.
    pub(super) fn should_commit_reveal_before_insert(&self, text: &str) -> bool {
        let Some(state) = self.inline_reveal.as_ref() else {
            return false;
        };
        let sel = self.state.selection();
        if !sel.empty() {
            return false;
        }
        let pos = sel.from();
        if pos != state.from && pos != state.to {
            return false;
        }
        let doc = self.state.doc();
        let max = doc.content().size();
        let from = state.from.min(max);
        let to = state.to.min(max);
        if from >= to {
            return true;
        }
        let raw = doc.text_between(from, to, None, None);
        let (outer_delims, _, _, _, _) = compute_outer_delim_ranges_u16(&raw, state.hint);
        if outer_delims.is_empty() {
            // User mid-edit removed an outer delimiter (e.g. backspaced closing `` ` ``):
            // keep editing inside reveal so they can finish typing/reclosing.
            return false;
        }
        // Let single-char delimiter upgrades stay inside reveal (e.g. `*text*` + `*` -> `**text**`).
        if text.len() == 1 {
            let ch = text.as_bytes()[0];
            let is_delim_upgrade = (ch == b'*' && raw.starts_with('*') && raw.ends_with('*'))
                || (ch == b'_' && raw.starts_with('_') && raw.ends_with('_'))
                || (ch == b'`' && raw.starts_with('`') && raw.ends_with('`'))
                || (ch == b'~' && raw.starts_with('~') && raw.ends_with('~'))
                || (ch == b'=' && raw.starts_with('=') && raw.ends_with('='));
            if is_delim_upgrade {
                return false;
            }
        }
        true
    }

    /// When `inline_reveal` mode is active and a collapsed caret sits at the closing edge
    /// of any revealable inline mark (`bold`, `italic`, `strike`, `underline`, `highlight`,
    /// `code`, `link`) with no explicit user-toggled `stored_marks`, strip those ended marks
    /// on `tr` so typing, pasting, or IME composition outside a closed inline style block
    /// never inherits or stretches it (while preserving marks that continue onto `node_after`).
    pub(super) fn strip_ended_revealable_marks_at_boundary(
        &self,
        pos: usize,
        tr: &mut crate::rich_editor::state::Transaction,
    ) {
        if !self.inline_reveal_enabled
            || self.inline_reveal.is_some()
            || self.state.stored_marks().is_some()
            || self.in_code_block()
        {
            return;
        }
        let Ok(rpos) = self.state.doc().resolve(pos) else {
            return;
        };
        if !rpos.parent().inline_content() {
            return;
        }
        let Some(before) = rpos.node_before().filter(|n| n.is_text()) else {
            return;
        };
        let after_node = rpos.node_after().filter(|n| n.is_text());
        let after_marks = after_node.as_ref().map(|n| n.marks()).unwrap_or(&[]);
        let mut ended_any = false;
        let mut kept: Vec<Mark> = Vec::with_capacity(before.marks().len());
        for m in before.marks() {
            if is_revealable_mark(m) && !after_marks.contains(m) {
                ended_any = true;
            } else {
                kept.push(m.clone());
            }
        }
        if ended_any {
            tr.set_stored_marks(Some(kept));
        }
    }

    /// Attempt to open inline source reveal for the tightest revealable mark
    /// containing collapsed caret `pos`. `prev_pos` enables stepping into 1-char marks.
    pub(super) fn try_open_inline_reveal_at(
        &mut self,
        pos: usize,
        prev_pos: Option<usize>,
    ) -> bool {
        if !self.inline_reveal_enabled
            || self.inline_reveal.is_some()
            || self.preedit.is_some()
            || self.in_code_block()
        {
            return false;
        }
        let doc = self.state.doc().clone();
        let Ok(rpos) = doc.resolve(pos) else {
            return false;
        };
        if !rpos.parent().inline_content() {
            return false;
        }
        let parent = rpos.parent();
        let block_start = rpos.start(rpos.depth);
        let rel_pos = rpos.parent_offset;

        // Collect candidate revealable marks from adjacent text nodes at `rel_pos`.
        let mut candidates: Vec<Mark> = Vec::new();
        for node_opt in [rpos.node_before(), rpos.node_after()] {
            if let Some(node) = node_opt
                && node.is_text()
            {
                for m in node.marks() {
                    if is_revealable_mark(m) && !candidates.contains(m) {
                        candidates.push(m.clone());
                    }
                }
            }
        }
        if candidates.is_empty() {
            return false;
        }

        // Compute contiguous extent `[s, e)` for each candidate and keep those where
        // `rel_pos` is strictly inside `(s, e)` — or stepped directly across a 1-char mark.
        let mut eligible: Vec<(usize, usize, Mark)> = Vec::new();
        for m in candidates {
            let Some((s, e)) = mark_extent_in_block(parent, rel_pos, &m) else {
                continue;
            };
            if s >= e {
                continue;
            }
            let strictly_inside = rel_pos > s && rel_pos < e;
            let stepped_across_edges = prev_pos.is_some_and(|prev| {
                let prev_rel = prev.saturating_sub(block_start);
                (prev >= block_start)
                    && ((prev_rel == e && rel_pos == s) || (prev_rel == s && rel_pos == e))
            });
            let stepped_single_grapheme = stepped_across_edges
                && (e - s == 1
                    || doc
                        .text_between(block_start + s, block_start + e, None, None)
                        .graphemes(true)
                        .count()
                        == 1);
            if strictly_inside || stepped_single_grapheme {
                eligible.push((s, e, m));
            }
        }
        if eligible.is_empty() {
            return false;
        }

        // Pick the tightest (shortest) eligible mark extent so nested spans like
        // `**bold [drawer](drawer:id) tail**` reveal `[drawer](drawer:id)` cleanly
        // when inside the link while keeping outer `bold` intact.
        let Some(min_len) = eligible.iter().map(|(s, e, _)| e - s).min() else {
            return false;
        };
        let Some((target_s, target_e)) = eligible
            .iter()
            .find(|(s, e, _)| e - s == min_len)
            .map(|(s, e, _)| (*s, *e))
        else {
            return false;
        };

        let orig_from = block_start + target_s;
        let orig_to = block_start + target_e;
        let Ok(orig_slice) = doc.slice(orig_from, orig_to, false) else {
            return false;
        };
        if orig_slice.open_start != 0 || orig_slice.open_end != 0 {
            return false;
        }
        // Only reveal pure text-node spans (never unwrap across inline image atoms or hardBreaks).
        if orig_slice.content.child_count() == 0
            || !(0..orig_slice.content.child_count()).all(|i| orig_slice.content.child(i).is_text())
        {
            return false;
        }

        // Identify strictly wider outer marks common to EVERY node in the slice
        // (and extending strictly beyond `target_s..target_e`), so we strip them
        // before serializing and keep them attached to the revealed text node.
        let first_marks = orig_slice.content.child(0).marks();
        let mut outer_marks: Vec<Mark> = Vec::new();
        for m in first_marks {
            let in_all = (0..orig_slice.content.child_count())
                .all(|i| orig_slice.content.child(i).marks().contains(m));
            if !in_all {
                continue;
            }
            if is_revealable_mark(m) {
                if let Some((ms, me)) = mark_extent_in_block(parent, rel_pos, m)
                    && (ms < target_s || me > target_e)
                {
                    outer_marks.push(m.clone());
                }
            } else {
                // Non-revealable marks (e.g. `textStyle` color) stay attached outside.
                outer_marks.push(m.clone());
            }
        }

        // Strip `outer_marks` from the inner fragment before serializing to Markdown.
        let mut stripped_nodes: Vec<Node> = Vec::with_capacity(orig_slice.content.child_count());
        let mut unwrapped_marks: Vec<Mark> = Vec::new();
        for i in 0..orig_slice.content.child_count() {
            let child = orig_slice.content.child(i);
            let inner_marks: Vec<Mark> = child
                .marks()
                .iter()
                .filter(|m| !outer_marks.contains(*m))
                .cloned()
                .collect();
            for m in &inner_marks {
                if !unwrapped_marks.contains(m) {
                    unwrapped_marks.push(m.clone());
                }
            }
            stripped_nodes.push(child.clone().mark(inner_marks));
        }
        if unwrapped_marks.is_empty() || unwrapped_marks.iter().any(is_reference_link_mark) {
            return false;
        }

        let common_unwrapped_marks: Vec<Mark> = stripped_nodes
            .first()
            .map(|first| {
                first
                    .marks()
                    .iter()
                    .filter(|m| stripped_nodes[1..].iter().all(|n| n.marks().contains(*m)))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();

        let inner_frag = Fragment::from(stripped_nodes.clone());
        let Some(raw) = serialize_inline_fragment(&self.markdown, self.state.schema(), &inner_frag)
        else {
            return false;
        };
        let hint = style_hint_from_marks(&common_unwrapped_marks);
        let raw_u16 = utf16_len(&raw);
        let open_u16 = leading_delimiter_u16(&raw, hint);
        let segments = build_reveal_segment_map(&stripped_nodes, &raw, open_u16);
        let inner_offset = pos.saturating_sub(orig_from);
        let raw_caret_rel = map_orig_to_raw(&segments, inner_offset, open_u16, raw_u16);
        let new_caret = (orig_from + raw_caret_rel).min(orig_from + raw_u16);

        let schema = self.state.schema().clone();
        let revealed_node = schema.text(&raw, outer_marks.clone());
        let mut tr = self.state.tr();
        tr.set_add_to_history(false);
        if tr
            .replace_with(orig_from, orig_to, Fragment::from(revealed_node))
            .is_err()
        {
            return false;
        }
        let max = tr.doc().content().size();
        let sel = TextSelection::create(tr.doc(), new_caret.min(max), Some(new_caret.min(max)));
        tr.set_selection(sel);
        tr.set_stored_marks(Some(outer_marks.clone()));
        if !self.apply_preedit(tr) {
            return false;
        }
        self.inline_reveal = Some(InlineRevealState {
            from: orig_from,
            to: orig_from + raw_u16,
            orig_from,
            orig_to,
            orig_slice,
            doc_before: doc,
            orig_raw: raw,
            segments,
            outer_marks,
            edited: false,
            local_undo: Vec::new(),
            local_redo: Vec::new(),
            hint,
        });
        true
    }

    /// Collapse an active inline reveal back into rendered ProseMirror marks,
    /// mapping an optional `(anchor, head)` selection from the revealed document
    /// into the post-commit document.
    pub(super) fn commit_inline_reveal_with_target(
        &mut self,
        target: Option<(usize, usize)>,
    ) -> Option<(usize, usize)> {
        self.cancel_preedit();
        let state = self.inline_reveal.take()?;
        let cur_doc = self.state.doc();
        let cur_max = cur_doc.content().size();
        let cur_from = state.from.min(cur_max);
        let cur_to = state.to.min(cur_max);
        let cur_sel = self.state.selection();
        let (target_a, target_h) = target.unwrap_or((cur_sel.anchor(), cur_sel.head()));

        let raw = if cur_from < cur_to {
            cur_doc.text_between(cur_from, cur_to, None, None)
        } else {
            String::new()
        };
        let open_u16 = leading_delimiter_u16(&raw, state.hint);
        let unchanged = !state.edited || raw == state.orig_raw;

        if unchanged {
            // Zero-history, zero-dirty exact restoration of the original slice.
            let orig_len = state.orig_slice.content.size();
            let segments = state.segments;
            let outer_marks = state.outer_marks;
            let mut tr = self.state.tr();
            tr.set_add_to_history(false);
            if tr.replace(cur_from, cur_to, state.orig_slice).is_err() {
                let _ = tr.replace_with(0, cur_max, state.doc_before.content().clone());
            }
            let new_to = cur_from + orig_len;
            let map_pos = |p: usize| -> usize {
                if p <= cur_from {
                    p
                } else if p >= cur_to {
                    new_to + (p - cur_to)
                } else {
                    let inner = map_raw_to_orig(&segments, p - cur_from, open_u16, orig_len);
                    (cur_from + inner).min(new_to)
                }
            };
            let max = tr.doc().content().size();
            let ma = map_pos(target_a).min(max);
            let mh = map_pos(target_h).min(max);
            tr.set_selection(TextSelection::create(tr.doc(), ma, Some(mh)));
            // Keep outer marks (empty for top-level reveals) when collapsing at either
            // outer edge so typing right before or after exiting never bleeds the inner mark.
            if ma == mh && target.is_none() && (target_h <= cur_from || target_h >= cur_to) {
                tr.set_stored_marks(Some(outer_marks));
            }
            let _ = self.apply_preedit(tr);
            return Some((ma, mh));
        }

        // Edited: parse raw Markdown back into inline nodes, restore the original
        // slice non-historically, then commit the real replacement as ONE clean
        // undoable transaction so Ctrl+Z / Ctrl+Shift+Z round-trip cleanly.
        let parsed_frag = parse_inline_markdown_fragment(
            &self.markdown,
            self.state.schema(),
            &raw,
            &state.outer_marks,
        );
        let new_len = parsed_frag.size();

        // Step 1: Non-history restore to `orig_slice` so the history plugin's
        // inverse step records `parsed_frag -> orig_slice` accurately.
        let mut restore_tr = self.state.tr();
        restore_tr.set_add_to_history(false);
        if restore_tr
            .replace(cur_from, cur_to, state.orig_slice)
            .is_err()
        {
            let _ = restore_tr.replace_with(0, cur_max, state.doc_before.content().clone());
        }
        let _ = self.apply_preedit(restore_tr);

        // Step 2: Single clean history transaction applying `parsed_frag`.
        let orig_end =
            (cur_from + (state.orig_to - state.orig_from)).min(self.state.doc().content().size());
        let mut commit_tr = self.state.tr();
        commit_tr.set_origin(TransactionOrigin::Input);
        let _ = commit_tr.replace_with(cur_from, orig_end, parsed_frag);

        let new_to = cur_from + new_len;
        let map_pos = |p: usize| -> usize {
            if p <= cur_from {
                p
            } else if p >= cur_to {
                new_to + (p - cur_to)
            } else {
                let inner = p.saturating_sub(cur_from + open_u16);
                (cur_from + inner).min(new_to)
            }
        };
        let max = commit_tr.doc().content().size();
        let ma = map_pos(target_a).min(max);
        let mh = map_pos(target_h).min(max);
        commit_tr.set_selection(TextSelection::create(commit_tr.doc(), ma, Some(mh)));
        if ma == mh && target.is_none() && (target_h <= cur_from || target_h >= cur_to) {
            commit_tr.set_stored_marks(Some(state.outer_marks));
        }
        self.apply(commit_tr);
        self.close_history();
        Some((ma, mh))
    }

    /// Collapse any active inline source reveal back into rendered formatting.
    /// Returns `true` if a revealed span was active and collapsed.
    pub fn commit_inline_reveal(&mut self) -> bool {
        self.commit_inline_reveal_with_target(None).is_some()
    }

    /// Collapse any active inline source reveal while mapping caller-supplied
    /// document positions from the pre-commit revealed tree into the post-commit tree.
    pub(super) fn commit_inline_reveal_mapping(&mut self, positions: &mut [usize]) -> bool {
        self.cancel_preedit();
        let Some(state) = self.inline_reveal.as_ref() else {
            return false;
        };
        let cur_doc = self.state.doc();
        let pre_len = cur_doc.content().size();
        let cur_from = state.from.min(pre_len);
        let cur_to = state.to.min(pre_len);
        let raw = if cur_from < cur_to {
            cur_doc.text_between(cur_from, cur_to, None, None)
        } else {
            String::new()
        };
        let open_u16 = leading_delimiter_u16(&raw, state.hint);
        let unchanged_segments = if !state.edited || raw == state.orig_raw {
            state.segments.clone()
        } else {
            Vec::new()
        };
        if self.commit_inline_reveal_with_target(None).is_none() {
            return false;
        }
        let post_len = self.state.doc().content().size();
        let delta = (post_len as isize) - (pre_len as isize);
        let new_to = cur_to.saturating_add_signed(delta).max(cur_from);
        let new_span_len = new_to.saturating_sub(cur_from);
        for p in positions.iter_mut() {
            let v = *p;
            *p = if v <= cur_from {
                v
            } else if v >= cur_to {
                new_to + (v - cur_to)
            } else {
                let inner =
                    map_raw_to_orig(&unchanged_segments, v - cur_from, open_u16, new_span_len);
                (cur_from + inner).min(new_to)
            }
            .min(post_len);
        }
        true
    }

    /// Capture current revealed raw text + relative selection onto `local_undo`.
    fn push_reveal_undo_snapshot(&mut self) {
        let Some(state) = self.inline_reveal.as_ref() else {
            return;
        };
        let doc = self.state.doc();
        let max = doc.content().size();
        let from = state.from.min(max);
        let to = state.to.min(max);
        let text = if from < to {
            doc.text_between(from, to, None, None)
        } else {
            String::new()
        };
        let sel = self.state.selection();
        let snap = LocalSnapshot {
            text,
            anchor_rel: sel.anchor().saturating_sub(from),
            head_rel: sel.head().saturating_sub(from),
        };
        if let Some(state) = self.inline_reveal.as_mut() {
            if state.local_undo.len() >= MAX_LOCAL_UNDO {
                state.local_undo.remove(0);
            }
            state.local_undo.push(snap);
            state.local_redo.clear();
        }
    }

    /// Insert text while the selection lies inside an active inline reveal span.
    pub(super) fn reveal_insert_text(&mut self, text: &str) -> bool {
        if !self.selection_inside_inline_reveal() {
            return false;
        }
        let sel = self.state.selection();
        let (sel_from, sel_to) = (sel.from(), sel.to());
        let ins_u16 = utf16_len(text);
        let del_u16 = sel_to - sel_from;
        let outer_marks = self
            .inline_reveal
            .as_ref()
            .map(|s| s.outer_marks.clone())
            .unwrap_or_default();

        self.push_reveal_undo_snapshot();
        let schema = self.state.schema().clone();
        let node = schema.text(text, outer_marks.clone());
        let mut tr = self.state.tr();
        tr.set_add_to_history(false);
        if tr
            .replace_with(sel_from, sel_to, Fragment::from(node))
            .is_err()
        {
            return false;
        }
        let next_pos = (sel_from + ins_u16).min(tr.doc().content().size());
        tr.set_selection(TextSelection::create(tr.doc(), next_pos, Some(next_pos)));
        tr.set_stored_marks(Some(outer_marks));
        if !self.apply_preedit(tr) {
            return false;
        }
        let mut mark_dirty = false;
        if let Some(state) = self.inline_reveal.as_mut() {
            state.to = state.to + ins_u16 - del_u16;
            let live_raw = self
                .state
                .doc()
                .text_between(state.from, state.to, None, None);
            state.edited = live_raw != state.orig_raw;
            mark_dirty = true;
        }
        if mark_dirty {
            self.committed_revision += 1;
            self.cached_markdown = None;
        }
        true
    }

    /// Delete a range `[del_from, del_to)` strictly inside the active inline reveal span.
    pub(super) fn reveal_delete_range(&mut self, del_from: usize, del_to: usize) -> bool {
        let Some(state) = self.inline_reveal.as_ref() else {
            return false;
        };
        if del_from >= del_to || del_from < state.from || del_to > state.to {
            return false;
        }
        let del_u16 = del_to - del_from;
        let outer_marks = state.outer_marks.clone();
        self.push_reveal_undo_snapshot();
        let mut tr = self.state.tr();
        tr.set_add_to_history(false);
        if tr.delete(del_from, del_to).is_err() {
            return false;
        }
        let next_pos = del_from.min(tr.doc().content().size());
        tr.set_selection(TextSelection::create(tr.doc(), next_pos, Some(next_pos)));
        tr.set_stored_marks(Some(outer_marks));
        if !self.apply_preedit(tr) {
            return false;
        }
        let became_empty = if let Some(state) = self.inline_reveal.as_mut() {
            state.to = state.to.saturating_sub(del_u16).max(state.from);
            let live_raw = if state.from < state.to {
                self.state
                    .doc()
                    .text_between(state.from, state.to, None, None)
            } else {
                String::new()
            };
            state.edited = live_raw != state.orig_raw;
            state.from == state.to
        } else {
            false
        };
        self.committed_revision += 1;
        self.cached_markdown = None;
        if became_empty {
            self.commit_inline_reveal();
        }
        true
    }

    /// Character-level Undo/Redo inside an actively revealed inline span.
    /// Returns `Some(true)` if handled locally, or `None` if the local stack is
    /// empty and the caller should commit reveal and delegate to document history.
    pub(super) fn try_reveal_history(&mut self, redo: bool) -> Option<bool> {
        let state = self.inline_reveal.as_mut()?;
        let snap = if redo {
            state.local_redo.pop()?
        } else {
            state.local_undo.pop()?
        };
        let from = state.from;
        let to = state.to;
        let outer_marks = state.outer_marks.clone();
        let cur_text = if from < to {
            self.state.doc().text_between(from, to, None, None)
        } else {
            String::new()
        };
        let cur_sel = self.state.selection();
        let current_snap = LocalSnapshot {
            text: cur_text,
            anchor_rel: cur_sel.anchor().saturating_sub(from),
            head_rel: cur_sel.head().saturating_sub(from),
        };
        if let Some(st) = self.inline_reveal.as_mut() {
            if redo {
                st.local_undo.push(current_snap);
            } else {
                st.local_redo.push(current_snap);
            }
        }
        let next_u16 = utf16_len(&snap.text);
        let schema = self.state.schema().clone();
        let frag = if snap.text.is_empty() {
            Fragment::empty()
        } else {
            Fragment::from(schema.text(&snap.text, outer_marks.clone()))
        };
        let mut tr = self.state.tr();
        tr.set_add_to_history(false);
        if tr.replace_with(from, to, frag).is_err() {
            return Some(false);
        }
        let max = tr.doc().content().size();
        let a = (from + snap.anchor_rel).min(max);
        let h = (from + snap.head_rel).min(max);
        tr.set_selection(TextSelection::create(tr.doc(), a, Some(h)));
        tr.set_stored_marks(Some(outer_marks));
        if !self.apply_preedit(tr) {
            return Some(false);
        }
        if let Some(st) = self.inline_reveal.as_mut() {
            st.to = from + next_u16;
            st.edited = snap.text != st.orig_raw;
        }
        self.committed_revision += 1;
        self.cached_markdown = None;
        Some(true)
    }

    /// If `self.inline_reveal` is active and `(anchor, head)` falls outside its
    /// span, collapse it and return the mapped `(anchor, head)`.
    pub(super) fn commit_inline_reveal_if_outside(
        &mut self,
        anchor: usize,
        head: usize,
    ) -> (usize, usize) {
        let outside = self.inline_reveal.as_ref().is_some_and(|st| {
            let lo = anchor.min(head);
            let hi = anchor.max(head);
            lo < st.from || hi > st.to
        });
        if outside {
            self.commit_inline_reveal_with_target(Some((anchor, head)))
                .unwrap_or((anchor, head))
        } else {
            (anchor, head)
        }
    }

    /// True if the active reveal ends at `pos` (used to let `Right` at EOF exit
    /// the revealed span cleanly instead of getting stuck).
    pub(super) fn at_inline_reveal_edge(&self, pos: usize, forward: bool) -> bool {
        self.inline_reveal.as_ref().is_some_and(|st| {
            if forward {
                pos >= st.to
            } else {
                pos <= st.from
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn revealed_engine(md: &str) -> ProseEngine {
        let mut eng = ProseEngine::from_markdown(md);
        eng.set_inline_reveal(true);
        eng
    }

    #[test]
    fn entering_bold_reveals_source_without_dirtying_and_leaving_restores_cleanly() {
        let mut eng = revealed_engine("前**加粗**后");
        let rev0 = eng.committed_revision();
        // Doc pos: 1='前', 2='加', 3='粗', 4='后' -> 3 is strictly inside bold ("加|粗")
        assert!(eng.set_text_selection(3, 3));
        assert!(eng.has_inline_reveal());
        assert_eq!(eng.doc().text_content(), "前**加粗**后");
        // Caret mapped past opening `**` (+2) -> lands exactly between `加` and `粗`.
        assert_eq!(eng.selection().head(), 5);
        // Untouched reveal must NOT mark document dirty or alter canonical Markdown.
        assert_eq!(eng.committed_revision(), rev0);
        assert_eq!(eng.to_markdown().trim(), "前**加粗**后");

        let hl = eng.inline_reveal_highlight().expect("highlight present");
        assert_eq!(hl.range, 2..8);
        assert_eq!(hl.delims, vec![2..4, 6..8]);
        assert!(hl.body_hint.bold);

        // Move caret outside to start of paragraph -> collapses without dirtying or adding undo.
        assert!(eng.set_text_selection(1, 1));
        assert!(!eng.has_inline_reveal());
        assert_eq!(eng.doc().text_content(), "前加粗后");
        assert_eq!(eng.committed_revision(), rev0);
        assert!(!eng.undo());
    }

    #[test]
    fn editing_revealed_bold_and_deleting_delimiters_commits_as_single_undoable_step() {
        let mut eng = revealed_engine("前**加粗**后");
        eng.set_text_selection(3, 3);
        assert!(eng.has_inline_reveal());
        // Caret is at `前**加|粗**后` (pos 5); insert `新`.
        assert!(eng.insert_text("新"));
        assert_eq!(eng.doc().text_content(), "前**加新粗**后");
        // Live save while still revealed serializes the parsed bold result cleanly.
        assert_eq!(eng.to_markdown().trim(), "前**加新粗**后");

        // Move outside to commit reveal.
        eng.set_text_selection(1, 1);
        assert!(!eng.has_inline_reveal());
        assert_eq!(eng.doc().text_content(), "前加新粗后");
        assert_eq!(eng.to_markdown().trim(), "前**加新粗**后");

        // Single undo reverts cleanly back to original bold.
        assert!(eng.undo());
        assert_eq!(eng.to_markdown().trim(), "前**加粗**后");
        assert!(eng.redo());
        assert_eq!(eng.to_markdown().trim(), "前**加新粗**后");

        // Now remove bold delimiters directly by editing raw source.
        eng.set_text_selection(3, 3);
        assert!(eng.has_inline_reveal());
        // Select whole revealed span `**加新粗**` and replace with plain `加新粗`.
        let r = eng.inline_reveal_highlight().unwrap().range;
        eng.set_text_selection(r.start, r.end);
        assert!(eng.has_inline_reveal());
        assert!(eng.insert_text("加新粗"));
        eng.set_text_selection(1, 1);
        assert!(!eng.has_inline_reveal());
        assert_eq!(eng.to_markdown().trim(), "前加新粗后");
        assert!(eng.undo());
        assert_eq!(eng.to_markdown().trim(), "前**加新粗**后");
    }

    #[test]
    fn cjk_punctuation_bold_round_trips_through_inline_reveal() {
        let mut eng = revealed_engine("把**「同领域同行」**放在前面");
        // Click inside `同领域同行`
        eng.set_text_selection(5, 5);
        assert!(eng.has_inline_reveal());
        assert!(eng.doc().text_content().contains("**「同领域同行」**"));
        assert!(eng.insert_text("核心"));
        eng.set_text_selection(1, 1);
        assert!(!eng.has_inline_reveal());
        assert_eq!(eng.to_markdown().trim(), "把**「同领核心域同行」**放在前面");
        // Verify rendered doc has no raw `**` leaked.
        assert!(!eng.doc().text_content().contains("**"));
    }

    #[test]
    fn drawer_and_term_links_skip_reveal_on_direct_click_but_reveal_on_keyboard_entry() {
        let mut eng = revealed_engine("详见[跨场景复盘](drawer:camp-1)与[PE](term:pe)结束");
        // Direct click (`set_text_selection_no_reveal`) on drawer link must NOT expand source.
        assert!(eng.set_text_selection_no_reveal(5, 5));
        assert!(!eng.has_inline_reveal());
        assert_eq!(eng.active_link_href().as_deref(), Some("drawer:camp-1"));

        // Move caret before drawer link and walk right via keyboard arrows -> expands!
        eng.set_text_selection_no_reveal(3, 3);
        assert!(!eng.has_inline_reveal());
        eng.move_horizontal(true, false);
        assert!(eng.has_inline_reveal());
        assert!(
            eng.doc()
                .text_content()
                .contains("[跨场景复盘](drawer:camp-1)")
        );
        let hl = eng.inline_reveal_highlight().expect("link highlight");
        assert!(hl.body_hint.link);
        assert_eq!(hl.delims.len(), 2);

        // Edit label directly inside revealed link and move out.
        assert!(eng.insert_text("新"));
        eng.set_text_selection(1, 1);
        assert!(!eng.has_inline_reveal());
        assert_eq!(
            eng.to_markdown().trim(),
            "详见[跨新场景复盘](drawer:camp-1)与[PE](term:pe)结束"
        );

        // Move right into `[PE](term:pe)` via keyboard -> expands cleanly.
        // Locate `P` offset in live plain text.
        let plain = eng.doc().text_content();
        let pe_u16 = 1 + utf16_len(plain.split("PE").next().unwrap());
        eng.set_text_selection(pe_u16 + 1, pe_u16 + 1);
        assert!(eng.has_inline_reveal());
        assert!(eng.doc().text_content().contains("[PE](term:pe)"));
        eng.commit_inline_reveal();
        assert!(!eng.has_inline_reveal());
        assert_eq!(
            eng.to_markdown().trim(),
            "详见[跨新场景复盘](drawer:camp-1)与[PE](term:pe)结束"
        );
    }

    #[test]
    fn ime_preedit_inside_inline_reveal_preserves_reveal_and_clean_save() {
        let mut eng = revealed_engine("前**中文**后");
        eng.set_text_selection(3, 3);
        assert!(eng.has_inline_reveal());
        eng.set_preedit("ni");
        assert!(eng.has_inline_reveal());
        assert_eq!(eng.doc().text_content(), "前**中ni文**后");
        // Snapshot/save during preedit excludes transient pinyin.
        assert_eq!(eng.to_markdown().trim(), "前**中文**后");
        eng.set_preedit("nihao");
        assert_eq!(eng.doc().text_content(), "前**中nihao文**后");
        assert!(eng.commit_preedit("你好"));
        assert!(eng.has_inline_reveal());
        assert_eq!(eng.doc().text_content(), "前**中你好文**后");
        assert_eq!(eng.to_markdown().trim(), "前**中你好文**后");
        eng.set_text_selection(1, 1);
        assert!(!eng.has_inline_reveal());
        assert_eq!(eng.to_markdown().trim(), "前**中你好文**后");
    }

    #[test]
    fn nested_link_inside_bold_reveals_tightest_mark_and_preserves_outer_bold() {
        let mut eng = revealed_engine("**强调[抽屉](drawer:x)说明**");
        // `强调` = 1..3, `抽屉` = 3..5 -> pos 4 is inside `抽屉`
        eng.set_text_selection(4, 4);
        assert!(eng.has_inline_reveal());
        assert_eq!(eng.doc().text_content(), "强调[抽屉](drawer:x)说明");
        assert!(eng.insert_text("新"));
        eng.set_text_selection(1, 1);
        assert!(!eng.has_inline_reveal());
        let md = eng.to_markdown();
        assert!(md.contains("[抽新屉](drawer:x)"), "got: {md}");
        // Outer bold must remain intact across the entire span.
        let reparsed = ProseEngine::from_markdown(&md);
        assert_eq!(reparsed.doc().text_content(), "强调抽新屉说明");
        let para = reparsed.doc().child(0);
        for i in 0..para.child_count() {
            assert!(
                para.child(i)
                    .marks()
                    .iter()
                    .any(|m| m.ty().name() == "bold"),
                "every segment should retain outer bold: {md}"
            );
        }
    }

    #[test]
    fn local_undo_redo_and_eof_right_exit_work_cleanly() {
        let mut eng = revealed_engine("**abc**");
        eng.set_text_selection(2, 2);
        assert!(eng.has_inline_reveal());
        assert!(eng.insert_text("1"));
        assert!(eng.insert_text("2"));
        assert_eq!(eng.doc().text_content(), "**a12bc**");
        assert!(eng.undo());
        assert_eq!(eng.doc().text_content(), "**a1bc**");
        assert!(eng.undo());
        assert_eq!(eng.doc().text_content(), "**abc**");
        assert!(eng.redo());
        assert_eq!(eng.doc().text_content(), "**a1bc**");

        // Stepping to EOF edge and pressing Right exits reveal cleanly.
        let r = eng.inline_reveal_highlight().unwrap().range;
        eng.set_text_selection(r.end, r.end);
        assert!(eng.has_inline_reveal());
        assert!(eng.move_horizontal(true, false));
        assert!(!eng.has_inline_reveal());
        assert_eq!(eng.to_markdown().trim(), "**a1bc**");
    }

    #[test]
    fn clicking_after_revealed_span_on_same_paragraph_maps_caret_accurately() {
        let mut eng = revealed_engine("前**加粗**后面文字");
        eng.set_text_selection(3, 3);
        assert!(eng.has_inline_reveal());
        // Live revealed text: `前**加粗**后面文字`
        // Indices (1-based content_start=1):
        // 1:'前', 2..8:'**加粗**', 8:'后', 9:'面', 10:'文', 11:'字'
        // Click between `后` and `面` in the live revealed coordinates -> pos 9!
        eng.set_text_selection(9, 9);
        assert!(!eng.has_inline_reveal());
        // Collapsed doc is `前加粗后面文字` (1:'前', 2..4:'加粗', 4:'后', 5:'面') -> caret MUST land at 5!
        assert_eq!(eng.selection().head(), 5);
    }

    #[test]
    fn walking_right_and_left_with_auto_pairs_enabled_never_traps_at_closing_delimiter() {
        // Reproduces exact real-world desktop state (`auto_pairs = true` + `inline_reveal = true`)
        // across inline code, bold, italic, strike, and highlight spans.
        let md = "滚动偏离 `last_virtual_scroll_y >= 120px` 时补触发 **加粗** *斜体* ~~删除~~ ==高亮== 结束";
        let mut eng = revealed_engine(md);
        eng.set_auto_pairs(true);
        let rev0 = eng.committed_revision();

        // Walk strictly from start to end using Right arrow.
        assert!(eng.set_text_selection(1, 1));
        let mut steps = 0usize;
        let mut saw_reveal = false;
        while steps < 200 {
            if eng.has_inline_reveal() {
                saw_reveal = true;
                assert!(eng.inline_reveal_range().is_some());
            }
            let before_head = eng.selection().head();
            let before_text = eng.doc().text_content();
            let end_pos = eng.doc().content().size() - 1;
            if before_head >= end_pos && !eng.has_inline_reveal() {
                break;
            }
            eng.move_horizontal(true, false);
            steps += 1;
            // Untouched arrow navigation must NEVER dirty the document or corrupt text.
            assert_eq!(
                eng.committed_revision(),
                rev0,
                "Right step {steps} dirtied doc (head {before_head} -> {}, text: {before_text})",
                eng.selection().head()
            );
        }
        assert!(
            saw_reveal,
            "should have entered inline reveal while walking"
        );
        assert!(
            !eng.has_inline_reveal(),
            "should exit cleanly at paragraph end"
        );
        assert!(
            steps < 160,
            "caret got trapped in a loop while walking Right ({steps} steps)"
        );
        assert_eq!(eng.to_markdown().trim(), md);

        // Now walk all the way back to position 1 using Left arrow.
        let mut left_steps = 0usize;
        while left_steps < 200 {
            if eng.selection().head() <= 1 && !eng.has_inline_reveal() {
                break;
            }
            eng.move_horizontal(false, false);
            left_steps += 1;
            assert_eq!(
                eng.committed_revision(),
                rev0,
                "Left step {left_steps} dirtied doc"
            );
        }
        assert!(!eng.has_inline_reveal());
        assert_eq!(eng.selection().head(), 1);
        assert!(
            left_steps < 160,
            "caret got trapped in a loop while walking Left ({left_steps} steps)"
        );
        assert_eq!(eng.to_markdown().trim(), md);
    }

    #[test]
    fn reference_links_stay_intact_and_inner_bold_still_reveals() {
        let md = "See [docs][ref] and **pre [nested][ref] post** and [**bold**][ref].\n\n[ref]: https://example.com";
        let mut eng = revealed_engine(md);
        // Clicking strictly inside `[docs][ref]` must NOT unwrap the reference link.
        let docs_pos = 1 + "See do".encode_utf16().count();
        eng.set_text_selection(docs_pos, docs_pos);
        assert!(!eng.has_inline_reveal());
        // Clicking inside `**pre [nested][ref] post**` (wider bold enclosing a reference link)
        // must NOT unwrap bold because serializing the nested reference link without its definition
        // would break it on commit.
        let pre_pos = 1 + "See docs and pr".encode_utf16().count();
        eng.set_text_selection(pre_pos, pre_pos);
        assert!(!eng.has_inline_reveal());
        // Clicking inside `[**bold**][ref]` safely reveals ONLY `**bold**`, preserving `[ref]`.
        let bold_pos = 1 + "See docs and pre nested post and bo".encode_utf16().count();
        eng.set_text_selection(bold_pos, bold_pos);
        assert!(eng.has_inline_reveal());
        assert!(eng.doc().text_content().contains("**bold**"));
        assert!(eng.insert_text("X"));
        assert!(eng.commit_inline_reveal());
        let saved = eng.to_markdown();
        assert!(
            saved.contains("[**boXld**][ref]"),
            "outer reference link should stay preserved: {saved}"
        );
        assert!(saved.contains("[ref]: https://example.com"));
    }

    #[test]
    fn ime_replacing_selection_inside_edited_reveal_never_truncates_markdown_snapshot() {
        let mut eng = revealed_engine("A **hello world** B");
        let mid = 1 + "A hel".encode_utf16().count();
        eng.set_text_selection(mid, mid);
        assert!(eng.has_inline_reveal());
        // Edit revealed text first so `state.edited == true`.
        assert!(eng.insert_text("!"));
        let range = eng.inline_reveal_range().unwrap();
        let live = eng.doc().text_between(range.start, range.end, None, None);
        assert_eq!(live, "**hel!lo world**");
        // Select `"world"` (5 chars) inside the edited reveal, then stage 2-char IME preedit.
        let w_rel = live.find("world").unwrap();
        let sel_from = range.start + utf16_len(&live[..w_rel]);
        let sel_to = sel_from + 5;
        eng.set_text_selection(sel_from, sel_to);
        eng.set_preedit("ni");
        // Autosave/snapshot during IME preedit must reflect the pre-preedit edited text intact!
        let snap = eng.to_markdown();
        assert_eq!(snap.trim(), "A **hel!lo world** B");
        // Canceling preedit restores `"world"` and exact reveal bounds.
        eng.cancel_preedit();
        let after = eng.inline_reveal_range().unwrap();
        assert_eq!(
            eng.doc().text_between(after.start, after.end, None, None),
            "**hel!lo world**"
        );
    }

    #[test]
    fn single_grapheme_emoji_mark_reveals_when_stepping_across() {
        let mut eng = revealed_engine("A **🔥** and **👩‍💻** B");
        let rev0 = eng.committed_revision();
        // Step Right across the 2-code-unit emoji `🔥`.
        let before_fire = 1 + "A ".encode_utf16().count();
        eng.set_text_selection(before_fire, before_fire);
        assert!(!eng.has_inline_reveal());
        eng.move_horizontal(true, false);
        assert!(
            eng.has_inline_reveal(),
            "stepping across single-grapheme non-BMP emoji mark should open reveal"
        );
        assert!(eng.doc().text_content().contains("**🔥**"));
        assert_eq!(eng.committed_revision(), rev0);
        eng.commit_inline_reveal();

        // Step Right across the 5-code-unit ZWJ emoji `👩‍💻`.
        let before_dev = 1 + "A 🔥 and ".encode_utf16().count();
        eng.set_text_selection(before_dev, before_dev);
        assert!(!eng.has_inline_reveal());
        eng.move_horizontal(true, false);
        assert!(
            eng.has_inline_reveal(),
            "stepping across multi-codepoint ZWJ emoji mark should open reveal"
        );
        assert!(eng.doc().text_content().contains("**👩‍💻**"));
        assert_eq!(eng.committed_revision(), rev0);
    }

    #[test]
    fn search_replace_block_drag_and_ai_ops_commit_active_reveal_cleanly() {
        // 1. Visual search & replace with active reveal in earlier paragraph.
        let mut eng = revealed_engine("First **bold** here\n\nSecond foo here");
        let b_mid = 1 + "First bo".encode_utf16().count();
        eng.set_text_selection(b_mid, b_mid);
        assert!(eng.has_inline_reveal());
        let search = crate::search::Search::default();
        let matches = eng.find_visual_matches(&search, "foo").unwrap();
        assert_eq!(matches.len(), 1);
        assert!(eng.replace_visual_matches(&matches, "bar"));
        assert!(!eng.has_inline_reveal());
        assert_eq!(
            eng.to_markdown().trim(),
            "First **bold** here\n\nSecond bar here"
        );

        // 2. Duplicate active block & move_top_block commit reveal instead of leaking `**`.
        eng.set_text_selection(b_mid, b_mid);
        assert!(eng.has_inline_reveal());
        assert!(eng.insert_text("X"));
        assert!(eng.duplicate_active_block(false));
        assert!(!eng.has_inline_reveal());
        assert_eq!(
            eng.to_markdown().trim(),
            "First **boXld** here\n\nFirst **boXld** here\n\nSecond bar here"
        );
        eng.set_text_selection(b_mid, b_mid);
        assert!(eng.has_inline_reveal());
        assert!(eng.move_top_block(0, false));
        assert!(!eng.has_inline_reveal());

        // 3. AI block replace & ghost ink commit reveal cleanly.
        eng.set_text_selection(b_mid, b_mid);
        assert!(eng.has_inline_reveal());
        assert!(
            eng.replace_top_block_with_markdown(2, "Third **ok**")
                .is_some()
        );
        assert!(!eng.has_inline_reveal());
        assert!(eng.to_markdown().contains("Third **ok**"));
    }

    #[test]
    fn serialize_inline_fragment_preserves_literal_syntax_markers_on_edit() {
        let mut eng = revealed_engine(r#"Check **a \=\= b \=\= c** end"#);
        let mid = 1 + "Check a ".encode_utf16().count();
        eng.set_text_selection(mid, mid);
        assert!(eng.has_inline_reveal());
        assert!(eng.insert_text("1"));
        assert!(eng.commit_inline_reveal());
        // Literal `==` must NOT turn into a highlight mark after editing inside bold.
        let mut has_highlight = false;
        let doc = eng.doc().clone();
        doc.nodes_between(0, doc.content().size(), &mut |n, _, _, _| {
            if n.is_text() && n.marks().iter().any(|m| m.ty().name() == "highlight") {
                has_highlight = true;
            }
            true
        });
        assert!(
            !has_highlight,
            "literal escaped `==` should not turn into highlight mark: {}",
            eng.to_markdown()
        );
    }

    #[test]
    fn bold_containing_inline_code_reveals_as_single_span_with_exact_caret_and_delims() {
        let md = "1. **滚动后虚拟窗口未及时重算（`src/desktop/prose_view/hooks.rs`）**：";
        let mut eng = revealed_engine(md);
        eng.set_auto_pairs(true);
        let rev0 = eng.committed_revision();

        // Find the paragraph inside the ordered list item.
        let para_content_start = 3; // doc -> orderedList(+1) -> listItem(+1) -> paragraph(+1)
        let before_rparen = para_content_start
            + "滚动后虚拟窗口未及时重算（src/desktop/prose_view/hooks.rs"
                .encode_utf16()
                .count();
        let after_rparen = before_rparen + 1;

        // 1. Stepping Left from `：` onto `）` must reveal the ENTIRE bold span (never `**）**`).
        eng.set_text_selection(after_rparen, after_rparen);
        assert!(!eng.has_inline_reveal());
        assert!(eng.move_horizontal(false, false));
        assert!(eng.has_inline_reveal());
        assert_eq!(
            eng.doc().text_content(),
            "**滚动后虚拟窗口未及时重算（`src/desktop/prose_view/hooks.rs`）**："
        );
        // Caret must land right between closing `` ` `` and `）`, NOT inside the code path.
        let expected_caret = para_content_start
            + "**滚动后虚拟窗口未及时重算（`src/desktop/prose_view/hooks.rs`"
                .encode_utf16()
                .count();
        assert_eq!(eng.selection().head(), expected_caret);
        // Body hint must reflect ONLY outer `bold`, never leaking inner `code`.
        let hl = eng.inline_reveal_highlight().unwrap();
        assert!(hl.body_hint.bold);
        assert!(!hl.body_hint.code);
        // Delimiters must dim BOTH outer `**` and inner `` ` ``.
        let raw_text = eng
            .doc()
            .text_between(hl.range.start, hl.range.end, None, None);
        let delim_strs: Vec<String> = hl
            .delims
            .iter()
            .map(|r| eng.doc().text_between(r.start, r.end, None, None))
            .collect();
        assert_eq!(delim_strs, vec!["**", "`", "`", "**"], "raw={raw_text:?}");
        assert_eq!(eng.committed_revision(), rev0);

        // Collapse back without edit: zero dirty impact.
        assert!(eng.commit_inline_reveal());
        assert_eq!(eng.committed_revision(), rev0);
        assert_eq!(eng.to_markdown().trim(), md);

        // 1b. Walking Right across the entire bold+code line with auto_pairs enabled
        //     must pass smoothly from start to end with zero trap and zero dirty state.
        eng.set_text_selection(para_content_start, para_content_start);
        for _ in 0..80 {
            let before = eng.selection().head();
            let text_now = eng.doc().text_content();
            assert!(
                !text_now.contains("**）**"),
                "bold span must never fragment into `**）**`: {text_now}"
            );
            eng.move_horizontal(true, false);
            if eng.selection().head() == before {
                break;
            }
        }
        assert!(!eng.has_inline_reveal());
        assert_eq!(eng.committed_revision(), rev0);
        assert_eq!(eng.to_markdown().trim(), md);

        // 2. Clicking strictly inside `hooks.rs` reveals ONLY `` `...` `` while preserving outer bold.
        let mid_code = para_content_start
            + "滚动后虚拟窗口未及时重算（src/desktop"
                .encode_utf16()
                .count();
        eng.set_text_selection(mid_code, mid_code);
        assert!(eng.has_inline_reveal());
        assert_eq!(
            eng.doc().text_content(),
            "滚动后虚拟窗口未及时重算（`src/desktop/prose_view/hooks.rs`）："
        );
        let code_hl = eng.inline_reveal_highlight().unwrap();
        assert!(code_hl.body_hint.code);
        assert!(!code_hl.body_hint.bold);
        // Edit inside the inner code span and commit: outer bold stays unbroken!
        assert!(eng.insert_text("_x"));
        assert!(eng.commit_inline_reveal());
        assert_eq!(
            eng.to_markdown().trim(),
            "1. **滚动后虚拟窗口未及时重算（`src/desktop_x/prose_view/hooks.rs`）**："
        );
    }

    #[test]
    fn nested_link_and_code_segment_mapping_never_matches_inside_url() {
        let md = "**see [link](https://example.com)com** end";
        let mut eng = revealed_engine(md);
        // Click strictly inside trailing `com` (`co|m`).
        let at_m = 1 + "see linkco".encode_utf16().count();
        eng.set_text_selection(at_m, at_m);
        assert!(eng.has_inline_reveal());
        let expected = 1 + "**see [link](https://example.com)co".encode_utf16().count();
        assert_eq!(eng.selection().head(), expected);
        let hl = eng.inline_reveal_highlight().unwrap();
        assert!(hl.body_hint.bold);
        assert!(!hl.body_hint.link);
        // Collapse cleanly back to original rendered text with zero dirty state.
        let end_of_doc = eng.doc().content().size() - 1;
        eng.set_text_selection(end_of_doc, end_of_doc);
        assert!(!eng.has_inline_reveal());
        assert_eq!(eng.to_markdown().trim(), md);

        // Link containing inline code stays a single link and preserves code on round-trip.
        let link_md = "[查看 `hooks.rs` 源码](https://example.com)";
        let mut eng2 = revealed_engine(link_md);
        let at_view = 1 + "查".encode_utf16().count();
        eng2.set_text_selection(at_view, at_view);
        assert!(eng2.has_inline_reveal());
        assert_eq!(eng2.doc().text_content(), link_md);
        let hl2 = eng2.inline_reveal_highlight().unwrap();
        assert!(hl2.body_hint.link);
        assert!(!hl2.body_hint.code);
        let delims2: Vec<String> = hl2
            .delims
            .iter()
            .map(|r| eng2.doc().text_between(r.start, r.end, None, None))
            .collect();
        assert_eq!(delims2, vec!["[", "`", "`", "](https://example.com)"]);
    }

    #[test]
    fn typing_or_right_arrow_at_code_reveal_closing_edge_never_stretches_code_pill() {
        let md = "滚动后（`src/desktop/prose_view/hooks.rs`：";
        let mut eng = revealed_engine(md);
        let code_mid = 1 + "滚动后（src".encode_utf16().count();
        eng.set_text_selection(code_mid, code_mid);
        assert!(eng.has_inline_reveal());

        // Move caret directly after the closing backtick (`hooks.rs`|：).
        let r = eng.inline_reveal_highlight().unwrap().range;
        eng.set_text_selection(r.end, r.end);
        assert!(eng.has_inline_reveal());

        // 1. Typing Space or Chinese right after closing `` ` `` must collapse reveal first
        //    and insert OUTSIDE the code mark (zero stretched gray pill).
        assert!(eng.insert_text(" "));
        assert!(!eng.has_inline_reveal());
        assert_eq!(
            eng.to_markdown().trim(),
            "滚动后（`src/desktop/prose_view/hooks.rs` ："
        );
        assert!(eng.insert_text("）"));
        assert_eq!(
            eng.to_markdown().trim(),
            "滚动后（`src/desktop/prose_view/hooks.rs` ）："
        );

        // 2. Stepping Right at closing edge collapses reveal right before `：` without skipping it,
        //    and subsequent Space/text stays cleanly outside the code pill.
        let mut eng2 = revealed_engine(md);
        eng2.set_text_selection(code_mid, code_mid);
        let r2 = eng2.inline_reveal_highlight().unwrap().range;
        eng2.set_text_selection(r2.end, r2.end);
        assert!(eng2.move_horizontal(true, false));
        assert!(!eng2.has_inline_reveal());
        // Caret must sit right before `：` (not jump past it).
        let expected_before_colon = 1 + "滚动后（src/desktop/prose_view/hooks.rs"
            .encode_utf16()
            .count();
        assert_eq!(eng2.selection().head(), expected_before_colon);
        assert!(eng2.insert_text("）"));
        assert_eq!(
            eng2.to_markdown().trim(),
            "滚动后（`src/desktop/prose_view/hooks.rs`）："
        );

        // 3. Starting IME preedit at closing edge collapses reveal first instead of stretching code.
        let mut eng3 = revealed_engine(md);
        eng3.set_text_selection(code_mid, code_mid);
        let r3 = eng3.inline_reveal_highlight().unwrap().range;
        eng3.set_text_selection(r3.end, r3.end);
        eng3.set_preedit("ceshi");
        assert!(!eng3.has_inline_reveal());
        assert!(eng3.commit_preedit("测试"));
        assert_eq!(
            eng3.to_markdown().trim(),
            "滚动后（`src/desktop/prose_view/hooks.rs`测试："
        );

        // 4. Pasting (smart or plain) at the closing edge of reveal or right outside a
        //    collapsed bold/code mark must NEVER inherit or stretch the closed style.
        let mut eng4 = revealed_engine("前**加粗**后");
        let after_bold = 1 + "前加粗".encode_utf16().count();
        eng4.set_text_selection(after_bold, after_bold);
        assert!(!eng4.has_inline_reveal());
        assert!(eng4.insert_text("普通"));
        assert_eq!(eng4.to_markdown().trim(), "前**加粗**普通后");
        assert!(eng4.set_text_selection(after_bold, after_bold));
        assert!(eng4.paste_plain_text("粘贴"));
        assert_eq!(eng4.to_markdown().trim(), "前**加粗**粘贴普通后");

        let mut eng5 = revealed_engine(md);
        eng5.set_text_selection(code_mid, code_mid);
        let r5 = eng5.inline_reveal_highlight().unwrap().range;
        eng5.set_text_selection(r5.end, r5.end);
        assert!(eng5.paste_text("粘贴"));
        assert!(!eng5.has_inline_reveal());
        assert_eq!(
            eng5.to_markdown().trim(),
            "滚动后（`src/desktop/prose_view/hooks.rs`粘贴："
        );
    }
}
