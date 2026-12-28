#![cfg(feature = "browser")]
#![allow(clippy::unwrap_used)]
//! The rendered stage in a real Chrome. Tests that launch Chrome run only with
//! SITEVET_TEST_CHROME=1 (Linux CI sets it); the missing-browser test always runs.

mod support;

use std::time::Duration;

use futures::StreamExt;
use sitevet::{AuditEvent, Error, Options, Status, audit, audit_stream};
use support::{Fixture, Route, Site, chain_site};

fn chrome_tests() -> bool {
    std::env::var("SITEVET_TEST_CHROME").as_deref() == Ok("1")
}

fn browser_options() -> Options {
    let mut o = Options::default();
    o.browser = true;
    o
}

/// FR-RENDER-05: a chrome_path that points nowhere fails before the crawl, naming the option
/// and how to fix it.
#[tokio::test]
async fn missing_chrome_fails_before_crawling() {
    let fx = Fixture::start(chain_site(3, Duration::ZERO)).await;
    let mut options = browser_options();
    options.chrome_path = Some("/nowhere/chrome".into());
    let err = audit(&fx.url("/"), options).await.unwrap_err();
    assert!(matches!(err, Error::BrowserNotFound { .. }), "{err}");
    let msg = err.to_string();
    assert!(
        msg.contains("/nowhere/chrome (chrome_path)") && msg.contains("Install Google Chrome or Chromium"),
        "{msg}"
    );
    assert!(fx.hits().is_empty(), "nothing was crawled");
}

/// A form without a label, a large heading for LCP, and a banner that shifts the layout.
const RENDER_PAGE: &str = r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><title>Rendered fixture page</title></head>
<body><main>
<h1 style="font-size:64px;height:400px;margin:0">Largest paint candidate</h1>
<div id="slot"></div>
<form><input type="text" id="noLabel"></form>
</main>
<script>addEventListener('load', function () { setTimeout(function () {
  var d = document.createElement('div'); d.style.height = '200px'; d.textContent = 'late banner';
  document.getElementById('slot').appendChild(d);
}, 300); });</script>
</body></html>"#;

/// FR-RENDER-01 and FR-RENDER-02: axe-core reports the missing label, and the Core Web
/// Vitals rules get numbers.
#[tokio::test]
async fn axe_and_web_vitals_fill_in() {
    if !chrome_tests() {
        return;
    }
    let fx = Fixture::start(Site::new().page("/", RENDER_PAGE)).await;
    let mut stream = audit_stream(&fx.url("/"), browser_options());
    let mut render = None;
    while let Some(e) = stream.next().await {
        if let AuditEvent::RenderComplete { provider, rendered, .. } = e {
            render = Some((provider, rendered));
        }
    }
    let report = stream.final_report().await.unwrap();
    assert_eq!(render, Some(("browser".to_string(), 1)));
    assert!(report.skipped_rules.is_empty());
    let page = &report.pages[0];
    let find = |id: &str| page.findings.iter().find(|f| f.rule_id == id).unwrap_or_else(|| panic!("no {id}"));
    assert_eq!(find("accessibility/label").status, Status::Fail);
    assert!(page.findings.iter().filter(|f| f.category == "accessibility").count() > 5, "passes count too");
    let lcp = find("performance/lcp");
    assert!(lcp.message.starts_with("LCP ") && lcp.message.ends_with('s'), "{}", lcp.message);
    assert!(find("performance/cls").message.starts_with("CLS "), "{}", find("performance/cls").message);
    assert!(find("performance/dom-size").message.ends_with("DOM nodes"));
}

/// FR-CRAWL-10: links that exist only after scripts run are found with render_crawl.
#[tokio::test]
async fn render_crawl_finds_script_links() {
    if !chrome_tests() {
        return;
    }
    let spa = r#"<!doctype html><html lang="en"><head><title>SPA</title></head><body><div id="app"></div>
<script>document.getElementById('app').innerHTML = '<a href="/from-script">Loaded by JavaScript</a>';</script></body></html>"#;
    let site = Site::new()
        .page("/", spa)
        .route("/from-script", Route::html("<title>Found</title><p>Only scripts link here.</p>"));
    let fx = Fixture::start(site).await;
    let plain = audit(&fx.url("/"), Options::default()).await.unwrap();
    assert_eq!(plain.pages.len(), 1);
    let mut options = browser_options();
    options.render_crawl = true;
    let rendered = audit(&fx.url("/"), options).await.unwrap();
    assert!(
        rendered.pages.iter().any(|p| p.url.ends_with("/from-script")),
        "{:?}",
        rendered.pages.iter().map(|p| &p.url).collect::<Vec<_>>()
    );
}

/// FR-PERF-01 to FR-PERF-03 in a real Chrome: every timing present and not negative, INP in its
/// "not measurable" state, and an image the server holds for 600 ms listed as slow.
#[tokio::test]
async fn performance_timings_inp_and_slow_requests() {
    if !chrome_tests() {
        return;
    }
    let site = Site::new()
        .page("/", r#"<!doctype html><html lang="en"><head><title>Slow image</title></head><body><main><h1>Hello</h1><img src="/slow.png" alt="slow" width="10" height="10"></main></body></html>"#)
        .route("/slow.png", Route::html("png").content_type("image/png").delay(Duration::from_millis(600)));
    let fx = Fixture::start(site).await;
    let report = audit(&fx.url("/"), browser_options()).await.unwrap();
    let metric = |id: &str| report.pages[0].metrics.iter().find(|m| m.id == id).unwrap_or_else(|| panic!("no {id}"));
    let number = |id: &str| match &metric(id).body {
        sitevet::MetricBody::Value { value: Some(sitevet::MetricCell::Number(n)), .. } => *n,
        other => panic!("{id}: {other:?}"),
    };
    for id in [
        "performance/load-time",
        "performance/dns-time",
        "performance/tcp-time",
        "performance/response-time",
        "performance/dom-interactive",
        "performance/dom-content-loaded",
        "performance/dom-complete",
        "performance/fcp",
    ] {
        assert!(number(id) >= 0.0, "{id}");
    }
    assert!(number("performance/load-time") >= 600.0, "the load waits for the slow image");
    match &metric("performance/inp").body {
        sitevet::MetricBody::Value { value: Some(sitevet::MetricCell::Text(t)), .. } => {
            assert_eq!(t, "not measurable without interaction");
        }
        other => panic!("inp: {other:?}"),
    }
    let slow = match &metric("performance/slow-resource-list").body {
        sitevet::MetricBody::Table { rows, .. } => rows.clone(),
        other => panic!("{other:?}"),
    };
    assert!(slow.iter().any(|r| matches!(&r[0], sitevet::MetricCell::Text(u) if u.ends_with("/slow.png"))), "{slow:?}");
}

/// FR-AGENT-05: tools from a form and from a script are listed, and the checklist gets its
/// accessibility and layout shift lines.
#[tokio::test]
async fn webmcp_tools_are_listed() {
    if !chrome_tests() {
        return;
    }
    let html = r#"<!doctype html><html lang="en"><head><title>Tools</title></head><body><main><h1>Book</h1>
<form toolname="book_table" tooldescription="Book a table"><label>Guests <input name="guests" required></label></form></main>
<script>document.modelContext && document.modelContext.registerTool({ name: 'search_menu', description: 'Search the menu',
  inputSchema: { type: 'object', properties: { query: { type: 'string' } } }, execute() {} });</script></body></html>"#;
    let fx = Fixture::start(Site::new().page("/", html).page("/plain", "<title>Plain</title>")).await;
    let mut options = browser_options();
    options.only = vec!["agentic-browsing".into()];
    let report = audit(&fx.url("/"), options.clone()).await.unwrap();
    let table = |metrics: &[sitevet::Metric], id: &str| -> Vec<String> {
        let m = metrics.iter().find(|m| m.id == id).unwrap_or_else(|| panic!("no {id}"));
        let sitevet::MetricBody::Table { rows, .. } = &m.body else { panic!("{id} is a value") };
        rows.iter()
            .map(|r| {
                r.iter()
                    .map(|c| match c {
                        sitevet::MetricCell::Text(t) => t.clone(),
                        other => format!("{other:?}"),
                    })
                    .collect::<Vec<_>>()
                    .join(" | ")
            })
            .collect()
    };
    let mut tools = table(&report.pages[0].metrics, "agentic-browsing/webmcp-tools");
    tools.sort();
    assert_eq!(tools, ["book_table | form | Book a table | guests", "search_menu | script | Search the menu | query"]);
    let lines = table(&report.site.metrics, "agentic-browsing/checklist");
    assert!(lines[2].starts_with("WebMCP tools | passed"), "{lines:?}");
    assert!(lines[3].starts_with("Accessibility for agents | passed"), "{lines:?}");
    assert!(lines[4].starts_with("Layout shift (CLS) | passed"), "{lines:?}");

    let plain = audit(&fx.url("/plain"), options).await.unwrap();
    assert!(!plain.pages[0].metrics.iter().any(|m| m.id == "agentic-browsing/webmcp-tools"));
}
