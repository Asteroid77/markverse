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

fn upgrade_term_links(html: &str, index: &GlossaryIndex) -> String {
    let mut out = String::with_capacity(html.len() + 128);
    let mut cursor = 0usize;
    while let Some(rel) = html[cursor..].find("<a ") {
        let start = cursor + rel;
        out.push_str(&html[cursor..start]);
        let Some(tag_end_rel) = html[start..].find('>') else {
            out.push_str(&html[start..]);
            return out;
        };
        let tag_end = start + tag_end_rel;
        let open_tag = &html[start..=tag_end];
        let Some(close_rel) = html[tag_end + 1..].find("</a>") else {
            out.push_str(&html[start..]);
            return out;
        };
        let inner_start = tag_end + 1;
        let inner_end = inner_start + close_rel;
        let inner_html = &html[inner_start..inner_end];

        if let Some(raw_href) = extract_href_attr(open_tag) {
            let unescaped_href = unescape_basic_html(&raw_href);
            let plain_label = strip_tags(inner_html);
            if let Some(resolved) = index.resolve_explicit(&plain_label, &unescaped_href) {
                out.push_str(&render_capsule_html(
                    inner_html,
                    &resolved.term,
                    resolved.definition.as_deref(),
                    resolved.scope,
                ));
                cursor = inner_end + 4;
                continue;
            }
        }

        out.push_str(&html[start..inner_end + 4]);
        cursor = inner_end + 4;
    }
    out.push_str(&html[cursor..]);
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
            let Some(end_rel) = html[i..].find('>') else {
                out.push_str(&html[i..]);
                break;
            };
            let end = i + end_rel;
            let tag = &html[i..=end];
            if tag.starts_with("<!--") || tag.starts_with("<!") || tag.starts_with("<?") {
                out.push_str(tag);
                i = end + 1;
                continue;
            }
            let lower = tag.to_ascii_lowercase();
            let is_closing = lower.starts_with("</");
            let is_self_closing = lower.ends_with("/>");
            let tag_name = extract_tag_name(&lower);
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
                // Decode entities before matching so `&amp;` isn't corrupted and terms like `R&D` match.
                let decoded = unescape_basic_html(segment);
                let hits = find_auto_terms(&decoded, &[], index);
                if hits.is_empty() {
                    out.push_str(segment);
                } else {
                    let mut pos = 0usize;
                    for hit in hits {
                        out.push_str(&escape_html(&decoded[pos..hit.byte_range.start]));
                        let matched_escaped = escape_html(&decoded[hit.byte_range.clone()]);
                        out.push_str(&render_capsule_html(
                            &matched_escaped,
                            &hit.entry.term,
                            Some(&hit.entry.definition),
                            hit.entry.scope,
                        ));
                        pos = hit.byte_range.end;
                    }
                    out.push_str(&escape_html(&decoded[pos..]));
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
}
