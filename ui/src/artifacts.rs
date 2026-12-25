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

    /// A short title for the preview header and artifact card.
    pub fn title(&self) -> String {
        format!("preview.{}", extension(&self.lang))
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
}
