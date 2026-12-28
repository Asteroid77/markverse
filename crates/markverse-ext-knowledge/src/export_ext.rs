//! CSP-safe, zero-JS HTML export enhancement for glossary term capsules.

use crate::glossary::{GlossaryIndex, TermScope, find_auto_terms};

/// Pure CSS rules for exported term capsules and hover/focus tooltips.
/// Uses MarkVerse's existing CSS custom properties (`--accent`, `--paper`, `--rail`, `--edge`, `--ink`, `--muted`).
pub const EXPORT_TERM_CSS: &str = r#"
.mv-term {
  position: relative;
  display: inline-block;
  padding: 0 5px;
  margin: 0 1px;
  border-radius: 999px;
  background: color-mix(in srgb, var(--accent, #d16441) 11%, transparent);
  border: 1px solid color-mix(in srgb, var(--accent, #d16441) 28%, transparent);
  color: inherit;
  cursor: help;
  text-decoration: none;
  line-height: 1.45;
  transition: background 120ms ease, border-color 120ms ease;
}
.mv-term.mv-term-unresolved {
  border-style: dashed;
  background: transparent;
}
.mv-term:hover,
.mv-term:focus-visible {
  background: color-mix(in srgb, var(--accent, #d16441) 18%, transparent);
  border-color: color-mix(in srgb, var(--accent, #d16441) 52%, transparent);
  outline: none;
}
.mv-term-tip {
  visibility: hidden;
  opacity: 0;
  pointer-events: none;
  position: absolute;
  left: 50%;
  bottom: calc(100% + 8px);
  transform: translateX(-50%) translateY(4px);
  min-width: 180px;
  max-width: 320px;
  width: max-content;
  padding: 8px 11px;
  border-radius: 10px;
  background: var(--paper, #ffffff);
  color: var(--ink, #1f1f1f);
  border: 1px solid var(--edge, rgba(0, 0, 0, 0.14));
  box-shadow: 0 8px 24px rgba(0, 0, 0, 0.14);
  font-size: 0.84em;
  line-height: 1.5;
  font-weight: 400;
  text-align: left;
  white-space: normal;
  z-index: 40;
  transition: opacity 130ms ease, transform 130ms ease;
}
.mv-term:hover .mv-term-tip,
.mv-term:focus-visible .mv-term-tip {
  visibility: visible;
  opacity: 1;
  transform: translateX(-50%) translateY(0);
}
.mv-term-tip-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  margin-bottom: 4px;
  font-weight: 600;
}
.mv-term-tip-scope {
  font-size: 0.78em;
  font-weight: 400;
  color: var(--muted, #666);
}
@media print {
  .mv-term {
    background: none;
    border: none;
    border-bottom: 1px dotted currentColor;
    border-radius: 0;
    padding: 0;
  }
  .mv-term-tip {
    display: none;
  }
}
"#;

fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

fn unescape_basic_html(s: &str) -> String {
    // Decode `&amp;` LAST so `&amp;lt;` becomes `&lt;` instead of `<`.
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

fn render_capsule_html(
    label_html: &str,
    term: &str,
    def: Option<&str>,
    scope: TermScope,
) -> String {
    let cls = if def.is_some() {
        "mv-term"
    } else {
        "mv-term mv-term-unresolved"
    };
    let tip_body = match def {
        Some(d) => escape_html(d),
        None => "待补充术语解释".to_owned(),
    };
    let scope_label = escape_html(scope.label_zh());
    let title_html = escape_html(term);
    format!(
        "<span class=\"{cls}\" tabindex=\"0\">{label_html}<span class=\"mv-term-tip\"><span class=\"mv-term-tip-head\"><span>{title_html}</span><span class=\"mv-term-tip-scope\">{scope_label}</span></span><span>{tip_body}</span></span></span>"
    )
}

/// Upgrade exported HTML `<a href="term:...">` links (and optionally auto-matched glossary
/// terms in safe prose text segments) into CSP-safe interactive capsules.
pub fn enhance_exported_html(
    body_html: &str,
    index: &GlossaryIndex,
    auto_highlight: bool,
) -> String {
    let upgraded_links = upgrade_term_links(body_html, index);
    if !auto_highlight || index.is_empty() {
        return upgraded_links;
    }
    highlight_auto_terms_in_html(&upgraded_links, index)
}

fn scan_html_tag_end(html: &str, start: usize) -> Option<usize> {
    let rest = html.get(start..)?;
    if let Some(after) = rest.strip_prefix("<!--") {
        let rel = after.find("-->")?;
        return Some(start + 4 + rel + 2);
    }
    if let Some(after) = rest.strip_prefix("<![CDATA[") {
        let rel = after.find("]]>")?;
        return Some(start + 9 + rel + 2);
    }
    let bytes = rest.as_bytes();
    let mut i = 1usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'>' {
            return Some(start + i);
        }
        i += 1;
    }
    None
}

/// Find the closing tag `</script>` or `</style>` (case-insensitive) starting at `from`,
/// returning the byte index immediately after its `>`.
fn scan_raw_html_element_end(html: &str, from: usize, tag_name: &str) -> usize {
    let needle = format!("</{tag_name}");
    let lower = html[from..].to_ascii_lowercase();
    let mut search = 0usize;
    while let Some(rel) = lower[search..].find(&needle) {
        let pos = search + rel;
        let after_name = pos + needle.len();
        let bytes = lower.as_bytes();
        if matches!(
            bytes.get(after_name).copied(),
            Some(b'>' | b' ' | b'\t' | b'\r' | b'\n')
        ) && let Some(gt_rel) = lower[after_name..].find('>')
        {
            return from + after_name + gt_rel + 1;
        }
        search = after_name;
    }
    html.len()
}

/// Match an opaque HTML character/numeric reference starting at `&` (e.g. `&mdash;`, `&copy;`,
/// `&#8212;`, `&#x2014;`) and return its total byte length so auto-term matching never splits
/// inside an entity name.
fn match_opaque_html_entity(rest: &str) -> Option<usize> {
    let bytes = rest.as_bytes();
    if bytes.first() != Some(&b'&') {
        return None;
    }
    let semi = rest[1..].find(';')?;
    if semi == 0 || semi > 32 {
        return None;
    }
    let body = &bytes[1..1 + semi];
    let valid = if body.first() == Some(&b'#') {
        let num = &body[1..];
        if num.first().is_some_and(|b| *b == b'x' || *b == b'X') {
            num.len() > 1 && num[1..].iter().all(u8::is_ascii_hexdigit)
        } else {
            !num.is_empty() && num.iter().all(u8::is_ascii_digit)
        }
    } else {
        body.iter().all(u8::is_ascii_alphanumeric)
    };
    valid.then_some(semi + 2)
}

/// Decode basic XML/HTML entities in `segment` while maintaining an exact byte-offset map
/// from each decoded byte boundary back to its starting byte in `segment`, plus excluded ranges
/// for opaque named/numeric entities (`&mdash;`, `&copy;`, `&#8212;`) so they copy verbatim
/// without double-escaping or partial-entity term matches.
fn decode_segment_with_raw_map(segment: &str) -> (String, Vec<usize>, Vec<std::ops::Range<usize>>) {
    let mut decoded = String::with_capacity(segment.len());
    let mut raw_map = Vec::with_capacity(segment.len() + 1);
    let mut excluded = Vec::new();
    let bytes = segment.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'&' {
            let rest = &segment[i..];
            let basic = if rest.starts_with("&lt;") {
                Some(('<', 4))
            } else if rest.starts_with("&gt;") {
                Some(('>', 4))
            } else if rest.starts_with("&quot;") {
                Some(('"', 6))
            } else if rest.starts_with("&#39;") {
                Some(('\'', 5))
            } else if rest.starts_with("&apos;") {
                Some(('\'', 6))
            } else if rest.starts_with("&amp;") {
                Some(('&', 5))
            } else if rest.starts_with("&nbsp;") {
                Some((' ', 6))
            } else {
                None
            };
            if let Some((ch, ent_len)) = basic {
                let mut buf = [0u8; 4];
                let enc = ch.encode_utf8(&mut buf);
                for _ in enc.as_bytes() {
                    raw_map.push(i);
                }
                decoded.push(ch);
                i += ent_len;
                continue;
            }
            if let Some(ent_len) = match_opaque_html_entity(rest) {
                let dec_start = decoded.len();
                for off in 0..ent_len {
                    raw_map.push(i + off);
                }
                decoded.push_str(&rest[..ent_len]);
                excluded.push(dec_start..decoded.len());
                i += ent_len;
                continue;
            }
        }
        let ch = segment[i..].chars().next().unwrap();
        let clen = ch.len_utf8();
        for b_off in 0..clen {
            raw_map.push(i + b_off);
        }
        decoded.push(ch);
        i += clen;
    }
    raw_map.push(segment.len());
    (decoded, raw_map, excluded)
}

fn upgrade_term_links(html: &str, index: &GlossaryIndex) -> String {
    let mut out = String::with_capacity(html.len() + 128);
    let bytes = html.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            let next = html[i..].find('<').map_or(html.len(), |r| i + r);
            out.push_str(&html[i..next]);
            i = next;
            continue;
        }
        let Some(tag_end) = scan_html_tag_end(html, i) else {
            out.push_str(&html[i..]);
            break;
        };
        let open_tag = &html[i..=tag_end];
        if open_tag.starts_with("<!--") || open_tag.starts_with("<![CDATA[") {
            out.push_str(open_tag);
            i = tag_end + 1;
            continue;
        }
        let lower = open_tag.to_ascii_lowercase();
        let tag_name = extract_tag_name(&lower);
        if !lower.starts_with("</")
            && !lower.ends_with("/>")
            && matches!(tag_name, "script" | "style")
        {
            let raw_end = scan_raw_html_element_end(html, tag_end + 1, tag_name);
            out.push_str(&html[i..raw_end]);
            i = raw_end;
            continue;
        }
        if tag_name == "a"
            && !lower.starts_with("</")
            && !lower.ends_with("/>")
            && let Some(raw_href) = extract_href_attr(open_tag)
            && let Some(close_rel) = html[tag_end + 1..].find("</a>")
        {
            let inner_start = tag_end + 1;
            let inner_end = inner_start + close_rel;
            let inner_html = &html[inner_start..inner_end];
            let unescaped_href = unescape_basic_html(&raw_href);
            let plain_label = strip_tags(inner_html);
            if let Some(resolved) = index.resolve_explicit(&plain_label, &unescaped_href) {
                out.push_str(&render_capsule_html(
                    inner_html,
                    &resolved.term,
                    resolved.definition.as_deref(),
                    resolved.scope,
                ));
                i = inner_end + 4;
                continue;
            }
        }
        out.push_str(open_tag);
        i = tag_end + 1;
    }
    out
}

fn extract_href_attr(open_tag: &str) -> Option<String> {
    let bytes = open_tag.as_bytes();
    let mut search_from = 0usize;
    while let Some(rel) = open_tag[search_from..].find("href=\"") {
        let idx = search_from + rel;
        if idx > 0 && bytes[idx - 1].is_ascii_whitespace() {
            let rest = &open_tag[idx + 6..];
            let end = rest.find('"')?;
            return Some(rest[..end].to_owned());
        }
        search_from = idx + 6;
    }
    None
}

fn strip_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for ch in s.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    unescape_basic_html(&out)
}

fn is_html_void_tag(name: &str) -> bool {
    matches!(
        name,
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

fn highlight_auto_terms_in_html(html: &str, index: &GlossaryIndex) -> String {
    let mut out = String::with_capacity(html.len() + 256);
    // Stack of open elements tracked whenever we are inside a skipped subtree (`(tag_name, is_skip_root)`).
    let mut skip_stack: Vec<(String, bool)> = Vec::new();
    let mut skip_roots: usize = 0;
    let mut i = 0usize;
    let bytes = html.as_bytes();

    while i < bytes.len() {
        if bytes[i] == b'<' {
            let Some(end) = scan_html_tag_end(html, i) else {
                out.push_str(&html[i..]);
                break;
            };
            let tag = &html[i..=end];
            if tag.starts_with("<!--")
                || tag.starts_with("<![CDATA[")
                || tag.starts_with("<!")
                || tag.starts_with("<?")
            {
                out.push_str(tag);
                i = end + 1;
                continue;
            }
            let lower = tag.to_ascii_lowercase();
            let is_closing = lower.starts_with("</");
            let is_self_closing = lower.ends_with("/>");
            let tag_name = extract_tag_name(&lower);
            if !is_closing && !is_self_closing && matches!(tag_name, "script" | "style") {
                let raw_end = scan_raw_html_element_end(html, end + 1, tag_name);
                out.push_str(&html[i..raw_end]);
                i = raw_end;
                continue;
            }
            let is_skip_root = matches!(
                tag_name,
                "pre"
                    | "code"
                    | "kbd"
                    | "a"
                    | "svg"
                    | "math"
                    | "style"
                    | "script"
                    | "h1"
                    | "h2"
                    | "h3"
                    | "h4"
                    | "h5"
                    | "h6"
            ) || (tag_name == "span" && lower.contains("mv-term"));

            if is_closing {
                if let Some(pos) = skip_stack.iter().rposition(|(name, _)| name == tag_name) {
                    for (_, was_root) in skip_stack.drain(pos..) {
                        if was_root {
                            skip_roots = skip_roots.saturating_sub(1);
                        }
                    }
                }
            } else if !is_self_closing && !is_html_void_tag(tag_name) && !tag_name.is_empty() {
                if is_skip_root {
                    skip_roots += 1;
                    skip_stack.push((tag_name.to_owned(), true));
                } else if skip_roots > 0 {
                    // Track nested plain tags (e.g. `<span>` inside `<h1>` or `mv-term`) so
                    // their closing tags only pop themselves and never prematurely drain `skip_roots`.
                    skip_stack.push((tag_name.to_owned(), false));
                }
            }

            out.push_str(tag);
            i = end + 1;
        } else {
            let next_tag = html[i..].find('<').map_or(html.len(), |r| i + r);
            let segment = &html[i..next_tag];
            if skip_roots > 0 || segment.trim().is_empty() {
                out.push_str(segment);
            } else {
                // Decode basic entities with an exact byte map back to `segment` so matching
                // finds terms like `R&D` while untouched entities (`&nbsp;`, `&mdash;`, `&copy;`) copy verbatim.
                let (decoded, raw_map, excluded) = decode_segment_with_raw_map(segment);
                let hits = find_auto_terms(&decoded, &excluded, index);
                if hits.is_empty() {
                    out.push_str(segment);
                } else {
                    let mut raw_pos = 0usize;
                    for hit in hits {
                        let raw_start = raw_map[hit.byte_range.start];
                        let raw_end = raw_map[hit.byte_range.end];
                        out.push_str(&segment[raw_pos..raw_start]);
                        let matched_raw_html = &segment[raw_start..raw_end];
                        out.push_str(&render_capsule_html(
                            matched_raw_html,
                            &hit.entry.term,
                            Some(&hit.entry.definition),
                            hit.entry.scope,
                        ));
                        raw_pos = raw_end;
                    }
                    out.push_str(&segment[raw_pos..]);
                }
            }
            i = next_tag;
        }
    }
    out
}

fn extract_tag_name(lower_tag: &str) -> &str {
    let trimmed = lower_tag
        .trim_start_matches('<')
        .trim_start_matches('/')
        .trim_end_matches('>');
    trimmed
        .split(|c: char| c.is_ascii_whitespace() || c == '/')
        .next()
        .unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::glossary::TermEntry;

    #[test]
    fn upgrades_explicit_and_auto_terms_without_touching_code() {
        let idx = GlossaryIndex::build(
            vec![TermEntry {
                id: None,
                term: "GPUI".into(),
                definition: "Rust GPU UI".into(),
                scope: TermScope::Document,
            }],
            vec![],
            vec![],
        );
        let html = "<p>了解 <a href=\"term:\">GPUI</a> 和 <code>GPUI</code> 与 GPUI。</p>";
        let out = enhance_exported_html(html, &idx, true);
        assert!(
            out.contains("<span class=\"mv-term\" tabindex=\"0\">GPUI<span class=\"mv-term-tip\">")
        );
        assert!(out.contains("<code>GPUI</code>"));
        assert_eq!(out.matches("class=\"mv-term\"").count(), 2);
    }

    #[test]
    fn skips_mathml_nested_spans_and_handles_html_entities_safely() {
        let idx = GlossaryIndex::build(
            vec![
                TermEntry {
                    id: None,
                    term: "R&D".into(),
                    definition: "研发投入".into(),
                    scope: TermScope::Document,
                },
                TermEntry {
                    id: None,
                    term: "PE".into(),
                    definition: "市盈率".into(),
                    scope: TermScope::Document,
                },
            ],
            vec![],
            vec![],
        );
        let html = "<h1><span>标题</span> PE</h1><p><math><mi>PE</mi></math> 关注 R&amp;D 与 &amp;lt;tag&amp;gt; 和 PE。</p>";
        let out = enhance_exported_html(html, &idx, true);
        // Nested <span> inside <h1> must not cause PE in <h1> to be highlighted.
        assert!(out.contains("<h1><span>标题</span> PE</h1>"));
        // MathML content must stay untouched.
        assert!(out.contains("<math><mi>PE</mi></math>"));
        // R&D matches via decoded entity and re-escapes cleanly; &amp;lt; stays escaped.
        assert!(out.contains("R&amp;D<span class=\"mv-term-tip\">"));
        assert!(out.contains("&amp;lt;tag&amp;gt;"));
        assert_eq!(out.matches("class=\"mv-term\"").count(), 2);
    }

    #[test]
    fn preserves_comments_scripts_quoted_gt_and_named_entities() {
        let idx = GlossaryIndex::build(
            vec![
                TermEntry {
                    id: None,
                    term: "PE".into(),
                    definition: "市盈率".into(),
                    scope: TermScope::Document,
                },
                TermEntry {
                    id: None,
                    term: "copy".into(),
                    definition: "复制".into(),
                    scope: TermScope::Document,
                },
            ],
            vec![],
            vec![],
        );
        let html = concat!(
            "<!-- comment a > b PE -->",
            "<script>if (a < b && c > d) { const x = 'PE'; }</script>",
            "<div title=\"x > y PE\">PE&nbsp;&mdash;&copy;2026</div>"
        );
        let out = enhance_exported_html(html, &idx, true);
        assert!(out.contains("<!-- comment a > b PE -->"));
        assert!(out.contains("<script>if (a < b && c > d) { const x = 'PE'; }</script>"));
        assert!(out.contains("<div title=\"x > y PE\">"));
        assert!(out.contains("&nbsp;&mdash;&copy;2026"));
        // Only the prose `PE` inside `<div>` should be wrapped; `copy` inside `&copy;` must not.
        assert_eq!(out.matches("class=\"mv-term\"").count(), 1);
    }
}
