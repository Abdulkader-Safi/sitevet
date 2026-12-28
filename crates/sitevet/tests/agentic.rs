//! The agentic browsing checks over a whole audit (FR-AGENT-01 to FR-AGENT-04).

#![allow(clippy::unwrap_used)]

mod support;

use sitevet::{AuditReport, MetricBody, MetricCell, Options, Status, audit};
use support::{Fixture, Route, Site};

const PAGE: &str = "<!doctype html><html lang=\"en\"><head><title>Home</title></head><body><h1>Hi</h1></body></html>";
const GOOD_LLMS: &str = "# Garden shop\n\n> Tools and seeds for small gardens.\n\n- [Guide](/guide): start here\n";
const GOOD_ARD: &str = r#"{"specVersion":"1.0","entries":[{"identifier":"urn:air:a.com:x","displayName":"X",
    "type":"application/mcp-server-card+json","url":"https://a.com/x","representativeQueries":["a","b"]}]}"#;
const WELL_KNOWN: &str = "/.well-known/ai-catalog.json";

fn json(body: &str) -> Route {
    Route::html(body).content_type("application/json")
}

fn text(body: &str) -> Route {
    Route::html(body).content_type("text/plain")
}

/// Only this category, so a site with nothing wrong in it scores 100.
fn only_agentic() -> Options {
    let mut o = Options::default();
    o.only = vec!["agentic-browsing".into()];
    o
}

async fn run(site: Site) -> AuditReport {
    let fx = Fixture::start(site).await;
    audit(&fx.url("/"), only_agentic()).await.unwrap()
}

/// Statuses of a site-wide rule.
fn statuses(r: &AuditReport, id: &str) -> Vec<Status> {
    r.site.findings.iter().filter(|f| f.finding.rule_id == id).map(|f| f.finding.status).collect()
}

/// The checklist's result column: llms.txt, ARD, WebMCP, accessibility, layout shift.
fn checklist(r: &AuditReport) -> Vec<String> {
    let m = r.site.metrics.iter().find(|m| m.id == "agentic-browsing/checklist").unwrap();
    assert_eq!(m.category, "agentic-browsing");
    let MetricBody::Table { rows, .. } = &m.body else { panic!("a value") };
    rows.iter()
        .map(|r| match &r[1] {
            MetricCell::Text(t) => t.clone(),
            other => panic!("{other:?}"),
        })
        .collect()
}

fn fraction(r: &AuditReport) -> String {
    let m = r.site.metrics.iter().find(|m| m.id == "agentic-browsing/checks-passed").unwrap();
    match &m.body {
        MetricBody::Value { value: Some(MetricCell::Text(t)), .. } => t.clone(),
        other => panic!("{other:?}"),
    }
}

fn scored(r: &AuditReport) -> bool {
    r.categories.iter().any(|c| c.category == "agentic-browsing")
}

const NA: &str = "does not apply";
const UNKNOWN: &str = "not measured";

/// A site with none of it loses nothing and gets no category score, and neither does one that
/// answers every path with its home page.
#[tokio::test]
async fn sites_without_agent_files_lose_nothing() {
    let shell = || Route::html(PAGE);
    let catch_all = Site::new()
        .page("/", PAGE)
        .route("/llms.txt", shell())
        .route(WELL_KNOWN, shell())
        .route("/.well-known/ard.json", shell());
    for site in [Site::new().page("/", PAGE), catch_all] {
        let fx = Fixture::start(site).await;
        let on = audit(&fx.url("/"), only_agentic()).await.unwrap();
        assert_eq!((fx.count(WELL_KNOWN), fx.count("/.well-known/ard.json")), (1, 1));
        let mut options = Options::default();
        options.skip = vec!["agentic-browsing".into()];
        let off = audit(&fx.url("/"), options).await.unwrap();
        assert_eq!(fx.count(WELL_KNOWN), 1, "not looked up when the category is off");
        assert_eq!(on.score, 100);
        assert!(!scored(&on));
        assert_eq!(checklist(&on), [NA, NA, NA, UNKNOWN, UNKNOWN]);
        assert_eq!(fraction(&on), "nothing to check");
        assert!(!off.site.metrics.iter().any(|m| m.category == "agentic-browsing"));
    }
}

#[tokio::test]
async fn broken_files_and_forms_lower_the_score() {
    let form = PAGE.replace("<h1>", "<form toolname=\"t\"></form><h1>");
    let score = |r: &AuditReport| 100 - i32::from(r.score);

    let llms = run(Site::new().page("/", PAGE).route("/llms.txt", text("hello"))).await;
    assert_eq!(statuses(&llms, "agentic-browsing/llms-txt"), [Status::Warn]);
    assert_eq!(score(&llms), 6);
    let ard = run(Site::new().page("/", PAGE).route(WELL_KNOWN, json("{}"))).await;
    assert!(statuses(&ard, "agentic-browsing/ard-manifest").contains(&Status::Warn));
    assert_eq!(score(&ard), 6);
    let all = run(Site::new().page("/", form).route("/llms.txt", text("hello")).route(WELL_KNOWN, json("{}"))).await;
    assert!(scored(&all));
    assert_eq!(checklist(&all)[..3], ["needs work"; 3]);
    assert_eq!(fraction(&all), "0 of 3");
    assert_eq!(score(&all), 18, "three warnings");

    let good =
        run(Site::new().page("/", PAGE).route("/llms.txt", text(GOOD_LLMS)).route(WELL_KNOWN, json(GOOD_ARD))).await;
    assert_eq!(statuses(&good, "agentic-browsing/ard-manifest"), [Status::Pass]);
    assert_eq!((score(&good), fraction(&good).as_str()), (0, "2 of 2"));
}

/// The full weight counts once, however many pages the crawl found.
#[tokio::test]
async fn a_broken_file_costs_the_same_on_a_larger_site() {
    let site = |llms: &str| {
        let links: String = (0..5).map(|i| format!("<a href=\"/p{i}\">page {i}</a>")).collect();
        let home = PAGE.replace("<h1>", &format!("{links}<h1>"));
        (0..5).fold(Site::new().page("/", home), |s, i| s.page(&format!("/p{i}"), PAGE)).route("/llms.txt", text(llms))
    };
    let (good, bad) = (run(site(GOOD_LLMS)).await, run(site("hello")).await);
    assert_eq!(good.pages.len(), 6);
    assert_eq!((good.score, bad.score), (100, 94));
}

/// robots.txt, the Link header and the link tag can each point at the file, on any host.
#[tokio::test]
async fn advertised_ard_files_are_followed() {
    let other = Fixture::start(Site::new().route("/agents.json", json(GOOD_ARD))).await;
    let url = other.url("/agents.json");
    let mut header = Route::html(PAGE);
    header.headers.push(("link".into(), format!("<{url}>; rel=\"ard\"")));
    let tag = PAGE.replace("</head>", &format!("<link rel=\"ai-catalog\" href=\"{url}\"></head>"));
    for (name, site) in [
        (
            "robots",
            Site::new().page("/", PAGE).route("/robots.txt", text(&format!("User-agent: *\nAgentmap: {url}\n"))),
        ),
        ("header", Site::new().route("/", header)),
        ("tag", Site::new().page("/", tag)),
    ] {
        let r = run(site).await;
        assert_eq!(statuses(&r, "agentic-browsing/ard-manifest"), [Status::Pass], "{name}");
    }

    // Advertised but gone is broken. With a good file at a well-known path it is a suggestion.
    let gone = PAGE.replace("</head>", "<link rel=\"ard\" href=\"/gone.json\"></head>");
    let r = run(Site::new().page("/", gone.clone())).await;
    assert_eq!(statuses(&r, "agentic-browsing/ard-manifest"), [Status::Warn]);
    let r = run(Site::new().page("/", gone).route(WELL_KNOWN, json(GOOD_ARD))).await;
    assert_eq!(statuses(&r, "agentic-browsing/ard-manifest"), [Status::Info, Status::Pass]);
}

/// A server error says nothing about whether the file is there.
#[tokio::test]
async fn server_errors_are_not_measured() {
    let down = || text("oops").status(503);
    let r = run(Site::new().page("/", PAGE).route("/llms.txt", down()).route(WELL_KNOWN, down())).await;
    assert_eq!(checklist(&r)[..2], [UNKNOWN, UNKNOWN]);
    assert!(!scored(&r));
}
