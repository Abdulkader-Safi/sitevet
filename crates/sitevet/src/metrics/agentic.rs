//! What a page offers AI agents (FR-AGENT-04, FR-AGENT-05): its forms, and the WebMCP tools it
//! registers in Chrome. Pages without either get no table.

use std::sync::Arc;

use super::{EMPTY, cell, cell_n, num, value};
use crate::report::ValueStatus;
use crate::rules::agentic_browsing::forms;
use crate::rules::kit::clip;
use crate::{Collector, CollectorMeta, MetricInput, RuleCx, Stage};

/// Lighthouse's limit: past this, picking a tool costs an agent too much of its context.
const MAX_TOOLS: usize = 40;

pub(super) fn collectors() -> Vec<Arc<dyn Collector>> {
    vec![Arc::new(Forms), Arc::new(Tools)]
}

fn or_empty(s: &str) -> String {
    if s.is_empty() { EMPTY.to_string() } else { clip(s, 120) }
}

dom_collector!(Forms, "agentic-browsing", "agentic-browsing/forms", |cx, dom, html| {
    let forms = forms(dom);
    if forms.is_empty() {
        return Vec::new();
    }
    let rows = forms
        .iter()
        .map(|f| {
            let state = match (f.is_tool, f.problems.is_empty()) {
                (false, _) => "not a tool",
                (true, true) => "ready",
                (true, false) => "broken",
            };
            vec![
                cell(clip(&f.tag, 120)),
                cell_n(f.fields as f64),
                cell(state),
                cell(or_empty(&f.name)),
                cell(or_empty(&f.description)),
            ]
        })
        .collect();
    vec![
        MetricInput::table(
            "agentic-browsing/forms",
            "Forms and WebMCP",
            &["Form", "Fields", "For agents", "Tool name", "Tool description"],
            rows,
        )
        .with_note("A form becomes a tool with the toolname and tooldescription attributes"),
    ]
});

struct Tools;

impl Collector for Tools {
    fn meta(&self) -> CollectorMeta {
        CollectorMeta::new("agentic-browsing/webmcp-tools", "agentic-browsing", Stage::Rendered)
    }

    fn collect(&self, cx: &RuleCx<'_>) -> Vec<MetricInput> {
        let Some(tools) = cx.rendered.filter(|r| r.ok).and_then(|r| r.webmcp_tools.as_ref()) else { return Vec::new() };
        if tools.is_empty() {
            return Vec::new();
        }
        let many = tools.len() > MAX_TOOLS;
        vec![
            value("agentic-browsing/webmcp-tool-count", "WebMCP tools", num(tools.len() as f64))
                .with_status(if many { ValueStatus::Warn } else { ValueStatus::Ok })
                .with_note(if many {
                    format!("Over {MAX_TOOLS}. Agents choose better from a short list")
                } else {
                    "Registered in Chrome by this page".to_string()
                }),
            MetricInput::table(
                "agentic-browsing/webmcp-tools",
                "WebMCP tools",
                &["Tool", "From", "Description", "Inputs"],
                tools
                    .iter()
                    .map(|t| {
                        vec![
                            cell(or_empty(&t.name)),
                            cell(if t.from_form { "form" } else { "script" }),
                            cell(or_empty(&t.description)),
                            cell(or_empty(&t.inputs.join(", "))),
                        ]
                    })
                    .collect(),
            ),
        ]
    }
}

#[cfg(test)]
mod tests {
    use crate::ValueStatus::{Ok, Warn};
    use crate::rules::testkit::{n, page, row, rows, value};
    use crate::rules::{RenderedData, WebMcpTool};

    #[test]
    fn forms_table_shows_which_are_tools() {
        let p = page(
            r#"<form action="/s"><input name="q"></form><form toolname="book" tooldescription="Book a table"></form><form toolname="x"></form>"#,
        );
        let rows = rows(&p.metric("agentic-browsing/forms"));
        assert_eq!(rows[0], row(&["<form action=\"/s\">", "1", "not a tool", "-", "-"]));
        assert_eq!(rows[1][2..], row(&["ready", "book", "Book a table"]));
        assert_eq!(rows[2][2..], row(&["broken", "x", "-"]));
        assert!(!page("<p>x</p>").metrics().iter().any(|m| m.category == "agentic-browsing"));
    }

    #[test]
    fn more_than_40_tools_warns() {
        let tool =
            |i: usize| WebMcpTool { name: format!("t{i}"), inputs: vec!["a".into(), "b".into()], ..Default::default() };
        let mut p = page("<p>x</p>");
        for (count, status) in [(40, Ok), (41, Warn)] {
            let tools = Some((0..count).map(tool).collect());
            p.rendered = Some(RenderedData { ok: true, webmcp_tools: tools, ..Default::default() });
            let m = value(&p.metric("agentic-browsing/webmcp-tool-count"));
            assert_eq!((m.0, m.1), (n(count as f64), Some(status)));
        }
        assert_eq!(rows(&p.metric("agentic-browsing/webmcp-tools"))[0], row(&["t0", "script", "-", "a, b"]));
        p.rendered = Some(RenderedData { ok: true, webmcp_tools: Some(Vec::new()), ..Default::default() });
        assert!(!p.metrics().iter().any(|m| m.id == "agentic-browsing/webmcp-tools"));
    }
}
