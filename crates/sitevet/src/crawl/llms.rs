//! `/llms.txt` (llmstxt.org): a Markdown file that points language models at a site's key pages.

use serde::{Deserialize, Serialize};

use crate::rules::kit::re;

/// `/llms.txt` as fetched once per audit.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub struct LlmsInfo {
    /// True when it answered 2xx.
    pub exists: bool,
    pub status: u16,
    /// True when it follows the format: an `# H1` title as the first line with content.
    pub valid: bool,
    /// The H1 title.
    pub title: Option<String>,
    /// Markdown links in its lists (`- [name](url)`).
    pub links: u32,
    /// True when it answered with a web page, as sites do that serve one page for every path.
    #[serde(default)]
    pub html: bool,
    /// What agents need and the file lacks: a heading, a link, or some text.
    #[serde(default)]
    pub problems: Vec<String>,
}

/// True for a web page served where a text or JSON file was asked for.
pub(crate) fn is_html(body: &str) -> bool {
    re(r"(?i)^\s*(?:<!--(?s:.*?)-->\s*)*<(?:!doctype\s+html|html|head|body|meta|title|script|style|link)\b")
        .is_match(body)
}

impl LlmsInfo {
    pub(crate) fn parse(status: u16, content: &str) -> Self {
        let content = content.trim_start_matches('\u{feff}');
        let title = content
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .and_then(|l| l.strip_prefix("# "))
            .map(|t| t.trim().to_string());
        let links = content
            .lines()
            .map(str::trim_start)
            .filter(|l| l.starts_with("- ") || l.starts_with("* "))
            .filter(|l| l.contains("](") && l.contains('['))
            .count() as u32;
        // Lighthouse's three checks, looser than `valid`: the heading may come later in the file.
        let mut problems = Vec::new();
        if !re(r"(?m)^[ \t]*#[ \t]+\S").is_match(content) {
            problems.push("no \"# Title\" heading".to_string());
        }
        if !re(r"\[[^\[\]\r\n]+\]\([^)\r\n]+\)").is_match(content) {
            problems.push("no [name](url) links".to_string());
        }
        if content.trim().chars().count() < 50 {
            problems.push("under 50 characters of text".to_string());
        }
        Self { exists: true, status, valid: title.is_some(), title, links, html: is_html(content), problems }
    }
}

#[cfg(test)]
mod tests {
    use super::LlmsInfo;

    #[test]
    fn reads_the_title_and_links() {
        let ok = LlmsInfo::parse(
            200,
            "\n# Garden shop\n\n> Tools and seeds.\n\n## Docs\n\n- [Guide](https://a.com/g): start here\n- [FAQ](https://a.com/f)\n",
        );
        assert!(ok.valid);
        assert_eq!((ok.title.as_deref(), ok.links), (Some("Garden shop"), 2));
        let html = LlmsInfo::parse(200, "<!doctype html><title>Not found</title>");
        assert!(!html.valid);
        assert!(!LlmsInfo::parse(200, "## Docs only").valid);
    }

    #[test]
    fn names_what_agents_miss() {
        let good = "Intro line\n\n# Garden shop\n\nSee the [planting guide](https://a.com/guide) to begin.\n";
        assert!(LlmsInfo::parse(200, good).problems.is_empty());
        assert_eq!(LlmsInfo::parse(200, "").problems.len(), 3);
        assert_eq!(LlmsInfo::parse(200, &good.replace("# ", "#")).problems, ["no \"# Title\" heading"]);
        assert_eq!(LlmsInfo::parse(200, &good.replace("](", "] (")).problems, ["no [name](url) links"]);
        assert!(LlmsInfo::parse(200, "\n<!-- app --><!DOCTYPE html><p>").html);
        assert!(!LlmsInfo::parse(200, good).html && !LlmsInfo::parse(200, "# About the <html> tag").html);
    }
}
