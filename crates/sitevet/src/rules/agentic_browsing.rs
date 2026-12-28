//! WebMCP forms: `toolname` and `tooldescription` turn a form into a tool an AI agent can call.
//! What counts as broken follows Chrome 159 and its `FormModelContext*` issues. The other checks
//! in this category look at the whole site, so they are in `site/agentic.rs`.

use std::sync::Arc;

use scraper::{ElementRef, Html};

use super::kit::{all, clip, text};
use crate::{Rule, RuleResult as R};

const CATEGORY: &str = "agentic-browsing";
pub(crate) const WEBMCP_FORMS: &str = "agentic-browsing/webmcp-forms";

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
    e.ancestors().filter_map(ElementRef::wrap).filter(|a| a.value().name() == tag).collect()
}

pub(crate) fn forms(dom: &Html) -> Vec<Form> {
    let forms = all(dom, "form");
    if forms.is_empty() {
        return Vec::new();
    }
    let controls: Vec<ElementRef> = all(dom, "input, select, textarea")
        .into_iter()
        .filter(|c| {
            let kind = attr(c, "type").to_ascii_lowercase();
            let button = ["hidden", "submit", "button", "reset", "image"].contains(&kind.as_str());
            !(c.value().name() == "input" && button)
                && c.value().attr("disabled").is_none()
                && !inside(c, "fieldset").iter().any(|f| f.value().attr("disabled").is_some())
        })
        .collect();
    let labels = all(dom, "label");
    // A `form` attribute wins over the form around the field.
    let owner = |c: &ElementRef| match c.value().attr("form") {
        Some(id) => forms.iter().find(|f| f.value().attr("id") == Some(id)).map(|f| f.id()),
        None => inside(c, "form").first().map(|f| f.id()),
    };
    let described = |c: &ElementRef| {
        let filled = |e: &ElementRef| !text(*e).trim().is_empty();
        !attr(c, "toolparamdescription").is_empty()
            || inside(c, "label").iter().any(filled)
            || (!attr(c, "id").is_empty()
                && labels.iter().any(|l| l.value().attr("for") == c.value().attr("id") && filled(l)))
    };

    forms
        .iter()
        .map(|form| {
            let fields: Vec<&ElementRef> = controls.iter().filter(|c| owner(c) == Some(form.id())).collect();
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
                let mut unclear: Vec<&str> = fields
                    .iter()
                    .filter(|c| !attr(c, "name").is_empty())
                    .filter(|c| {
                        if radio(c) {
                            !inside(c, "fieldset").iter().any(|f| {
                                f.child_elements().any(|l| l.value().name() == "legend" && !text(l).trim().is_empty())
                            }) && !fields.iter().any(|o| {
                                attr(o, "name") == attr(c, "name") && !attr(o, "toolparamdescription").is_empty()
                            })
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
