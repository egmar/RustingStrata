//! Artifact extraction: fenced code blocks in a reply that can be previewed
//! (HTML/SVG pages), the same idea as the web chat page's preview pane.

/// One previewable block of a reply.
#[derive(Clone, Debug, PartialEq)]
pub struct Artifact {
    /// The fence language, lowercased (`html`, `svg`, ...).
    pub lang: String,
    pub code: String,
}

impl Artifact {
    pub fn size_label(&self) -> String {
        let n = self.code.len();
        if n >= 1024 {
            format!("{:.1} KB", n as f64 / 1024.0)
        } else {
            format!("{n} B")
        }
    }

    /// A short title for the preview header and artifact card (issue #62):
    /// the content-derived title when there is one, else `preview.{ext}`.
    pub fn title(&self) -> String {
        derive_title(&self.lang, &self.code)
            .unwrap_or_else(|| format!("preview.{}", extension(&self.lang)))
    }
}

fn extension(lang: &str) -> &str {
    match lang {
        "htm" | "html" => "html",
        "svg" | "xml" => "svg",
        other => other,
    }
}

/// Languages rendered as live pages in the preview pane.
pub fn is_previewable(lang: &str) -> bool {
    matches!(lang, "html" | "htm" | "svg" | "xml")
}

/// Issue #62: derive a meaningful card title from the artifact's code.
/// Pure and unit-tested; returns `None` when the code offers no usable
/// title, so the caller falls back to `preview.{ext}`.
///
/// Parsing rules (deliberate decisions, documented for QA):
/// - Applies to HTML-family artifacts only (`html`/`htm`). SVG/XML keep the
///   `preview.{ext}` fallback: an SVG `<title>` is an accessibility tooltip,
///   not a page title, and XML prologs make a "leading comment" ambiguous.
/// - The FIRST `<title>` element in document order wins; later ones are
///   ignored. Tag matching is ASCII case-insensitive (`<TITLE>` counts) and
///   attributes on the tag are allowed (`<title lang="en">`). The element
///   must be closed (`</title>`); an unclosed `<title>` is ignored, and a
///   `<title` prefix that is not a tag open (e.g. `<titlex>`) does not count.
/// - The title text is the raw text between the tags with leading/trailing
///   whitespace trimmed. HTML entities are NOT decoded (`&amp;` stays
///   `&amp;`). An empty or whitespace-only title counts as missing (the
///   search does not continue to later `<title>` elements).
/// - If there is no usable `<title>`, a LEADING HTML comment is used: the
///   code's first non-whitespace characters must be `<!--`; the comment body
///   up to the closing `-->` is trimmed and used. A comment appearing after
///   a doctype, prolog or any other content is NOT leading and is ignored,
///   as is an unclosed comment. An empty comment counts as missing.
/// - Anything else (non-HTML lang, no title, no leading comment) yields
///   `None`.
pub fn derive_title(lang: &str, code: &str) -> Option<String> {
    if !matches!(lang, "html" | "htm") {
        return None;
    }
    title_element(code).or_else(|| leading_comment(code))
}

/// The trimmed raw text of the first closed `<title>` element, or `None`.
/// `to_ascii_lowercase` preserves byte lengths, so offsets found in the
/// lowercased copy index the original safely.
fn title_element(code: &str) -> Option<String> {
    let lower = code.to_ascii_lowercase();
    let start = lower.find("<title")?;
    let after = start + "<title".len();
    // The byte after "<title" must end the tag name, so `<titlex>` and
    // `<title-foo>` do not match.
    match lower.as_bytes().get(after) {
        Some(b'>') | Some(b'/') | Some(b' ') | Some(b'\t') | Some(b'\n') | Some(b'\r') => {}
        _ => return None,
    }
    let tag_end = lower[after..].find('>')? + after;
    let close = lower[tag_end + 1..].find("</title")? + tag_end + 1;
    let text = code[tag_end + 1..close].trim();
    if text.is_empty() {
        None
    } else {
        Some(text.to_string())
    }
}

/// The trimmed body of a LEADING HTML comment (the code's first
/// non-whitespace characters are `<!--`), or `None`.
fn leading_comment(code: &str) -> Option<String> {
    let body = code.trim_start().strip_prefix("<!--")?;
    let end = body.find("-->")?;
    let text = body[..end].trim();
    if text.is_empty() {
        None
    } else {
        Some(text.to_string())
    }
}

/// Extract fenced code blocks (```lang ... ```) from a reply. Blocks without a
/// language or with an unknown one are returned too (lang = ""), so the caller
/// can show them as plain code cards; only [`is_previewable`] ones get a live
/// preview.
pub fn extract(content: &str) -> Vec<Artifact> {
    let mut out = Vec::new();
    let mut lines = content.lines().peekable();
    while let Some(line) = lines.next() {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix("```") {
            let lang = rest.trim().to_lowercase();
            let mut code = String::new();
            let mut closed = false;
            for l in lines.by_ref() {
                if l.trim_start().starts_with("```") {
                    closed = true;
                    break;
                }
                if !code.is_empty() {
                    code.push('\n');
                }
                code.push_str(l);
            }
            if closed || !code.is_empty() {
                out.push(Artifact { lang, code });
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_fenced_blocks_with_language() {
        let reply = "Here you go:\n\n```html\n<html><body>hi</body></html>\n```\n\nDone.";
        let a = extract(reply);
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].lang, "html");
        assert_eq!(a[0].code, "<html><body>hi</body></html>");
        assert!(is_previewable(&a[0].lang));
        assert_eq!(a[0].title(), "preview.html");
    }

    #[test]
    fn extracts_multiple_blocks_and_plain_code() {
        let reply = "```svg\n<svg/>\n```\ntext\n```rust\nfn main() {}\n```\n";
        let a = extract(reply);
        assert_eq!(a.len(), 2);
        assert_eq!(a[0].lang, "svg");
        assert_eq!(a[1].lang, "rust");
        assert!(!is_previewable(&a[1].lang));
    }

    #[test]
    fn unclosed_block_still_yields_content() {
        let a = extract("```html\n<p>partial");
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].code, "<p>partial");
    }

    #[test]
    fn no_blocks_no_artifacts() {
        assert!(extract("just prose, no fences").is_empty());
        assert!(extract("").is_empty());
    }

    #[test]
    fn size_label_and_extension() {
        let a = Artifact { lang: "htm".into(), code: "x".repeat(2048) };
        assert_eq!(a.size_label(), "2.0 KB");
        assert_eq!(a.title(), "preview.html");
        let b = Artifact { lang: "svg".into(), code: "x".repeat(10) };
        assert_eq!(b.size_label(), "10 B");
        assert_eq!(b.title(), "preview.svg");
    }

    // ----- issue #62: title derivation -----

    #[test]
    fn title_from_title_element() {
        let code = "<html><head><title>My Page</title></head><body>hi</body></html>";
        assert_eq!(derive_title("html", code), Some("My Page".to_string()));
        let a = Artifact { lang: "html".into(), code: code.into() };
        assert_eq!(a.title(), "My Page");
    }

    #[test]
    fn title_fallback_when_missing() {
        assert_eq!(derive_title("html", "<html><body>hi</body></html>"), None);
        let a = Artifact { lang: "html".into(), code: "<p>x</p>".into() };
        assert_eq!(a.title(), "preview.html");
    }

    #[test]
    fn empty_title_counts_as_missing() {
        // Whitespace-only title: missing, and the search does NOT continue
        // to a later <title> element (first element wins, even when empty).
        let code = "<title>  </title><title>Later</title>";
        assert_eq!(derive_title("html", code), None);
    }

    #[test]
    fn uppercase_title_tag_matches() {
        let code = "<HTML><HEAD><TITLE>My Page</TITLE></HEAD></HTML>";
        assert_eq!(derive_title("html", code), Some("My Page".to_string()));
    }

    #[test]
    fn entities_are_not_decoded() {
        let code = "<title>Tom &amp; Jerry &lt;3</title>";
        assert_eq!(
            derive_title("html", code),
            Some("Tom &amp; Jerry &lt;3".to_string())
        );
    }

    #[test]
    fn leading_comment_supplies_title() {
        let code = "<!-- My Page -->\n<html><body>hi</body></html>";
        assert_eq!(derive_title("html", code), Some("My Page".to_string()));
        // Leading whitespace before the comment is fine.
        let code = "  \n<!-- Spaced -->\n<p>x</p>";
        assert_eq!(derive_title("html", code), Some("Spaced".to_string()));
    }

    #[test]
    fn comment_after_other_content_is_not_leading() {
        let code = "<!DOCTYPE html>\n<!-- Not leading -->\n<html></html>";
        assert_eq!(derive_title("html", code), None);
        let code = "<html><!-- Not leading either --></html>";
        assert_eq!(derive_title("html", code), None);
    }

    #[test]
    fn first_of_multiple_titles_wins() {
        let code = "<title>First</title><title>Second</title>";
        assert_eq!(derive_title("html", code), Some("First".to_string()));
    }

    #[test]
    fn title_element_beats_leading_comment() {
        let code = "<!-- Comment -->\n<title>Element</title>";
        assert_eq!(derive_title("html", code), Some("Element".to_string()));
    }

    #[test]
    fn non_html_langs_keep_fallback() {
        // A rust fence is a Block::Code card, not an artifact card, but the
        // pure function must still refuse to derive for non-HTML langs.
        assert_eq!(derive_title("rust", "<title>x</title>"), None);
        // SVG/XML keep preview.{ext} even with a <title> (SVG <title> is an
        // accessibility tooltip, not a page title).
        let svg = Artifact { lang: "svg".into(), code: "<svg><title>Icon</title></svg>".into() };
        assert_eq!(svg.title(), "preview.svg");
        assert_eq!(derive_title("xml", "<title>x</title>"), None);
    }

    #[test]
    fn unclosed_title_is_ignored() {
        assert_eq!(derive_title("html", "<title>Never closed"), None);
        // <titlex> is not a <title> tag open.
        assert_eq!(derive_title("html", "<titlex>y</titlex>"), None);
    }

    #[test]
    fn title_tag_may_carry_attributes() {
        let code = "<title lang=\"en\">Attributed</title>";
        assert_eq!(derive_title("html", code), Some("Attributed".to_string()));
    }

    #[test]
    fn unclosed_or_empty_comment_is_ignored() {
        assert_eq!(derive_title("html", "<!-- never closed"), None);
        assert_eq!(derive_title("html", "<!-- --><p>x</p>"), None);
    }

    #[test]
    fn title_text_is_trimmed() {
        let code = "<title>\n  Padded Page \n</title>";
        assert_eq!(derive_title("html", code), Some("Padded Page".to_string()));
    }
}

