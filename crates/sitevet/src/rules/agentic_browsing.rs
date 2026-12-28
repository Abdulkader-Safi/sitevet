//! WebMCP forms: `toolname` and `tooldescription` turn a form into a tool an AI agent can call.
//! What counts as broken follows Chrome 159 and its `FormModelContext*` issues. The other checks
//! in this category look at the whole site, so they are in `site/agentic.rs`.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use scraper::{ElementRef, Html};

use super::kit::{all, clip};
use crate::{Rule, RuleResult as R};

const CATEGORY: &str = "agentic-browsing";
pub(crate) const WEBMCP_FORMS: &str = "agentic-browsing/webmcp-forms";

/// Each field walks up the page and each form is reported, so a hostile page can't be allowed any
/// number of them.
// ponytail: forms and fields past these are ignored without a note. Real pages have far fewer.
const MAX_FORMS: usize = 500;
const MAX_FIELDS: usize = 2_000;
const MAX_DEPTH: usize = 1_000;

pub(super) fn rules() -> Vec<Arc<dyn Rule>> {
    vec![Arc::new(WebMcpForms)]
}

/// One `<form>` and what an agent can make of it.
pub(crate) struct Form {
    /// The opening tag, for evidence.
    pub(crate) tag: String,
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) fields: usize,
    /// True with `toolname` or `tooldescription`: the page offers this form to agents.
    pub(crate) is_tool: bool,
    /// Why agents can't use it.
    pub(crate) problems: Vec<String>,
    /// What would help agents fill it in.
    pub(crate) suggestions: Vec<String>,
}

fn attr<'a>(e: &ElementRef<'a>, name: &str) -> &'a str {
    e.value().attr(name).unwrap_or("").trim()
}

fn inside<'a>(e: &ElementRef<'a>, tag: &str) -> Vec<ElementRef<'a>> {
    e.ancestors().take(MAX_DEPTH).filter_map(ElementRef::wrap).filter(|a| a.value().name() == tag).collect()
}

pub(crate) fn forms(dom: &Html) -> Vec<Form> {
    let forms: Vec<ElementRef> = all(dom, "form").into_iter().take(MAX_FORMS).collect();
    if forms.is_empty() {
        return Vec::new();
    }
    let controls: Vec<ElementRef> = all(dom, "input, select, textarea")
        .into_iter()
        .take(MAX_FIELDS)
        .filter(|c| {
            let kind = attr(c, "type").to_ascii_lowercase();
            let button = ["hidden", "submit", "button", "reset", "image"].contains(&kind.as_str());
            !(c.value().name() == "input" && button)
                && c.value().attr("disabled").is_none()
                && !inside(c, "fieldset").iter().any(|f| f.value().attr("disabled").is_some())
        })
        .collect();
    let mut by_id = HashMap::new();
    for f in &forms {
        if let Some(id) = f.value().attr("id") {
            by_id.entry(id).or_insert(f.id());
        }
    }
    let mut fields_of: HashMap<_, Vec<ElementRef>> = HashMap::new();
    for c in &controls {
        // A `form` attribute wins over the form around the field.
        let owner = match c.value().attr("form") {
            Some(id) => by_id.get(id).copied(),
            None => inside(c, "form").first().map(|f| f.id()),
        };
        if let Some(form) = owner {
            fields_of.entry(form).or_default().push(*c);
        }
    }
    // Every element with text in it, in one pass: a walk up stops where an earlier one has been.
    let mut has_text = HashSet::new();
    for node in dom.tree.nodes().filter(|n| n.value().as_text().is_some_and(|t| !t.trim().is_empty())) {
        for a in node.ancestors() {
            if !has_text.insert(a.id()) {
                break;
            }
        }
    }
    let filled = |e: &ElementRef| has_text.contains(&e.id());
    let titled: HashSet<_> =
        all(dom, "fieldset > legend").iter().filter(|l| filled(l)).filter_map(|l| l.parent()).map(|f| f.id()).collect();
    let labelled: HashSet<&str> = all(dom, "label[for]")
        .iter()
        .take(MAX_FIELDS)
        .filter(|l| filled(l))
        .filter_map(|l| l.value().attr("for"))
        .collect();
    let described = |c: &ElementRef| {
        !attr(c, "toolparamdescription").is_empty()
            || inside(c, "label").iter().any(filled)
            || (!attr(c, "id").is_empty() && c.value().attr("id").is_some_and(|id| labelled.contains(id)))
    };

    forms
        .iter()
        .map(|form| {
            let fields = fields_of.remove(&form.id()).unwrap_or_default();
            let (name, description) = (attr(form, "toolname"), attr(form, "tooldescription"));
            let has_description = form.value().attr("tooldescription").is_some();
            let is_tool = form.value().attr("toolname").is_some() || has_description;
            let (mut problems, mut suggestions) = (Vec::new(), Vec::new());
            if is_tool && name.is_empty() {
                problems.push("it has no toolname".to_string());
            } else if is_tool && !has_description {
                problems.push("it has no tooldescription".to_string());
            } else if is_tool {
                if description.is_empty() {
                    suggestions.push("write a tooldescription, it is empty".to_string());
                }
                let nameless: Vec<_> = fields.iter().filter(|c| attr(c, "name").is_empty()).collect();
                let required = nameless.iter().filter(|c| c.value().attr("required").is_some()).count();
                if required > 0 {
                    problems.push(match required {
                        1 => "a required field has no name".to_string(),
                        n => format!("{n} required fields have no name"),
                    });
                }
                if nameless.len() > required {
                    suggestions.push(format!("add a name to every field ({} without)", nameless.len() - required));
                }
                // The label on a radio button names one choice. The legend names the question.
                let radio = |c: &ElementRef| attr(c, "type").eq_ignore_ascii_case("radio");
                let explained: HashSet<&str> = fields
                    .iter()
                    .filter(|c| !attr(c, "toolparamdescription").is_empty())
                    .map(|c| attr(c, "name"))
                    .collect();
                let mut unclear: Vec<&str> = fields
                    .iter()
                    .filter(|c| !attr(c, "name").is_empty())
                    .filter(|c| {
                        if radio(c) {
                            !inside(c, "fieldset").iter().any(|f| titled.contains(&f.id()))
                                && !explained.contains(attr(c, "name"))
                        } else {
                            !described(c)
                        }
                    })
                    .map(|c| attr(c, "name"))
                    .collect();
                unclear.dedup();
                if !unclear.is_empty() {
                    suggestions
                        .push(format!("add a label or toolparamdescription to: {}", clip(&unclear.join(", "), 200)));
                }
            }
            let attrs: String = form.value().attrs().map(|(k, v)| format!(" {k}=\"{v}\"")).collect();
            Form {
                tag: format!("<form{attrs}>"),
                name: name.to_string(),
                description: description.to_string(),
                fields: fields.len(),
                is_tool,
                problems,
                suggestions,
            }
        })
        .collect()
}

dom_rule!(
    WebMcpForms,
    "agentic-browsing/webmcp-forms",
    "WebMCP forms",
    Warning,
    "Give each form tool a toolname and a tooldescription, and every required field a name. A form without either attribute is left alone.",
    |cx, dom, html| {
        let mut out = Vec::new();
        for f in forms(dom).into_iter().filter(|f| f.is_tool) {
            let who =
                if f.name.is_empty() { "A form tool".to_string() } else { format!("Tool \"{}\"", clip(&f.name, 60)) };
            out.push(if f.problems.is_empty() {
                R::pass(format!("{who} is ready for agents")).with_evidence(&f.tag)
            } else {
                R::warn(format!("Agents can't use this form as a tool: {}", f.problems.join(", ")))
                    .with_evidence(&f.tag)
            });
            if !f.suggestions.is_empty() {
                out.push(
                    R::info(format!("{who} could be clearer: {}", f.suggestions.join("; "))).with_evidence(&f.tag),
                );
            }
        }
        out
    }
);

#[cfg(test)]
mod tests {
    use super::WEBMCP_FORMS;
    use crate::Status::{self, Info, Pass, Warn};
    use crate::rules::testkit::page;

    fn run(html: &str) -> Vec<Status> {
        page(html).statuses(WEBMCP_FORMS)
    }

    fn tool(fields: &str) -> String {
        format!(r#"<form id="f" toolname="t" tooldescription="d">{fields}</form>"#)
    }

    #[test]
    fn pages_without_form_tools_get_no_result() {
        assert!(run("<p>No form</p>").is_empty());
        assert!(run(r#"<form action="/search"><input></form>"#).is_empty());
    }

    #[test]
    fn broken_tools_warn() {
        assert_eq!(run(r#"<form toolname="t"><input></form>"#), [Warn]);
        assert_eq!(run(r#"<form tooldescription="d"><input></form>"#), [Warn]);
        assert_eq!(run(r#"<form toolname=" " tooldescription="d"></form>"#), [Warn]);
        assert_eq!(run(&tool("<label>Email <input required></label>")), [Warn]);
        let two = page(&tool("<input required><textarea required></textarea><input>")).results(WEBMCP_FORMS);
        assert!(two[0].message.ends_with("2 required fields have no name"), "{}", two[0].message);
        assert!(two[1].message.ends_with("(1 without)"), "{}", two[1].message);
    }

    #[test]
    fn huge_pages_are_cut_short() {
        let body: String = (0..20_000)
            .map(|i| format!(r#"<form id="f{i}" toolname="t" tooldescription="d"></form><input name="a" form="f{i}">"#))
            .collect();
        assert_eq!(super::forms(&scraper::Html::parse_document(&body)).len(), super::MAX_FORMS);
    }

    /// Fields must not each scan the same blank label or the same empty legends again.
    #[test]
    fn blank_labels_and_legends_are_read_once() {
        let blanks = "<i></i>".repeat(100_000);
        let legends = "<legend></legend>".repeat(100_000);
        let fields = r#"<input name="a"><input type="radio" name="r">"#.repeat(1_000);
        let html = scraper::Html::parse_document(&tool(&format!(
            "<fieldset>{legends}<label>{blanks}{fields}</label></fieldset>"
        )));
        let started = std::time::Instant::now();
        assert_eq!(super::forms(&html)[0].suggestions.len(), 1);
        assert!(started.elapsed().as_secs() < 10, "{:?}", started.elapsed());
    }

    /// Each case was run in Chrome 159, which reported an issue for the second list only.
    #[test]
    fn field_descriptions_match_chrome() {
        for ok in [
            r#"<label>E <input name="a"></label>"#,
            r#"<label for="z">E</label><input id="z" name="a">"#,
            r#"<input name="a" toolparamdescription="x">"#,
            r#"<input type="hidden"><input type="submit"><input type="image"><button>Go</button>"#,
            "<input disabled><fieldset disabled><input></fieldset>",
            r#"<fieldset><legend>Pick</legend><label><input type="radio" name="r">1</label></fieldset>"#,
        ] {
            assert_eq!(run(&tool(ok)), [Pass], "{ok}");
        }
        for unclear in [
            r#"<input name="a" aria-label="x" title="x" placeholder="x">"#,
            r#"<label for="z"></label><input id="z" name="a">"#,
            "<label>E <input></label>",
            r#"<label>E <input name=" "></label>"#,
            r#"<label><input type="radio" name="r">1</label><label><input type="radio" name="r">2</label>"#,
        ] {
            assert_eq!(run(&tool(unclear)), [Pass, Info], "{unclear}");
        }
        assert_eq!(run(&format!("{}{}", tool(""), r#"<input form="f">"#)), [Pass, Info]);
    }
}
