//! Agentic browsing across the site (FR-AGENT-01 to FR-AGENT-03): `llms.txt` and the ARD file,
//! which exist once per site, and a checklist after Lighthouse's Agentic Browsing category. A
//! check that does not apply gives no finding, so it can't move the score.

use super::{Check, Input, SitePage, cell, table};
use crate::MetricInput;
use crate::crawl::Ard;
use crate::report::{Finding, MetricCell, Severity, SiteFinding, Status, ValueStatus};
use crate::rules::RenderedData;
use crate::rules::agentic_browsing::WEBMCP_FORMS;
use crate::rules::kit::clip;

const LLMS: Check = Check {
    id: "agentic-browsing/llms-txt",
    title: "llms.txt is usable",
    severity: Severity::Warning,
    fix: "Write /llms.txt as Markdown: a # heading, a short summary, and [name](url) links to the pages agents should read.",
};
const ARD: Check = Check {
    id: "agentic-browsing/ard-manifest",
    title: "ARD file is valid",
    severity: Severity::Warning,
    fix: "Correct the ARD file, or remove it and the links to it. The format is at https://github.com/ards-project/ard-spec.",
};

/// The axe rules behind Lighthouse's "accessibility for agents": names, roles and structure that
/// agents read from the accessibility tree.
const AGENT_AXE: [&str; 33] = [
    "aria-allowed-attr",
    "aria-allowed-role",
    "aria-command-name",
    "aria-conditional-attr",
    "aria-dialog-name",
    "aria-hidden-body",
    "aria-hidden-focus",
    "aria-input-field-name",
    "aria-prohibited-attr",
    "aria-required-attr",
    "aria-required-children",
    "aria-required-parent",
    "aria-roles",
    "aria-text",
    "aria-toggle-field-name",
    "aria-tooltip-name",
    "aria-treeitem-name",
    "aria-valid-attr",
    "aria-valid-attr-value",
    "autocomplete-valid",
    "button-name",
    "definition-list",
    "document-title",
    "duplicate-id-aria",
    "input-button-name",
    "input-image-alt",
    "label",
    "link-name",
    "presentation-role-conflict",
    "select-name",
    "svg-img-alt",
    "tabindex",
    "table-duplicate-name",
];
const GOOD_CLS: f64 = 0.1;

/// What the checklist needs from one page.
#[derive(Default)]
pub(super) struct PageFacts {
    broken_form: bool,
    good_form: bool,
    /// Tools seen in Chrome. None when nothing looked for them.
    tools: Option<usize>,
    /// Violated [`AGENT_AXE`] rules. None when axe did not run or gave nothing back.
    axe: Option<Vec<String>>,
    cls: Option<f64>,
}

impl SitePage {
    /// Adds what the page's own checks and the rendered stage found.
    pub(crate) fn with_agent_facts(mut self, findings: &[Finding], rendered: Option<&RenderedData>) -> Self {
        let form = |s: Status| findings.iter().any(|f| f.rule_id == WEBMCP_FORMS && f.status == s);
        let r = rendered.filter(|r| r.ok);
        self.agent = PageFacts {
            broken_form: form(Status::Warn),
            good_form: form(Status::Pass),
            tools: r.and_then(|r| r.webmcp_tools.as_ref()).map(Vec::len),
            axe: r
                .filter(|r| !r.axe.is_empty() || !r.axe_passes.is_empty())
                .map(|r| r.axe.iter().filter(|v| AGENT_AXE.contains(&v.id.as_str())).map(|v| v.id.clone()).collect()),
            cls: r.and_then(|r| r.metrics.as_ref()).map(|m| m.cls),
        };
        self
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Passed,
    NeedsWork,
    NotApplicable,
    NotMeasured,
}
use Outcome::{NeedsWork, NotApplicable, NotMeasured, Passed};

/// The first five, then how many more.
fn summary(problems: &[String]) -> String {
    let mut out = problems.iter().take(5).map(|p| clip(p, 200)).collect::<Vec<_>>().join("; ");
    if problems.len() > 5 {
        out.push_str(&format!("; and {} more", problems.len() - 5));
    }
    out
}

type Line = (&'static str, Outcome, String);

pub(super) fn analyze(input: &Input) -> (Vec<SiteFinding>, Vec<MetricInput>) {
    let mut findings = Vec::new();
    let lines =
        [llms(input, &mut findings), ard(input, &mut findings), webmcp(input), accessibility(input), cls(input)];

    let passed = lines.iter().filter(|l| l.1 == Passed).count();
    let scored = passed + lines.iter().filter(|l| l.1 == NeedsWork).count();
    let text = if scored == 0 { "nothing to check".to_string() } else { format!("{passed} of {scored}") };
    let rows: Vec<Vec<MetricCell>> = lines
        .into_iter()
        .map(|(name, outcome, note)| {
            let word = match outcome {
                Passed => "passed",
                NeedsWork => "needs work",
                NotApplicable => "does not apply",
                NotMeasured => "not measured",
            };
            vec![cell(name), cell(word), cell(note)]
        })
        .collect();
    let metrics = vec![
        MetricInput::value("agentic-browsing/checks-passed", "Agent checks passed", Some(cell(text)), None)
            .with_status(match scored {
                0 => ValueStatus::Missing,
                n if n == passed => ValueStatus::Ok,
                _ => ValueStatus::Warn,
            })
            .with_note("Checks that do not apply or were not measured are left out"),
        table("agentic-browsing/checklist", "Agent checklist", &["Check", "Result", "Details"], rows),
    ];
    (findings, metrics)
}

fn llms(input: &Input, findings: &mut Vec<SiteFinding>) -> Line {
    let l = &input.site.llms;
    let (outcome, note) = if l.exists && l.html {
        (NotApplicable, "/llms.txt answers with a web page, so there is no llms.txt".to_string())
    } else if l.exists && l.problems.is_empty() {
        findings.push(LLMS.pass("llms.txt has a heading, links and text"));
        (Passed, "Has a heading, links and text".to_string())
    } else if l.exists {
        let what = summary(&l.problems);
        findings.push(LLMS.finding(Status::Warn, format!("llms.txt has {what}"), Some("/llms.txt".into()), Vec::new()));
        (NeedsWork, format!("Has {what}"))
    } else if (400..500).contains(&l.status) && l.status != 429 {
        (NotApplicable, "No llms.txt".to_string())
    } else if l.status == 0 {
        (NotMeasured, "/llms.txt did not answer".to_string())
    } else {
        (NotMeasured, format!("/llms.txt answered {}", l.status))
    };
    ("llms.txt", outcome, note)
}

fn ard(input: &Input, findings: &mut Vec<SiteFinding>) -> Line {
    let (outcome, note) =
        match input.ard {
            Ard::Absent => (NotApplicable, "No ARD file".to_string()),
            Ard::Unknown(reason) => (NotMeasured, reason.clone()),
            Ard::Found(m) => {
                let url = Some(m.url.clone());
                if !m.suggestions.is_empty() {
                    let message = format!("The ARD file could be better: {}", summary(&m.suggestions));
                    findings.push(ARD.finding(Status::Info, message, url.clone(), Vec::new()));
                }
                if m.errors.is_empty() {
                    findings.push(ARD.pass(format!(
                        "The ARD file is valid and lists {}",
                        super::count(m.entries, "entry", "entries")
                    )));
                    (Passed, format!("{} lists {}", m.url, super::count(m.entries, "entry", "entries")))
                } else {
                    let what = summary(&m.errors);
                    findings.push(ARD.finding(
                        Status::Warn,
                        format!("Agents can't rely on the ARD file: {what}"),
                        url,
                        Vec::new(),
                    ));
                    (NeedsWork, what)
                }
            }
        };
    ("ARD file", outcome, note)
}

fn webmcp(input: &Input) -> Line {
    let on = |f: fn(&PageFacts) -> bool| input.pages.iter().filter(|p| f(&p.agent)).count();
    let (broken, using) = (on(|a| a.broken_form), on(|a| a.good_form || a.tools.is_some_and(|n| n > 0)));
    let (outcome, note) = if broken > 0 {
        (NeedsWork, format!("Forms agents can't use on {}", pages(broken)))
    } else if using > 0 {
        (Passed, format!("Tools on {}", pages(using)))
    } else if on(|a| a.tools.is_some()) > 0 {
        (NotApplicable, "No form or script tools found".to_string())
    } else {
        (
            NotApplicable,
            "No form tools. Tools added by scripts only show with --browser and a Chrome that has WebMCP".to_string(),
        )
    };
    ("WebMCP tools", outcome, note)
}

fn accessibility(input: &Input) -> Line {
    let measured: Vec<&Vec<String>> = input.pages.iter().filter_map(|p| p.agent.axe.as_ref()).collect();
    let bad = measured.iter().filter(|v| !v.is_empty()).count();
    let mut ids: Vec<&str> = measured.iter().flat_map(|v| v.iter().map(String::as_str)).collect();
    ids.sort_unstable();
    ids.dedup();
    let (outcome, note) = if measured.is_empty() {
        (NotMeasured, NEEDS_RENDERING.to_string())
    } else if bad == 0 {
        (Passed, format!("Names, roles and structure are fine on {}", pages(measured.len())))
    } else {
        (NeedsWork, format!("{bad} of {}: {}", pages(measured.len()), ids.join(", ")))
    };
    ("Accessibility for agents", outcome, note)
}

fn cls(input: &Input) -> Line {
    let measured: Vec<f64> = input.pages.iter().filter_map(|p| p.agent.cls).collect();
    let bad = measured.iter().filter(|c| **c > GOOD_CLS).count();
    let worst = measured.iter().copied().fold(0.0, f64::max);
    let (outcome, note) = if measured.is_empty() {
        (NotMeasured, NEEDS_RENDERING.to_string())
    } else if bad == 0 {
        (Passed, format!("{GOOD_CLS} or less on {}", pages(measured.len())))
    } else {
        (NeedsWork, format!("Over {GOOD_CLS} on {bad} of {}, {worst} at worst", pages(measured.len())))
    };
    ("Layout shift (CLS)", outcome, note)
}

const NEEDS_RENDERING: &str = "Needs --browser or a PageSpeed Insights key";

fn pages(n: usize) -> String {
    super::count(n, "page", "pages")
}
