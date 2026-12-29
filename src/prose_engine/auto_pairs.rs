//! Empty-caret auto-pairing, selection auto-wrapping, overtype/step-out-to-render,
//! and paired Backspace deletion for [`ProseEngine`].

use super::{
    ProseEngine,
    selection::{pm_offset_to_text_byte, text_byte_to_pm_offset},
};
use crate::rich_editor::{
    model::{Node, ResolvedPos, utf16_len},
    state::{TextSelection, TransactionOrigin},
};
use serde_json::Value;

const BRACKET_PAIRS: &[(char, char)] = &[
    ('(', ')'),
    ('[', ']'),
    ('{', '}'),
    ('"', '"'),
    ('（', '）'),
    ('「', '」'),
    ('【', '】'),
    ('《', '》'),
    ('“', '”'),
];

pub(super) enum AutoPairOutcome {
    /// Auto-pair handled the input completely; caller should return `true`.
    Handled,
    /// Caller should proceed with normal InputRules and text insertion.
    Continue,
}

fn is_auto_pair_trigger(ch: char) -> bool {
    matches!(
        ch,
        ' ' | '*'
            | '`'
            | '~'
            | '='
            | '('
            | ')'
            | '['
            | ']'
            | '{'
            | '}'
            | '"'
            | '（'
            | '）'
            | '「'
            | '」'
            | '【'
            | '】'
            | '《'
            | '》'
            | '“'
            | '”'
    )
}

/// Whether the position `byte_idx` inside `bytes` is preceded by an odd number of `\`.
fn is_escaped_byte(bytes: &[u8], byte_idx: usize) -> bool {
    let mut slashes = 0usize;
    let mut i = byte_idx;
    while i > 0 && bytes[i - 1] == b'\\' {
        slashes += 1;
        i -= 1;
    }
    slashes % 2 == 1
}

/// Read the single character immediately before `rpos` inside `rpos.parent()` without allocating.
fn char_before_rpos(rpos: &ResolvedPos) -> Option<char> {
    let parent = rpos.parent();
    let idx = rpos.index(rpos.depth);
    let d_off = rpos.text_offset();
    if d_off > 0 {
        let s = parent.child(idx).text()?;
        if s.is_ascii() {
            return s.as_bytes().get(d_off - 1).map(|&b| b as char);
        }
        let mut u16_acc = 0usize;
        let mut last = None;
        for ch in s.chars() {
            let next = u16_acc + ch.len_utf16();
            if next > d_off {
                break;
            }
            last = Some(ch);
            u16_acc = next;
            if u16_acc == d_off {
                break;
            }
        }
        return last;
    }
    if idx == 0 {
        return None;
    }
    parent.child(idx - 1).text()?.chars().next_back()
}

/// Read the single character immediately after `rpos` inside `rpos.parent()` without allocating.
fn char_after_rpos(rpos: &ResolvedPos) -> Option<char> {
    let parent = rpos.parent();
    let idx = rpos.index(rpos.depth);
    if idx >= parent.child_count() {
        return None;
    }
    let d_off = rpos.text_offset();
    let s = parent.child(idx).text()?;
    if d_off == 0 {
        return s.chars().next();
    }
    if s.is_ascii() {
        return s.as_bytes().get(d_off).map(|&b| b as char);
    }
    let mut u16_acc = 0usize;
    for ch in s.chars() {
        if u16_acc >= d_off {
            return Some(ch);
        }
        u16_acc += ch.len_utf16();
    }
    None
}

/// Zero-alloc pre-check: whether any text child of `parent` contains a raw inline Markdown
/// delimiter character (`*`, `` ` ``, `~`, `=`).
fn parent_has_raw_delim_char(parent: &Node) -> bool {
    for i in 0..parent.child_count() {
        if let Some(s) = parent.child(i).text()
            && s.bytes().any(|b| matches!(b, b'*' | b'`' | b'~' | b'='))
        {
            return true;
        }
    }
    false
}

fn can_open_pair(next: Option<char>) -> bool {
    match next {
        None => true,
        Some(c) => {
            c.is_whitespace()
                || matches!(
                    c,
                    ')' | ']'
                        | '}'
                        | '"'
                        | '\''
                        | '*'
                        | '~'
                        | '='
                        | '`'
                        | '）'
                        | '」'
                        | '】'
                        | '》'
                        | '”'
                        | ','
                        | '.'
                        | ';'
                        | ':'
                        | '!'
                        | '?'
                        | '，'
                        | '。'
                        | '；'
                        | '：'
                        | '！'
                        | '？'
                )
        }
    }
}

fn is_empty_star_prefix(before: &str) -> bool {
    if !before.ends_with('*') || before.ends_with("**") {
        return false;
    }
    let prefix = &before[..before.len() - 1];
    !has_unclosed_delim(prefix, "**")
}

fn is_matching_pair(prev: char, next: char, in_code: bool) -> bool {
    if !in_code
        && matches!(
            (prev, next),
            ('*', '*') | ('`', '`') | ('~', '~') | ('=', '=')
        )
    {
        return true;
    }
    BRACKET_PAIRS.contains(&(prev, next))
}

fn count_exact_delims(s: &str, delim: &str) -> usize {
    let mut count = 0usize;
    let mut start = 0usize;
    while let Some(rel) = s[start..].find(delim) {
        let idx = start + rel;
        if is_exact_delim_at(s, idx, delim) {
            count += 1;
            start = idx + delim.len();
        } else {
            start = idx + 1;
        }
    }
    count
}

fn has_unclosed_delim(before: &str, delim: &str) -> bool {
    let Some(pos) = find_last_matching_delim(before, delim) else {
        return false;
    };
    if count_exact_delims(before, delim).is_multiple_of(2) {
        return false;
    }
    let inner = &before[pos + delim.len()..];
    if inner.is_empty() || inner.trim().is_empty() {
        return false;
    }
    if delim != "`" && inner.starts_with(char::is_whitespace) {
        return false;
    }
    if delim == "*" && inner.contains('*') {
        return false;
    }
    true
}

/// True when typing `delim` right at the end of `before` closes an existing
/// unclosed manual delimiter (e.g. typing `1`, prefixing `` ` ``, then typing
/// closing `` ` `` after `1`) so auto-pair must yield to the InputRule instead
/// of opening a redundant fresh pair.
fn is_closing_unclosed_delim(before: &str, delim: &str) -> bool {
    has_unclosed_delim(before, delim) && (delim == "`" || !before.ends_with(char::is_whitespace))
}

impl ProseEngine {
    pub fn auto_pairs(&self) -> bool {
        self.auto_pairs
    }

    pub fn set_auto_pairs(&mut self, enabled: bool) {
        self.auto_pairs = enabled;
    }

    /// Wrap a non-empty selection when `auto_pairs` is enabled.
    pub(super) fn try_auto_wrap_selection(&mut self, text: &str) -> bool {
        let sel = self.state.selection();
        let (from, to) = (sel.from(), sel.to());
        if from >= to {
            return false;
        }
        let in_code = self.in_code_block();
        if !in_code {
            match text {
                "*" => return self.run_command("toggleItalic", Value::Null),
                "`" => return self.run_command("toggleCode", Value::Null),
                "~" => return self.run_command("toggleStrike", Value::Null),
                "=" => return self.run_command("toggleHighlight", Value::Null),
                _ => {}
            }
        }
        if !self.auto_pairs {
            return false;
        }
        let mut chars = text.chars();
        let (Some(open), None) = (chars.next(), chars.next()) else {
            return false;
        };
        let Some(&(_, close)) = BRACKET_PAIRS.iter().find(|&&(o, _)| o == open) else {
            return false;
        };
        let (Ok(from_r), Ok(to_r)) = (self.state.doc().resolve(from), self.state.doc().resolve(to))
        else {
            return false;
        };
        if !from_r.parent().inline_content() || from_r.start(from_r.depth) != to_r.start(to_r.depth)
        {
            return false;
        }
        let open_s = open.to_string();
        let close_s = close.to_string();
        let open_len = utf16_len(&open_s);
        let mut tr = self.state.tr();
        tr.set_origin(TransactionOrigin::Input);
        tr.insert_text(&close_s, Some(to), Some(to));
        tr.insert_text(&open_s, Some(from), Some(from));
        let next_sel = TextSelection::create(tr.doc(), from + open_len, Some(to + open_len));
        tr.set_selection(next_sel);
        self.apply(tr)
    }

    /// Insert a pair `inserted` at `from` and place the caret at `from + caret_offset`.
    fn insert_pair_at(&mut self, from: usize, inserted: &str, caret_offset: usize) -> bool {
        let mut tr = self.state.tr();
        tr.set_origin(TransactionOrigin::Input);
        tr.insert_text(inserted, None, None);
        let pos = (from + caret_offset).min(tr.doc().content().size());
        let sel = TextSelection::create(tr.doc(), pos, Some(pos));
        tr.set_selection(sel);
        self.apply(tr)
    }

    /// Delete `len_u16` UTF-16 code units immediately after `from`, keeping caret at `from`.
    fn delete_right_chars(&mut self, from: usize, len_u16: usize) -> bool {
        let mut tr = self.state.tr();
        tr.set_origin(TransactionOrigin::Input);
        let to = (from + len_u16).min(tr.doc().content().size());
        let _ = tr.delete(from, to);
        let sel = TextSelection::create(tr.doc(), from, Some(from));
        tr.set_selection(sel);
        self.apply(tr)
    }

    /// Handle empty-caret auto-pairing and overtype before normal InputRules run.
    pub(super) fn try_auto_pair_insert(&mut self, text: &str) -> AutoPairOutcome {
        if !self.auto_pairs || !self.state.selection().empty() {
            return AutoPairOutcome::Continue;
        }
        let mut chars = text.chars();
        let (Some(ch), None) = (chars.next(), chars.next()) else {
            return AutoPairOutcome::Continue;
        };
        if !is_auto_pair_trigger(ch) {
            return AutoPairOutcome::Continue;
        }
        let from = self.state.selection().from();
        let Ok(rpos) = self.state.doc().resolve(from) else {
            return AutoPairOutcome::Continue;
        };
        if !rpos.parent().inline_content() {
            return AutoPairOutcome::Continue;
        }
        let in_code = self.in_code_block();
        if in_code && !BRACKET_PAIRS.iter().any(|&(o, c)| o == ch || c == ch) {
            return AutoPairOutcome::Continue;
        }
        let parent = rpos.parent();
        let full = parent.text_content();
        let byte_pos = pm_offset_to_text_byte(parent, rpos.parent_offset).min(full.len());
        let before = &full[..byte_pos];
        let after = &full[byte_pos..];
        let prev_char = before.chars().next_back();
        let next_char = after.chars().next();
        if is_escaped_byte(full.as_bytes(), byte_pos) {
            return AutoPairOutcome::Continue;
        }

        // 0. Typing Space right after a closed raw inline-style pair (e.g. `**bold**|`
        // after mouse-clicking or jumping past the closing delimiter) commits it first.
        if ch == ' ' && !in_code {
            let matched = ["**", "~~", "==", "*", "`"].into_iter().find(|&delim| {
                before.strip_suffix(delim).is_some_and(|prefix| {
                    has_unclosed_delim(prefix, delim) && !prefix.ends_with(delim)
                })
            });
            if let Some(delim) = matched {
                let delim_u16 = utf16_len(delim);
                if from >= delim_u16 && self.delete_right_chars(from - delim_u16, delim_u16) {
                    let prev_auto = self.auto_pairs;
                    self.auto_pairs = false;
                    for dch in delim.chars() {
                        let mut buf = [0u8; 4];
                        let _ = self.insert_text(dch.encode_utf8(&mut buf));
                    }
                    self.auto_pairs = prev_auto;
                }
            }
            return AutoPairOutcome::Continue;
        }

        // 1. Markdown inline delimiters (prose only, never inside code blocks).
        if !in_code {
            match ch {
                ' ' => {
                    // Typing `* ` at start of paragraph after `*` auto-paired to `*|*`:
                    // strip the auto-paired trailing `*` so the bullet-list InputRule fires.
                    if before == "*" && after.starts_with('*') {
                        self.delete_right_chars(from, 1);
                    }
                    return AutoPairOutcome::Continue;
                }
                '*' => {
                    if before == "**" && after == "**" {
                        // Empty `**|**` at paragraph start + 3rd `*` -> collapse trailing `**`
                        // so typing `***` cleanly forms a horizontal rule without a stray 4th `*`.
                        self.delete_right_chars(from, 2);
                        return AutoPairOutcome::Continue;
                    } else if is_empty_star_prefix(before) && after.starts_with('*') {
                        // `*|*` + `*` -> `**|**`
                        if self.insert_pair_at(from, "**", 1) {
                            return AutoPairOutcome::Handled;
                        }
                    } else if after.starts_with("**")
                        && prev_char.is_some_and(|c| c != '*' && !c.is_whitespace())
                        && has_unclosed_delim(before, "**")
                    {
                        // `**bold|**` + 1st `*` -> step over 1st closing `*` to `**bold*|*`
                        if self.set_text_selection_raw(from + 1, from + 1) {
                            return AutoPairOutcome::Handled;
                        }
                    } else if after.starts_with('*') && prev_char.is_some() {
                        // `*italic|*` or `**bold*|*` + `*` -> consume trailing `*` and let
                        // InputRules fire bold/italic immediately.
                        if self.delete_right_chars(from, 1) {
                            return AutoPairOutcome::Continue;
                        }
                    } else if can_open_pair(next_char)
                        && prev_char != Some('*')
                        && !is_closing_unclosed_delim(before, "*")
                        && !is_closing_unclosed_delim(before, "**")
                    {
                        // Fresh `*` -> `*|*` (skip when manually closing an earlier `*`/`**`).
                        if self.insert_pair_at(from, "**", 1) {
                            return AutoPairOutcome::Handled;
                        }
                    }
                    return AutoPairOutcome::Continue;
                }
                '`' => {
                    if before == "`" && after == "`" {
                        // Empty `` `|` `` at start of paragraph + 2nd `` ` `` -> collapse right
                        // backtick so typing a 3rd `` ` `` forms a fenced code block cleanly.
                        self.delete_right_chars(from, 1);
                        return AutoPairOutcome::Continue;
                    } else if after.starts_with('`') {
                        if prev_char.is_some_and(|c| c != '`') {
                            // `` `code|` `` + `` ` `` -> consume trailing `` ` `` and let
                            // inline-code InputRule fire.
                            if self.delete_right_chars(from, 1) {
                                return AutoPairOutcome::Continue;
                            }
                        } else if self.set_text_selection_raw(from + 1, from + 1) {
                            return AutoPairOutcome::Handled;
                        }
                    } else if can_open_pair(next_char)
                        && prev_char != Some('`')
                        && !is_closing_unclosed_delim(before, "`")
                        && self.insert_pair_at(from, "``", 1)
                    {
                        return AutoPairOutcome::Handled;
                    }
                    return AutoPairOutcome::Continue;
                }
                '~' | '=' => {
                    let double = if ch == '~' { "~~" } else { "==" };
                    if ch == '~' && before == "~~" && after == "~~" {
                        // Empty `~~|~~` at paragraph start + 3rd `~` -> collapse trailing `~~`
                        // so typing `~~~` cleanly starts a tilde fenced code block.
                        self.delete_right_chars(from, 2);
                        return AutoPairOutcome::Continue;
                    } else if after.starts_with(double)
                        && prev_char.is_some_and(|c| c != ch)
                        && has_unclosed_delim(before, double)
                    {
                        // `~~del|~~` + 1st `~` -> `~~del~|~`
                        if self.set_text_selection_raw(from + 1, from + 1) {
                            return AutoPairOutcome::Handled;
                        }
                    } else if after.starts_with(ch)
                        && prev_char == Some(ch)
                        && !before.ends_with(double)
                        && has_unclosed_delim(before.strip_suffix(ch).unwrap_or(before), double)
                    {
                        // `~~del~|~` + 2nd `~` -> consume trailing `~` and let InputRule fire
                        if self.delete_right_chars(from, 1) {
                            return AutoPairOutcome::Continue;
                        }
                    } else if prev_char == Some(ch)
                        && !before.ends_with(double)
                        && can_open_pair(next_char)
                        && !is_closing_unclosed_delim(
                            before.strip_suffix(ch).unwrap_or(before),
                            double,
                        )
                    {
                        // 2nd `~` or `=` -> `~~|~~` / `==|==` (skip when manually closing).
                        let triple = if ch == '~' { "~~~" } else { "===" };
                        if self.insert_pair_at(from, triple, 1) {
                            return AutoPairOutcome::Handled;
                        }
                    }
                    return AutoPairOutcome::Continue;
                }
                _ => {}
            }
        }

        // 2. Bracket & quote pairs (both prose and code blocks).
        // Overtype closing delimiter if caret sits directly before it.
        if BRACKET_PAIRS.iter().any(|&(_, close)| close == ch) && next_char == Some(ch) {
            let step = ch.len_utf16();
            if self.set_text_selection_raw(from + step, from + step) {
                return AutoPairOutcome::Handled;
            }
        }

        // Auto-open matching pair.
        if let Some(&(_, close)) = BRACKET_PAIRS.iter().find(|&&(open, _)| open == ch)
            && can_open_pair(next_char)
        {
            if ch == '"' && prev_char.is_some_and(char::is_alphanumeric) {
                return AutoPairOutcome::Continue;
            }
            let mut pair = String::with_capacity(ch.len_utf8() + close.len_utf8());
            pair.push(ch);
            pair.push(close);
            if self.insert_pair_at(from, &pair, ch.len_utf16()) {
                return AutoPairOutcome::Handled;
            }
        }

        AutoPairOutcome::Continue
    }

    /// When Backspace is pressed directly between an empty auto-pair (e.g. `*|*`, `**|**`,
    /// `(|)`, `[|]`, `` `|` ``), delete both delimiters in one undoable transaction.
    pub(super) fn try_delete_auto_pair(&mut self) -> bool {
        if !self.auto_pairs || !self.state.selection().empty() {
            return false;
        }
        let from = self.state.selection().from();
        let Ok(rpos) = self.state.doc().resolve(from) else {
            return false;
        };
        if !rpos.parent().inline_content() {
            return false;
        }
        let (Some(p), Some(n)) = (char_before_rpos(&rpos), char_after_rpos(&rpos)) else {
            return false;
        };
        if !is_matching_pair(p, n, self.in_code_block()) {
            return false;
        }
        let del_from = from.saturating_sub(p.len_utf16());
        let del_to = (from + n.len_utf16()).min(self.state.doc().content().size());
        let mut tr = self.state.tr();
        tr.set_origin(TransactionOrigin::User);
        let _ = tr.delete(del_from, del_to);
        let sel = TextSelection::create(tr.doc(), del_from, Some(del_from));
        tr.set_selection(sel);
        self.apply(tr)
    }

    /// When pressing Right Arrow right before the closing delimiter of an auto-paired
    /// Markdown inline span (`**bold|**`, `*italic|*`, `` `code|` ``, `~~del|~~`, `==hi|==`),
    /// step out and trigger the inline-style InputRule immediately.
    pub(super) fn try_commit_auto_pair_on_step_out(&mut self) -> bool {
        if !self.auto_pairs
            || self.has_inline_reveal()
            || self.in_code_block()
            || !self.state.selection().empty()
        {
            return false;
        }
        let from = self.state.selection().from();
        let Ok(rpos) = self.state.doc().resolve(from) else {
            return false;
        };
        if !rpos.parent().inline_content() {
            return false;
        }
        if !matches!(char_after_rpos(&rpos), Some('*' | '`' | '~' | '=')) {
            return false;
        }
        let parent = rpos.parent();
        let full = parent.text_content();
        let byte_pos = pm_offset_to_text_byte(parent, rpos.parent_offset).min(full.len());
        let before = &full[..byte_pos];
        let after = &full[byte_pos..];

        let matched = ["**", "~~", "==", "*", "`"]
            .into_iter()
            .find(|&delim| after.starts_with(delim) && has_unclosed_delim(before, delim));
        let Some(delim) = matched else {
            return false;
        };
        let delim_u16 = utf16_len(delim);
        if !self.delete_right_chars(from, delim_u16) {
            return false;
        }
        // Re-insert the delimiter characters via `insert_text` (temporarily disabling
        // auto_pairs so we don't re-open a pair) so ProseMirror's InputRule converts
        // the span and clears `stored_marks`.
        let prev_auto = self.auto_pairs;
        self.auto_pairs = false;
        let mut ok = true;
        for ch in delim.chars() {
            let mut buf = [0u8; 4];
            ok &= self.insert_text(ch.encode_utf8(&mut buf));
        }
        self.auto_pairs = prev_auto;
        ok
    }

    /// Key-independent commit-on-leave: when the caret is inside a non-empty
    /// auto-paired inline Markdown span (e.g. `**重点|**` or `**重|点**`) and the
    /// next selection leaves the inner span (via End, Up/Down, Left/Right, mouse
    /// click, etc.), commit the span to a real ProseMirror mark and return the
    /// mapped `(anchor, head)` positions in the updated document.
    pub(super) fn try_commit_auto_pair_on_leave(
        &mut self,
        next_anchor: usize,
        next_head: usize,
    ) -> Option<(usize, usize)> {
        if !self.auto_pairs
            || self.has_inline_reveal()
            || self.in_code_block()
            || !self.state.selection().empty()
        {
            return None;
        }
        let old_pos = self.state.selection().from();
        let rpos = self.state.doc().resolve(old_pos).ok()?;
        if !rpos.parent().inline_content() {
            return None;
        }
        let parent = rpos.parent();
        if !parent_has_raw_delim_char(parent) {
            return None;
        }
        let block_start = rpos.start(rpos.depth);
        let full = parent.text_content();
        let byte_pos = pm_offset_to_text_byte(parent, rpos.parent_offset).min(full.len());

        let (delim, open_byte, open_end_byte, close_byte, close_end_byte) =
            find_enclosing_raw_pair(&full, byte_pos)?;

        let span_start = block_start + text_byte_to_pm_offset(parent, open_byte);
        let open_end = block_start + text_byte_to_pm_offset(parent, open_end_byte);
        let close_start = block_start + text_byte_to_pm_offset(parent, close_byte);
        let span_end = block_start + text_byte_to_pm_offset(parent, close_end_byte);

        // Still editing strictly inside the inner content -> do not commit yet.
        if next_anchor == next_head && next_head >= open_end && next_head <= close_start {
            return None;
        }

        let delim_u16 = utf16_len(delim);
        let doc_size_before = self.state.doc().content().size();
        // Position caret right before the closing delimiter and commit via InputRule.
        if !self.set_text_selection_raw(close_start, close_start) {
            return None;
        }
        if !self.delete_right_chars(close_start, delim_u16) {
            return None;
        }
        let prev_auto = self.auto_pairs;
        self.auto_pairs = false;
        for ch in delim.chars() {
            let mut buf = [0u8; 4];
            let _ = self.insert_text(ch.encode_utf8(&mut buf));
        }
        self.auto_pairs = prev_auto;

        // Only remap target positions if the InputRule actually stripped both delimiters
        // (checking doc size delta rather than `committed_revision`, which always bumps
        // when deleting + re-inserting even if the InputRule refused to fire, e.g. `(**bold**)`).
        let doc_size_after = self.state.doc().content().size();
        if doc_size_before.saturating_sub(doc_size_after) != 2 * delim_u16 {
            return None;
        }
        let map_pos = |pos: usize| -> usize {
            if pos >= span_end {
                pos.saturating_sub(2 * delim_u16)
            } else if pos > close_start {
                close_start.saturating_sub(delim_u16)
            } else if pos >= open_end {
                pos.saturating_sub(delim_u16)
            } else if pos > span_start {
                span_start
            } else {
                pos
            }
        };
        Some((map_pos(next_anchor), map_pos(next_head)))
    }
}

/// Find a non-empty raw inline Markdown pair (`delim + inner + delim`) whose
/// inner content `[open_end..=close_start]` contains `byte_pos`.
fn find_enclosing_raw_pair(
    full: &str,
    byte_pos: usize,
) -> Option<(&'static str, usize, usize, usize, usize)> {
    let before = &full[..byte_pos];
    let after = &full[byte_pos..];
    for delim in ["**", "~~", "==", "*", "`"] {
        let Some(open_byte) = find_last_matching_delim(before, delim) else {
            continue;
        };
        // Ensure `before` actually has an odd (unclosed) count of `delim`.
        if !has_unclosed_delim(before, delim) {
            continue;
        }
        let Some(close_rel) = find_first_matching_delim(after, delim) else {
            continue;
        };
        let open_end = open_byte + delim.len();
        let close_byte = byte_pos + close_rel;
        let close_end = close_byte + delim.len();
        if close_byte <= open_end {
            continue;
        }
        let inner = &full[open_end..close_byte];
        if inner.contains('\n') {
            continue;
        }
        if delim != "`"
            && (inner.starts_with(char::is_whitespace) || inner.ends_with(char::is_whitespace))
        {
            continue;
        }
        return Some((delim, open_byte, open_end, close_byte, close_end));
    }
    None
}

fn find_last_matching_delim(s: &str, delim: &str) -> Option<usize> {
    let mut search_end = s.len();
    while let Some(idx) = s[..search_end].rfind(delim) {
        if is_exact_delim_at(s, idx, delim) {
            return Some(idx);
        }
        search_end = idx;
    }
    None
}

fn find_first_matching_delim(s: &str, delim: &str) -> Option<usize> {
    let mut start = 0;
    while let Some(rel) = s[start..].find(delim) {
        let idx = start + rel;
        if is_exact_delim_at(s, idx, delim) {
            return Some(idx);
        }
        start = idx + delim.len();
    }
    None
}

fn is_exact_delim_at(s: &str, idx: usize, delim: &str) -> bool {
    let bytes = s.as_bytes();
    if is_escaped_byte(bytes, idx) {
        return false;
    }
    let b = delim.as_bytes()[0];
    let prev_same = idx > 0 && bytes[idx - 1] == b;
    let next_same = bytes.get(idx + delim.len()) == Some(&b);
    !prev_same && !next_same
}
