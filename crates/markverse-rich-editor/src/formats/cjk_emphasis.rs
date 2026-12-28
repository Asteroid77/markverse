//! Lossless CJK emphasis boundary preprocessing (`markdown-cjk-friendly` /
//! `remark-cjk-emphasis` semantics) shared by Markdown parsing, Source Mode
//! syntax highlighting, and HTML/PDF/DOCX export.

use std::{borrow::Cow, ops::Range};

use super::markdown::is_valid_inline_math_body;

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
        0x2018..=0x201D // Curly quotes (‘’“”) widely used in Chinese prose
            | 0x3001..=0x303F // CJK Symbols and Punctuation (excluding U+3000 space)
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
            b'"' | b'\''
                if depth == 1 && i > open_idx + 1 && bytes[i - 1].is_ascii_whitespace() =>
            {
                quote = Some(b);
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

/// Bounded closing `$` / `$$` search that stops at the first blank line (`\n\n` / `\r\n\r\n`)
/// so currency-heavy documents (`$10`, `$20`, ...) stay linear instead of scanning O(N²) to EOF.
fn find_closing_math_in_paragraph(
    input: &str,
    search_from: usize,
    is_double: bool,
) -> Option<usize> {
    let bytes = input.as_bytes();
    let mut j = search_from;
    while j < bytes.len() {
        if bytes[j] == b'\n' {
            let next = j + 1;
            if bytes.get(next) == Some(&b'\n')
                || (bytes.get(next) == Some(&b'\r') && bytes.get(next + 1) == Some(&b'\n'))
            {
                return None;
            }
            j += 1;
            continue;
        }
        if bytes[j] == b'$' {
            let run_start = j;
            while j < bytes.len() && bytes[j] == b'$' {
                j += 1;
            }
            let run_len = j - run_start;
            if (is_double && run_len == 2) || (!is_double && run_len == 1) {
                return Some(run_start - search_from);
            }
            continue;
        }
        j += 1;
    }
    None
}

/// Detect a CommonMark §4.7 link reference definition line (`[label]: destination ["title"]`).
fn is_reference_link_def(line_body: &str) -> bool {
    let bytes = line_body.as_bytes();
    let indent = bytes.iter().take(4).take_while(|&&b| b == b' ').count();
    if indent > 3 || bytes.get(indent) != Some(&b'[') {
        return false;
    }
    let mut i = indent + 1;
    let mut has_non_ws = false;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if i + 1 < bytes.len() => {
                has_non_ws = true;
                i += 2;
            }
            b'[' => return false,
            b']' => break,
            b => {
                if !b.is_ascii_whitespace() {
                    has_non_ws = true;
                }
                i += 1;
            }
        }
    }
    if !has_non_ws || bytes.get(i) != Some(&b']') || bytes.get(i + 1) != Some(&b':') {
        return false;
    }
    let mut rest = line_body[i + 2..].trim_start();
    if rest.is_empty() {
        return false;
    }
    // Parse single link destination (`<...>` or non-whitespace token).
    if let Some(after_lt) = rest.strip_prefix('<') {
        let Some(gt) = after_lt.find('>') else {
            return false;
        };
        rest = &after_lt[gt + 1..];
    } else {
        let dest_end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        rest = &rest[dest_end..];
    }
    let rest = rest.trim();
    if rest.is_empty() {
        return true;
    }
    // Optional title must be delimited by `"..."`, `'...'`, or `(...)` with nothing after.
    (rest.starts_with('"') && rest.ends_with('"') && rest.len() >= 2)
        || (rest.starts_with('\'') && rest.ends_with('\'') && rest.len() >= 2)
        || (rest.starts_with('(') && rest.ends_with(')') && rest.len() >= 2)
}

/// Validate CommonMark §6.6 HTML open-tag grammar for `inner` (strictly inside `<...>`),
/// rejecting prose comparisons like `a<b 时把**「股票」**分成 c>d`.
fn is_valid_html_open_tag(inner: &str) -> bool {
    let bytes = inner.as_bytes();
    if bytes.is_empty() || !bytes[0].is_ascii_alphabetic() {
        return false;
    }
    let mut i = 1usize;
    while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-') {
        i += 1;
    }
    while i < bytes.len() {
        let ws_start = i;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i == bytes.len() {
            return true;
        }
        if bytes[i] == b'/' {
            return i + 1 == bytes.len();
        }
        // Attributes must be separated from tag name / previous attribute by whitespace.
        if i == ws_start {
            return false;
        }
        // Attribute name: `[A-Za-z_:][A-Za-z0-9_.:-]*`
        if !(bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' || bytes[i] == b':') {
            return false;
        }
        i += 1;
        while i < bytes.len()
            && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'_' | b'.' | b':' | b'-'))
        {
            i += 1;
        }
        let after_name = i;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= bytes.len() {
                return false;
            }
            if bytes[i] == b'"' || bytes[i] == b'\'' {
                let q = bytes[i];
                i += 1;
                while i < bytes.len() && bytes[i] != q {
                    i += 1;
                }
                if i >= bytes.len() {
                    return false;
                }
                i += 1;
            } else {
                let val_start = i;
                while i < bytes.len()
                    && !bytes[i].is_ascii_whitespace()
                    && !matches!(bytes[i], b'"' | b'\'' | b'=' | b'<' | b'>' | b'`')
                {
                    if !bytes[i].is_ascii() {
                        return false;
                    }
                    i += 1;
                }
                if i == val_start {
                    return false;
                }
            }
        } else {
            i = after_name;
        }
    }
    true
}

/// Scan an HTML comment, HTML tag, or autolink starting at `<` (byte `start`), returning
/// the byte index immediately after `>`. Returns `None` for plain comparison operators like `< 5%`
/// or `a<b ... c>d`.
fn find_html_or_autolink_end(input: &str, start: usize) -> Option<usize> {
    let rest = input.get(start..)?;
    if let Some(after_comment) = rest.strip_prefix("<!--") {
        let rel = after_comment.find("-->")?;
        return Some(start + 4 + rel + 3);
    }
    let next = rest.as_bytes().get(1).copied()?;
    let line_end = rest.find('\n').unwrap_or(rest.len());
    let line_slice = &rest[..line_end];
    if next == b'?' {
        let rel = line_slice.get(2..)?.find("?>")?;
        return Some(start + 2 + rel + 2);
    }
    if next == b'!' {
        let third = rest.as_bytes().get(2).copied()?;
        if !third.is_ascii_uppercase() && third != b'[' {
            return None;
        }
        let gt = line_slice.find('>')?;
        return Some(start + gt + 1);
    }
    if next == b'/' {
        let gt = line_slice.find('>')?;
        let tag = line_slice[2..gt].trim_end();
        let valid_close = tag.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
            && tag.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
        return valid_close.then_some(start + gt + 1);
    }
    if !next.is_ascii_alphabetic() {
        return None;
    }
    // Scan `>` respecting single/double quoted attribute values on the same line.
    let bytes = line_slice.as_bytes();
    let mut i = 1usize;
    let mut quote: Option<u8> = None;
    let mut gt = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'>' {
            gt = Some(i);
            break;
        }
        i += 1;
    }
    let gt = gt?;
    let inner = &line_slice[1..gt];
    let is_autolink =
        (inner.contains("://") || inner.contains('@')) && !inner.chars().any(char::is_whitespace);
    if is_autolink || is_valid_html_open_tag(inner) {
        Some(start + gt + 1)
    } else {
        None
    }
}

/// Scan a bare GFM autolink (`http://...` or `https://...`) starting at `start`.
fn find_bare_autolink_end(input: &str, start: usize) -> Option<usize> {
    let rest = input.get(start..)?;
    if !rest.starts_with("https://") && !rest.starts_with("http://") {
        return None;
    }
    let mut end = start;
    for (rel, ch) in rest.char_indices() {
        if ch.is_whitespace() || matches!(ch, '<' | '>' | '"' | '\'' | ')' | ']') {
            break;
        }
        end = start + rel + ch.len_utf8();
    }
    (end > start).then_some(end)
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
            if is_reference_link_def(line_body) {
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

        // Inline math span (`$...$` / `$$...$$`): skip verbatim when valid (bounded to current
        // paragraph so currency-heavy docs never scan O(N²) to EOF; skip `$$$` runs).
        if b == b'$' {
            let run_len = bytes[i..].iter().take_while(|&&c| c == b'$').count();
            if run_len >= 3 {
                i += run_len;
                continue;
            }
            let is_double = run_len == 2;
            let body_start = i + run_len;
            if let Some(close_rel) = find_closing_math_in_paragraph(input, body_start, is_double) {
                let close_start = body_start + close_rel;
                let body = &input[body_start..close_start];
                let close_end = close_start + run_len;
                let next_char = input.get(close_end..).and_then(|s| s.chars().next());
                if is_valid_inline_math_body(body, is_double, next_char) {
                    i = close_end;
                    continue;
                }
            }
            i += run_len;
            continue;
        }

        // Bare GFM autolink (`http://...` / `https://...`): skip URL verbatim.
        if b == b'h'
            && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric())
            && let Some(url_end) = find_bare_autolink_end(input, i)
        {
            i = url_end;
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

        // Attention delimiter run (`*+` or `~~` — never single `~` numeric ranges like `10~20`):
        // check CJK ↔ punctuation flanking boundaries.
        if b == b'*' || b == b'~' {
            let run_len = bytes[i..].iter().take_while(|&&c| c == b).count();
            let run_end = i + run_len;
            if b == b'*' || run_len == 2 {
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

    #[test]
    fn single_tilde_ranges_curly_quotes_html_comparisons_and_urls_behave_accurately() {
        let schema = starter::schema();
        let f = MarkdownFormat::default();

        // 1. Single `~` numeric ranges must NEVER receive virtual flanking sentinels or become strikethrough.
        let range_line = "增速区间「10」~20，另一组「30」~40 保持原样";
        assert!(
            preprocess_cjk_emphasis(range_line).is_none(),
            "single `~` numeric ranges should not trigger CJK emphasis preprocessing"
        );
        // Double `~~` CJK strikethrough still works.
        let strike_line = "原口径~~「旧指标」~~作废";
        let (doc_s, _) = f.parse_blocks(&schema, strike_line).unwrap();
        assert!(!doc_s.text_content().contains("~~"));

        // 2. Chinese curly quotes `“”` and `‘’` adjacent to ASCII + CJK bold work cleanly.
        let curly = "PE**“市盈率”**15x 与 AI**‘算力’**概念";
        let (doc_c, _) = f.parse_blocks(&schema, curly).unwrap();
        assert!(
            !doc_c.text_content().contains("**"),
            "curly quotes leaked stars: {}",
            doc_c.text_content()
        );

        // 3. Prose comparison `a<b ... c>d` must NOT swallow CJK bold between `<` and `>`.
        let cmp_line = "假设 a<b 时把**「股票」**分成 c>d 两类";
        let (doc_cmp, _) = f.parse_blocks(&schema, cmp_line).unwrap();
        assert!(
            !doc_cmp.text_content().contains("**"),
            "comparison `<b ... c>` swallowed bold: {}",
            doc_cmp.text_content()
        );

        // 4. Apostrophe inside a link destination URL must NOT break destination scanning.
        let url_quote =
            "[O'Reilly](https://example.com/O'Reilly/a*「b」*c) 后面把**「重点」**写清楚";
        let prep_q = preprocess_cjk_emphasis(url_quote).unwrap();
        assert!(
            prep_q
                .text
                .contains("https://example.com/O'Reilly/a*「b」*c)"),
            "apostrophe URL should stay untouched: {}",
            prep_q.text
        );
        let (doc_q, _) = f.parse_blocks(&schema, url_quote).unwrap();
        assert!(!doc_q.text_content().contains("**"));

        // 5. Reference link definitions and bare http(s) URLs stay untouched.
        let ref_and_bare = "[ref]: https://example.com/a*「b」*c\n\n见 https://example.com/x*「y」*z 然后把**「结论」**加粗";
        let prep_rb = preprocess_cjk_emphasis(ref_and_bare).unwrap();
        assert!(
            prep_rb
                .text
                .contains("[ref]: https://example.com/a*「b」*c")
        );
        assert!(prep_rb.text.contains("https://example.com/x*「y」*z"));
        let (doc_rb, _) = f.parse_blocks(&schema, ref_and_bare).unwrap();
        assert!(!doc_rb.text_content().contains("**"));

        // 6. Currency-heavy paragraphs with unmatched `$` and `$$$` stay linear and accurate.
        let mut currency_doc = String::new();
        for k in 0..200 {
            currency_doc.push_str(&format!(
                "第{k}段价格 $100M 和 $$$ 标记，把**「重点」**标出\n\n"
            ));
        }
        let prep_cur = preprocess_cjk_emphasis(&currency_doc).unwrap();
        assert_eq!(prep_cur.inserted.len(), 400);
    }
}
