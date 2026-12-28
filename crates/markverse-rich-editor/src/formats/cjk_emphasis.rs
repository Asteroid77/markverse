//! Lossless CJK emphasis boundary preprocessing (`markdown-cjk-friendly` /
//! `remark-cjk-emphasis` semantics) shared by Markdown parsing, Source Mode
//! syntax highlighting, and HTML/PDF/DOCX export.

use std::{borrow::Cow, ops::Range};

use super::markdown::{find_closing_math_delim, is_valid_inline_math_body};

/// Candidate non-ASCII Unicode punctuation characters (`Po`/`Pd`, present in both
/// `markdown-rs` and `pulldown-cmark` CommonMark punctuation tables, virtually never
/// appearing in Markdown prose) used as lossless virtual flanking boundaries for CJK emphasis.
///
/// Using punctuation (instead of whitespace) preserves an already-valid flank direction
/// while enabling the opposite direction — matching `markdown-cjk-friendly` /
/// `remark-cjk-emphasis` (`open = true, close = true` at CJK ↔ punctuation boundaries)
/// so e.g. `股票**：` still closes AND `把**「` still opens.
pub(crate) const CJK_SENTINEL_CANDIDATES: &[char] = &[
    '\u{2E31}', '\u{2E3A}', '\u{2E3B}', '\u{2058}', '\u{2059}', '\u{205A}', '\u{205B}', '\u{205C}',
    '\u{205D}', '\u{205E}',
];

/// Preprocessed Markdown with virtual CJK emphasis boundaries injected strictly outside
/// `*`/`~` delimiter runs where CommonMark §6.2 otherwise rejects CJK + punctuation pairs.
///
/// The chosen `sentinel` is guaranteed absent from the original `input`, so stripping it
/// from parsed text nodes is exact and lossless, while [`Self::map_offset`] / [`Self::map_range`]
/// translate preprocessed byte offsets back into original `input` offsets in `O(log K)`.
#[derive(Debug, Clone)]
pub struct CjkEmphasisPreprocess {
    pub text: String,
    pub sentinel: char,
    /// Start byte offsets in `text` of every inserted `sentinel` (strictly increasing).
    inserted: Vec<usize>,
}

impl CjkEmphasisPreprocess {
    /// Map a byte offset in `self.text` back to the corresponding byte offset in the original input.
    pub fn map_offset(&self, offset: usize) -> usize {
        let slen = self.sentinel.len_utf8();
        let full = self.inserted.partition_point(|&p| p + slen <= offset);
        let partial = if full < self.inserted.len() && self.inserted[full] < offset {
            offset - self.inserted[full]
        } else {
            0
        };
        offset.saturating_sub(full * slen + partial)
    }

    /// Map a byte range in `self.text` back to the corresponding byte range in the original input.
    pub fn map_range(&self, range: Range<usize>) -> Range<usize> {
        self.map_offset(range.start)..self.map_offset(range.end)
    }

    /// Strip the guaranteed-absent sentinel from a parsed text slice (zero-alloc when absent).
    pub fn strip<'a>(&self, text: &'a str) -> Cow<'a, str> {
        if text.contains(self.sentinel) {
            Cow::Owned(text.replace(self.sentinel, ""))
        } else {
            Cow::Borrowed(text)
        }
    }
}

fn is_cjk_ideograph_or_kana(c: char) -> bool {
    matches!(
        c as u32,
        0x3040..=0x30FF // Hiragana & Katakana
            | 0x3100..=0x312F // Bopomofo
            | 0x3130..=0x318F // Hangul Compatibility Jamo
            | 0x31F0..=0x31FF // Katakana Phonetic Extensions
            | 0x3400..=0x4DBF // CJK Unified Ideographs Extension A
            | 0x4E00..=0x9FFF // CJK Unified Ideographs
            | 0xAC00..=0xD7AF // Hangul Syllables
            | 0xF900..=0xFAFF // CJK Compatibility Ideographs
            | 0xFF10..=0xFF19 // Fullwidth digits
            | 0xFF21..=0xFF3A // Fullwidth uppercase
            | 0xFF41..=0xFF5A // Fullwidth lowercase
            | 0xFF66..=0xFF9F // Halfwidth Katakana
            | 0x20000..=0x2EBEF // CJK Unified Ideographs Extensions B-F
    )
}

fn is_cjk_punctuation(c: char) -> bool {
    matches!(
        c as u32,
        0x3001..=0x303F // CJK Symbols and Punctuation (excluding U+3000 space)
            | 0xFE10..=0xFE1F // Vertical Forms
            | 0xFE30..=0xFE6F // CJK Compatibility Forms & Small Form Variants
            | 0xFF01..=0xFF0F // Fullwidth punctuation
            | 0xFF1A..=0xFF20
            | 0xFF3B..=0xFF40
            | 0xFF5B..=0xFF65
    )
}

fn is_commonmark_punct(c: char) -> bool {
    if c.is_whitespace() {
        return false;
    }
    c.is_ascii_punctuation()
        || is_cjk_punctuation(c)
        || matches!(
            c as u32,
            0x00A1..=0x00BF
                | 0x00D7
                | 0x00F7
                | 0x2010..=0x2027
                | 0x2030..=0x205E
                | 0x20A0..=0x20CF // Currency symbols
                | 0x2190..=0x27BF // Arrows, math operators, geometric/misc symbols
                | 0x2E00..=0x2E7F // Supplemental punctuation
        )
}

fn is_other_word_char(c: char) -> bool {
    !c.is_whitespace() && !is_commonmark_punct(c)
}

/// Detect whether `line` (without trailing `\r`/`\n`) opens a CommonMark fenced code block.
fn detect_code_fence_open(line: &str) -> Option<(u8, usize)> {
    let bytes = line.as_bytes();
    let indent = bytes.iter().take(4).take_while(|&&b| b == b' ').count();
    if indent > 3 || indent >= bytes.len() {
        return None;
    }
    let ch = bytes[indent];
    if ch != b'`' && ch != b'~' {
        return None;
    }
    let count = bytes[indent..].iter().take_while(|&&b| b == ch).count();
    if count < 3 {
        return None;
    }
    if ch == b'`' && bytes[indent + count..].contains(&b'`') {
        return None;
    }
    Some((ch, count))
}

fn is_code_fence_close(line: &str, fence_ch: u8, fence_len: usize) -> bool {
    let bytes = line.as_bytes();
    let indent = bytes.iter().take(4).take_while(|&&b| b == b' ').count();
    if indent > 3 || indent >= bytes.len() {
        return false;
    }
    let count = bytes[indent..]
        .iter()
        .take_while(|&&b| b == fence_ch)
        .count();
    count >= fence_len
        && bytes[indent + count..]
            .iter()
            .all(|&b| b == b' ' || b == b'\t')
}

/// Find the end byte offset of YAML/TOML frontmatter if `input` starts with one.
fn frontmatter_end(input: &str) -> Option<usize> {
    let delim = if input.starts_with("---\n") || input.starts_with("---\r\n") {
        "---"
    } else if input.starts_with("+++\n") || input.starts_with("+++\r\n") {
        "+++"
    } else {
        return None;
    };
    let mut pos = input.find('\n')? + 1;
    while pos < input.len() {
        let line_end = input[pos..]
            .find('\n')
            .map_or(input.len(), |rel| pos + rel + 1);
        let trimmed = input[pos..line_end].trim_end_matches(['\r', '\n']);
        if trimmed == delim || (delim == "---" && trimmed == "...") {
            return Some(line_end);
        }
        pos = line_end;
    }
    None
}

/// Scan up to the next blank line for a closing backtick run of exact length `ticks`.
fn find_closing_code_span(input: &str, from: usize, ticks: usize) -> Option<usize> {
    let bytes = input.as_bytes();
    let mut i = from;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            let next = i + 1;
            if bytes.get(next) == Some(&b'\n')
                || (bytes.get(next) == Some(&b'\r') && bytes.get(next + 1) == Some(&b'\n'))
            {
                return None;
            }
            i += 1;
            continue;
        }
        if bytes[i] == b'`' {
            let run = bytes[i..].iter().take_while(|&&b| b == b'`').count();
            if run == ticks {
                return Some(i + run);
            }
            i += run;
            continue;
        }
        i += 1;
    }
    None
}

/// Scan a parenthesized Markdown link/image destination `(...)` starting at `(` (byte `open_idx`),
/// returning the byte index immediately after the matching `)`.
fn find_link_destination_end(input: &str, open_idx: usize) -> Option<usize> {
    let bytes = input.as_bytes();
    if bytes.get(open_idx) != Some(&b'(') {
        return None;
    }
    let mut i = open_idx + 1;
    let mut depth = 1usize;
    let mut in_angle = false;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if b == b'\n' {
            let next = i + 1;
            if bytes.get(next) == Some(&b'\n')
                || (bytes.get(next) == Some(&b'\r') && bytes.get(next + 1) == Some(&b'\n'))
            {
                return None;
            }
            if in_angle {
                return None;
            }
        }
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if in_angle {
            if b == b'>' {
                in_angle = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'<' => in_angle = true,
            b'"' | b'\'' => quote = Some(b),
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

/// Scan an HTML comment, HTML tag, or autolink starting at `<` (byte `start`), returning
/// the byte index immediately after `>`. Returns `None` for plain comparison operators like `< 5%`.
fn find_html_or_autolink_end(input: &str, start: usize) -> Option<usize> {
    let rest = input.get(start..)?;
    if let Some(after_comment) = rest.strip_prefix("<!--") {
        let rel = after_comment.find("-->")?;
        return Some(start + 4 + rel + 3);
    }
    let next = rest.as_bytes().get(1).copied()?;
    let looks_tag = next.is_ascii_alphabetic() || matches!(next, b'/' | b'!' | b'?');
    if !looks_tag {
        return None;
    }
    let line_end = rest.find('\n').unwrap_or(rest.len());
    let line_slice = &rest[..line_end];
    let gt = line_slice.find('>')?;
    // For `<x` starting with an ASCII letter, require tag-name syntax or autolink (`:` / `@`)
    // so `<a` in prose math isn't misclassified if it has no valid tag structure.
    if next.is_ascii_alphabetic() {
        let inner = &line_slice[1..gt];
        let is_autolink = (inner.contains("://") || inner.contains('@'))
            && !inner.chars().any(char::is_whitespace);
        let is_tag = inner
            .chars()
            .take_while(|c| !c.is_whitespace() && *c != '/')
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == ':');
        if !is_autolink && !is_tag {
            return None;
        }
    }
    Some(start + gt + 1)
}

/// Preprocess Markdown so CommonMark emphasis (`*`, `**`, `***`) and GFM strikethrough (`~~`)
/// match cleanly at CJK ↔ punctuation boundaries (matching `markdown-cjk-friendly` / Typora /
/// `remark-cjk-emphasis`) without ever altering pure-ASCII Markdown, code, math, HTML, or URLs.
///
/// Returns `None` (zero allocations) when no CJK emphasis boundary needs adjustment.
pub fn preprocess_cjk_emphasis(input: &str) -> Option<CjkEmphasisPreprocess> {
    if input.is_ascii() || (!input.contains('*') && !input.contains('~')) {
        return None;
    }
    let sentinel = CJK_SENTINEL_CANDIDATES
        .iter()
        .copied()
        .find(|&ch| !input.contains(ch))?;

    let bytes = input.as_bytes();
    let mut out: Option<String> = None;
    let mut inserted: Vec<usize> = Vec::new();
    let mut copied_until = 0usize;
    let mut i = frontmatter_end(input).unwrap_or(0);
    let mut in_fence: Option<(u8, usize)> = None;
    let mut at_line_start = true;

    let push_sentinel = |out: &mut Option<String>,
                         inserted: &mut Vec<usize>,
                         copied_until: &mut usize,
                         at_orig: usize| {
        let buf = out.get_or_insert_with(|| String::with_capacity(input.len() + 32));
        buf.push_str(&input[*copied_until..at_orig]);
        inserted.push(buf.len());
        buf.push(sentinel);
        *copied_until = at_orig;
    };

    while i < bytes.len() {
        if at_line_start {
            let line_end = input[i..].find('\n').map_or(bytes.len(), |rel| i + rel + 1);
            let line_body = input[i..line_end].trim_end_matches(['\r', '\n']);
            if let Some((fch, flen)) = in_fence {
                if is_code_fence_close(line_body, fch, flen) {
                    in_fence = None;
                }
                i = line_end;
                continue;
            }
            if let Some(fence) = detect_code_fence_open(line_body) {
                in_fence = Some(fence);
                i = line_end;
                continue;
            }
            at_line_start = false;
        }

        let b = bytes[i];
        if b == b'\n' {
            i += 1;
            at_line_start = true;
            continue;
        }

        // Escaped ASCII punctuation: skip both bytes verbatim.
        if b == b'\\' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_punctuation() {
            i += 2;
            continue;
        }

        // Inline code span: skip verbatim so `*` / `~` inside code is untouched, while
        // preserving closing `` ` `` as `before` for any immediately following `**`.
        if b == b'`' {
            let ticks = bytes[i..].iter().take_while(|&&c| c == b'`').count();
            if let Some(close_end) = find_closing_code_span(input, i + ticks, ticks) {
                i = close_end;
            } else {
                i += ticks;
            }
            continue;
        }

        // Inline math span (`$...$` / `$$...$$`): skip verbatim when valid.
        if b == b'$' {
            let is_double = bytes.get(i + 1) == Some(&b'$');
            let dlen = if is_double { 2 } else { 1 };
            let body_start = i + dlen;
            if let Some(close_rel) = find_closing_math_delim(input, body_start, is_double) {
                let close_start = body_start + close_rel;
                let body = &input[body_start..close_start];
                let close_end = close_start + dlen;
                let next_char = input.get(close_end..).and_then(|s| s.chars().next());
                if !body.contains("\n\n")
                    && !body.contains("\r\n\r\n")
                    && is_valid_inline_math_body(body, is_double, next_char)
                {
                    i = close_end;
                    continue;
                }
            }
            i += dlen;
            continue;
        }

        // HTML tag / comment / autolink: skip verbatim.
        if b == b'<'
            && let Some(tag_end) = find_html_or_autolink_end(input, i)
        {
            i = tag_end;
            continue;
        }

        // Inline link/image destination `](...)`: skip destination verbatim so URLs with `*`
        // are never modified, while leaving `)` visible as `before` for trailing `**`.
        if b == b']'
            && bytes.get(i + 1) == Some(&b'(')
            && let Some(dest_end) = find_link_destination_end(input, i + 1)
        {
            i = dest_end;
            continue;
        }

        // Attention delimiter run (`*+` or `~~`): check CJK ↔ punctuation flanking boundaries.
        if b == b'*' || b == b'~' {
            let run_len = bytes[i..].iter().take_while(|&&c| c == b).count();
            let run_end = i + run_len;
            if b == b'*' || run_len <= 2 {
                let before = input[..i]
                    .chars()
                    .next_back()
                    .filter(|&c| c != '\n' && c != '\r');
                let after = input[run_end..]
                    .chars()
                    .next()
                    .filter(|&c| c != '\n' && c != '\r');
                if let (Some(bc), Some(ac)) = (before, after) {
                    let need_open_boundary = ac != '*'
                        && ac != '~'
                        && is_other_word_char(bc)
                        && is_commonmark_punct(ac)
                        && (is_cjk_ideograph_or_kana(bc) || is_cjk_punctuation(ac));
                    let need_close_boundary = bc != '*'
                        && bc != '~'
                        && is_commonmark_punct(bc)
                        && is_other_word_char(ac)
                        && (is_cjk_ideograph_or_kana(ac) || is_cjk_punctuation(bc));
                    if need_open_boundary {
                        push_sentinel(&mut out, &mut inserted, &mut copied_until, i);
                    } else if need_close_boundary {
                        push_sentinel(&mut out, &mut inserted, &mut copied_until, run_end);
                    }
                }
            }
            i = run_end;
            continue;
        }

        // Advance by one UTF-8 character.
        let ch_len = input[i..].chars().next().map_or(1, char::len_utf8);
        i += ch_len;
    }

    let mut text = out?;
    text.push_str(&input[copied_until..]);
    Some(CjkEmphasisPreprocess {
        text,
        sentinel,
        inserted,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        extensions::starter,
        formats::{DocFormat, MarkdownFormat},
    };

    #[test]
    fn cjk_emphasis_at_punctuation_boundaries_parses_and_round_trips() {
        let schema = starter::schema();
        let f = MarkdownFormat::default();

        // Two CJK-quoted bold spans on the same line (no spaces before `**「`).
        let line1 = "同一条产业链上的企业要把**「同领域同行」**（如五个存储标的）与**「跨领域高共振企业」**（如英伟达）分开看待：";
        let (doc1, spans1) = f.parse_blocks(&schema, line1).unwrap();
        let text1 = doc1.text_content();
        assert!(!text1.contains("**"), "literal stars leaked: {text1}");
        assert_eq!(spans1.len(), 1);
        assert_eq!(&line1[spans1[0].range.clone()], line1);
        let p1 = doc1.child(0);
        let bold_texts: Vec<&str> = (0..p1.child_count())
            .filter_map(|i| {
                let ch = p1.child(i);
                ch.marks()
                    .iter()
                    .any(|m| m.ty().name() == "bold")
                    .then(|| ch.text())
                    .flatten()
            })
            .collect();
        assert_eq!(bold_texts, vec!["「同领域同行」", "「跨领域高共振企业」"]);
        assert_eq!(f.serialize(&doc1).unwrap().trim_end(), line1);

        // Closing fullwidth paren + CJK char (`）**与`, `）**的`), code span + CJK (` `MA50`**等`),
        // ASCII + CJK punct (`PE**「市盈率」**15x`), and Unicode math minus + `%` (`≈**−2.4%**左右`).
        for sample in [
            "内部其实藏着**两类差别很大的股票**：",
            "（**括号内粗体**）与「**书名号内粗体**」",
            "**周度估值与拥挤**<br />说明",
            "这部分差值对应市场对**供给准入门槛（壁垒）**与**高点盈利均值回归风险（周期位置）**的定价：",
            "跌穿**`MA50`**等退场信号",
            "PE**「市盈率」**15x 与 **（External Verifier）**的情况下",
            "理论跌幅：−0.12%×20≈**−2.4%**左右",
            "确认**重新入场。**这不保证",
        ] {
            let (doc, spans) = f.parse_blocks(&schema, sample).unwrap();
            let plain = doc.text_content();
            assert!(!plain.contains("**"), "failed on `{sample}` -> `{plain}`");
            assert_eq!(&sample[spans[0].range.clone()], sample);
            // Sentinel must never leak into parsed text.
            for &s in CJK_SENTINEL_CANDIDATES {
                assert!(!plain.contains(s), "sentinel leaked in `{plain}`");
            }
        }

        // Pure ASCII, fenced code, inline code, URLs, and existing U+2E31 stay untouched.
        let untouched = "Keep\u{2E31}dot, `把**「code」**分`, [把**「链」**分](https://a.com/x*「y」*z).\n\n```\n把**「fence」**分\n```\n";
        let (doc_u, _) = f.parse_blocks(&schema, untouched).unwrap();
        assert!(doc_u.text_content().contains("Keep\u{2E31}dot"));
        assert!(doc_u.text_content().contains("把**「code」**分"));
        assert!(doc_u.text_content().contains("把**「fence」**分"));
    }
}
