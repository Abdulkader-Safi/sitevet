//! A local Chrome through chromiumoxide: a fresh profile per audit, 2 tabs at a time, axe-core
//! and Core Web Vitals per page. Proven in the M0 spike on macOS, Linux and Windows.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chromiumoxide::browser::{Browser, BrowserConfig};
use chromiumoxide::cdp::CustomEvent;
use chromiumoxide::cdp::browser_protocol::browser::{SetDownloadBehaviorBehavior, SetDownloadBehaviorParams};
use chromiumoxide::cdp::browser_protocol::fetch::{
    ContinueRequestParams, EnableParams as FetchEnableParams, EventRequestPaused, FailRequestParams,
};
use chromiumoxide::cdp::browser_protocol::network::ErrorReason;
use chromiumoxide::cdp::browser_protocol::target::CloseTargetParams;
use chromiumoxide::cdp::js_protocol::runtime::EvaluateParams;
use chromiumoxide::page::Page;
use chromiumoxide::types::{MethodId, MethodType};
use futures::{FutureExt, StreamExt};
use serde_json::Value;

use super::{Rendered, collect_reporting};
use crate::engine::Events;
use crate::rules::{AxePass, AxeViolation, NavTimings, PerfMetrics, RenderedData, SlowResource, WebMcpTool};
use crate::{Error, Options, Result};

/// Bundled unmodified (MPL-2.0); see THIRD_PARTY.md.
const AXE: &str = include_str!("../../assets/axe.min.js");
const TABS: usize = 2;
const PAGE_TIMEOUT: Duration = Duration::from_secs(30);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);

/// Waits for the largest contentful paint, then 1 s more for layout shifts, 5 s at most.
/// Observers with `buffered: true` also see entries from before they were created. INP stays
/// null: Event Timing only reports interactions, and nothing clicks or types in an audit.
const VITALS_JS: &str = r#"new Promise(function (resolve) {
  var lcp = 0, cls = 0, shifts = 0, largest = 0, inp = null, t0 = performance.now(), done = false;
  function finish() {
    if (!done) { done = true; resolve({ lcp: lcp, cls: cls, shifts: shifts, largest: largest, inp: inp }); }
  }
  try {
    new PerformanceObserver(function (l) { l.getEntries().forEach(function (e) { lcp = e.startTime; }); })
      .observe({ type: 'largest-contentful-paint', buffered: true });
    new PerformanceObserver(function (l) { l.getEntries().forEach(function (e) {
      if (!e.hadRecentInput) { cls += e.value; shifts += 1; if (e.value > largest) largest = e.value; }
    }); }).observe({ type: 'layout-shift', buffered: true });
    new PerformanceObserver(function (l) { l.getEntries().forEach(function (e) {
      if (e.interactionId) inp = Math.max(inp || 0, e.duration);
    }); }).observe({ type: 'event', durationThreshold: 16, buffered: true });
  } catch (e) {}
  (function poll() {
    var waited = performance.now() - t0;
    if ((lcp > 0 && waited >= 1000) || waited >= 5000) finish(); else setTimeout(poll, 100);
  })();
})"#;

/// Navigation, paint and resource timing. `__SLOW__` is replaced with `slow_resource_ms`.
const STATS_JS: &str = r#"(function () {
  var nav = performance.getEntriesByType('navigation')[0];
  var res = performance.getEntriesByType('resource');
  var fcp = performance.getEntriesByName('first-contentful-paint')[0];
  var transfer = res.reduce(function (s, r) { return s + (r.transferSize || 0); }, 0) + ((nav && nav.transferSize) || 0);
  function r(n) { return Math.max(0, Math.round(n)); }
  return {
    ttfb: nav ? Math.round(nav.responseStart) : 0,
    load: nav ? Math.round(nav.duration) : 0,
    dom: document.querySelectorAll('*').length,
    requests: res.length + 1,
    transfer: transfer,
    timings: nav ? {
      dns: r(nav.domainLookupEnd - nav.domainLookupStart),
      tcp: r(nav.connectEnd - nav.connectStart),
      response: r(nav.responseEnd - nav.responseStart),
      interactive: r(nav.domInteractive),
      dcl: r(nav.domContentLoadedEventEnd),
      complete: r(nav.domComplete)
    } : null,
    fcp: fcp ? r(fcp.startTime) : null,
    slow: res.filter(function (e) { return e.duration >= __SLOW__; })
      .map(function (e) { return { url: e.name, ms: r(e.duration), kind: e.initiatorType }; })
  };
})()"#;

const AXE_RUN_JS: &str = r#"axe.run(document).then(function (r) {
  return {
    violations: r.violations.map(function (v) {
      return { id: v.id, impact: v.impact, help: v.help, description: v.description, helpUrl: v.helpUrl,
               nodes: v.nodes.length, sample: v.nodes.length ? v.nodes[0].html : null };
    }),
    passes: r.passes.map(function (p) { return { id: p.id, help: p.help }; })
  };
})"#;

/// The running Chrome. Dropping it kills the process (chromiumoxide sets `kill_on_drop`) and
/// removes the profile folder.
struct Running {
    browser: Browser,
    handler: tokio::task::JoinHandle<()>,
    profile: PathBuf,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.handler.abort();
        let _ = std::fs::remove_dir_all(&self.profile);
    }
}

pub(crate) struct Renderer {
    running: Option<Running>,
    executable: PathBuf,
    user_agent: String,
    /// Same policy as the fetcher: refuse private addresses when the start URL is public.
    block_private: bool,
    restarted: bool,
    /// Requests slower than this are listed (FR-PERF-03).
    slow_ms: u64,
}

impl Renderer {
    pub(crate) async fn launch(options: &Options, block_private: bool) -> Result<Self> {
        let executable = find_chrome(options)?;
        let mut r = Self {
            running: None,
            executable,
            user_agent: options.user_agent(),
            block_private,
            restarted: false,
            slow_ms: options.slow_resource_ms,
        };
        r.start().await?;
        Ok(r)
    }

    async fn start(&mut self) -> Result<()> {
        static COUNTER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let profile = std::env::temp_dir().join(format!("sitevet-chrome-{}-{n}", std::process::id()));
        let mut config = BrowserConfig::builder()
            .chrome_executable(&self.executable)
            .new_headless_mode()
            .user_data_dir(&profile)
            .window_size(1280, 800)
            .viewport(None)
            // Off by default in Chrome. Versions without WebMCP ignore the name.
            .arg(("enable-features", "WebMCP"))
            .launch_timeout(Duration::from_secs(30));
        if running_as_root() {
            tracing::warn!("running as root: Chrome's sandbox is off");
            config = config.no_sandbox();
        }
        let config = config.build().map_err(Error::BrowserFailed)?;
        let (browser, mut handler) = Browser::launch(config).await.map_err(|e| Error::BrowserFailed(e.to_string()))?;
        let handler = tokio::spawn(async move { while handler.next().await.is_some() {} });
        // No downloads, ever.
        let _ = browser.execute(SetDownloadBehaviorParams::new(SetDownloadBehaviorBehavior::Deny)).await;
        self.running = Some(Running { browser, handler, profile });
        Ok(())
    }

    pub(crate) async fn render(&mut self, urls: &[String], events: &Events) -> Rendered {
        let mut pages = HashMap::new();
        let mut count = 0;
        let mut failed = None;
        let mut queue: Vec<&String> = urls.iter().collect();
        // Failed pages get one more try after the rest, one tab at a time: a render can fail
        // because the machine was busy.
        let mut retrying = false;
        while !queue.is_empty() {
            let Some(running) = &self.running else { break };
            let (browser, ua, guard) = (&running.browser, self.user_agent.as_str(), self.block_private);
            // Futures built up front: a closure inside the stream trips a compiler limit on Send.
            let slow = self.slow_ms;
            let jobs: Vec<_> = queue.iter().map(|url| render_owned(browser, (*url).clone(), ua, guard, slow)).collect();
            let batch = collect_reporting(
                futures::stream::iter(jobs).buffer_unordered(if retrying { 1 } else { TABS }),
                &mut count,
                urls.len() as u32,
                events,
                !retrying,
            )
            .await;
            let alive = running.browser.version().await.is_ok();
            if alive && retrying {
                pages.extend(batch);
                break;
            }
            if alive {
                for (url, data) in &batch {
                    if let Some(reason) = &data.error {
                        tracing::warn!(
                            url = url.split('?').next(),
                            reason,
                            "a page failed to render, trying it once more"
                        );
                    }
                }
                let (done, again): (Vec<_>, Vec<_>) = batch.into_iter().partition(|(_, d)| d.ok);
                queue.retain(|u| again.iter().any(|(a, _)| a == *u));
                pages.extend(done);
                retrying = true;
                continue;
            }
            // Chrome died. Keep the pages that rendered, restart once for the rest.
            let done: Vec<(String, RenderedData)> = batch.into_iter().filter(|(_, d)| d.ok).collect();
            queue.retain(|u| !done.iter().any(|(d, _)| d == *u));
            pages.extend(done);
            // The retried pages count again from where the kept ones end.
            count = pages.len() as u32;
            self.running = None;
            if self.restarted {
                failed = Some("the browser crashed twice".to_string());
                break;
            }
            self.restarted = true;
            tracing::warn!("the browser crashed, restarting it once");
            if let Err(e) = self.start().await {
                failed = Some(e.to_string());
                break;
            }
        }
        Rendered { pages, failed }
    }

    pub(crate) async fn rendered_html(&self, url: &str) -> Option<String> {
        let running = self.running.as_ref()?;
        let page = new_tab(&running.browser).await.ok()?;
        let html = async {
            let _guard = load(&page, url, &self.user_agent, self.block_private).await.ok()?;
            eval(&page, "document.documentElement.outerHTML").await.ok()?.as_str().map(str::to_string)
        };
        let html = tokio::time::timeout(PAGE_TIMEOUT, html).await.ok().flatten();
        close_tab(&running.browser, &page).await;
        html
    }

    pub(crate) async fn close(mut self) {
        if let Some(mut running) = self.running.take() {
            // A hard kill: the profile is throwaway, and a polite close took over 1 s in M0.
            let _ = running.browser.kill().await;
        }
    }
}

/// Aborts a tab's request-guard task when the tab is done.
struct GuardTask(Option<tokio::task::JoinHandle<()>>);

impl Drop for GuardTask {
    fn drop(&mut self) {
        if let Some(t) = self.0.take() {
            t.abort();
        }
    }
}

const TIMED_OUT: &str = "the page did not finish rendering in 30 s";

async fn new_tab(browser: &Browser) -> std::result::Result<Page, String> {
    match tokio::time::timeout(PAGE_TIMEOUT, browser.new_page("about:blank")).await {
        Ok(page) => page.map_err(|e| e.to_string()),
        Err(_) => Err("Chrome did not open a tab in 30 s".into()),
    }
}

/// Closes a tab through the browser, which works when the page itself hangs. Also after a failed
/// or timed-out render, or the tab would keep loading next to the pages after it.
async fn close_tab(browser: &Browser, page: &Page) {
    let close = browser.execute(CloseTargetParams::new(page.target_id().clone()));
    let _ = tokio::time::timeout(CLOSE_TIMEOUT, close).await;
}

/// Loads `url` in a blank tab. Keep the guard for as long as the page is used.
async fn load(page: &Page, url: &str, user_agent: &str, block_private: bool) -> chromiumoxide::Result<GuardTask> {
    // Bring to front, then navigate: a background tab records no layout shifts (M0).
    let _ = page.bring_to_front().await;
    let _ = page.set_user_agent(user_agent).await;
    let guard = if block_private { GuardTask(Some(guard_requests(page).await?)) } else { GuardTask(None) };
    page.goto(url).await?;
    Ok(guard)
}

/// Holds every request the tab makes (navigations, redirects, scripts, images) until its host
/// is checked: private, loopback, link-local and metadata addresses fail, the rest continue.
/// The same rule the fetcher applies, so a public page cannot make Chrome reach a private
/// address. Chrome resolves the name again after the check, so DNS rebinding in between is
/// not covered here; the fetcher's own requests are.
async fn guard_requests(page: &Page) -> chromiumoxide::Result<tokio::task::JoinHandle<()>> {
    let mut paused = page.event_listener::<EventRequestPaused>().await?;
    page.execute(FetchEnableParams::default()).await?;
    let page = page.clone();
    Ok(tokio::spawn(async move {
        while let Some(event) = paused.next().await {
            let id = event.request_id.clone();
            if request_allowed(&event.request.url).await {
                let _ = page.execute(ContinueRequestParams::new(id)).await;
            } else {
                tracing::debug!("blocked a browser request to a private address");
                let _ = page.execute(FailRequestParams::new(id, ErrorReason::BlockedByClient)).await;
            }
        }
    }))
}

async fn request_allowed(raw: &str) -> bool {
    match url::Url::parse(raw) {
        Ok(u) if matches!(u.scheme(), "http" | "https" | "ws" | "wss") => !crate::crawl::host_is_private(&u).await,
        // data:, blob: and about: never leave the browser.
        Ok(_) => true,
        Err(_) => false,
    }
}

async fn render_owned(
    browser: &Browser,
    url: String,
    user_agent: &str,
    guard: bool,
    slow_ms: u64,
) -> (String, RenderedData) {
    let data = render_page(browser, &url, user_agent, guard, slow_ms).await;
    (url, data)
}

async fn render_page(
    browser: &Browser,
    url: &str,
    user_agent: &str,
    block_private: bool,
    slow_ms: u64,
) -> RenderedData {
    let failed = |error: String| RenderedData { ok: false, error: Some(error), ..Default::default() };
    let page = match new_tab(browser).await {
        Ok(p) => p,
        Err(e) => return failed(e),
    };
    let work = async {
        let _guard = load(&page, url, user_agent, block_private).await.map_err(|e| e.to_string())?;
        measure(&page, slow_ms).await
    };
    let result = tokio::time::timeout(PAGE_TIMEOUT, work).await.unwrap_or_else(|_| Err(TIMED_OUT.into()));
    close_tab(browser, &page).await;
    result.unwrap_or_else(failed)
}

async fn measure(page: &Page, slow_ms: u64) -> std::result::Result<RenderedData, String> {
    let vitals = eval(page, VITALS_JS).await.map_err(|e| e.to_string())?;
    let stats = eval(page, &STATS_JS.replace("__SLOW__", &slow_ms.to_string())).await.map_err(|e| e.to_string())?;
    let n = |v: &Value| v.as_f64().unwrap_or(0.0);
    let t = &stats["timings"];
    let metrics = PerfMetrics {
        ttfb_ms: n(&stats["ttfb"]),
        load_ms: n(&stats["load"]),
        lcp_ms: n(&vitals["lcp"]).round(),
        cls: (n(&vitals["cls"]) * 1000.0).round() / 1000.0,
        dom_nodes: n(&stats["dom"]) as u32,
        requests: n(&stats["requests"]) as u32,
        transfer_bytes: n(&stats["transfer"]) as u64,
        timings: t.is_object().then(|| NavTimings {
            dns_ms: n(&t["dns"]),
            tcp_ms: n(&t["tcp"]),
            response_ms: n(&t["response"]),
            dom_interactive_ms: n(&t["interactive"]),
            dom_content_loaded_ms: n(&t["dcl"]),
            dom_complete_ms: n(&t["complete"]),
        }),
        fcp_ms: stats["fcp"].as_f64(),
        inp_ms: vitals["inp"].as_f64(),
        layout_shifts: Some(n(&vitals["shifts"]) as u32),
        largest_shift: Some((n(&vitals["largest"]) * 1000.0).round() / 1000.0),
        slow_resources: Some(
            stats["slow"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .map(|e| SlowResource {
                            url: e["url"].as_str().unwrap_or("").to_string(),
                            ms: n(&e["ms"]),
                            kind: e["kind"].as_str().unwrap_or("").to_string(),
                        })
                        .collect()
                })
                .unwrap_or_default(),
        ),
    };
    // axe can fail on unusual pages; the metrics still count.
    let (axe, axe_passes) = run_axe(page).await.unwrap_or_default();
    Ok(RenderedData {
        ok: true,
        error: None,
        axe,
        axe_passes,
        metrics: Some(metrics),
        webmcp_tools: webmcp_tools(page).await,
    })
}

/// `WebMCP.enable`: Chrome answers with a [`ToolsAdded`] event for the tools already registered.
/// chromiumoxide's protocol version is older than WebMCP, so both are written out here.
#[derive(Debug, serde::Serialize)]
struct WebMcpEnable {}

impl chromiumoxide::Method for WebMcpEnable {
    fn identifier(&self) -> MethodId {
        "WebMCP.enable".into()
    }
}

impl chromiumoxide::Command for WebMcpEnable {
    type Response = Value;
}

#[derive(Debug, serde::Deserialize)]
struct ToolsAdded {
    #[serde(default)]
    tools: Vec<Value>,
}

impl MethodType for ToolsAdded {
    fn method_id() -> MethodId {
        "WebMCP.toolsAdded".into()
    }
}

impl CustomEvent for ToolsAdded {}

/// The page's WebMCP tools. None when this Chrome has no WebMCP.
async fn webmcp_tools(page: &Page) -> Option<Vec<WebMcpTool>> {
    let mut added = page.event_listener::<ToolsAdded>().await.ok()?;
    page.execute(WebMcpEnable {}).await.ok()?;
    // Chrome sends the event before it answers the command. One more round trip makes sure the
    // event has gone through the handler.
    eval(page, "1").await.ok()?;
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    while let Some(Some(event)) = added.next().now_or_never() {
        for t in &event.tools {
            let s = |key: &str| t[key].as_str().unwrap_or("").to_string();
            if seen.insert(t["toolId"].as_str().map_or_else(|| s("name"), str::to_string)) {
                out.push(WebMcpTool {
                    name: s("name"),
                    description: s("description"),
                    inputs: t["inputSchema"]["properties"]
                        .as_object()
                        .map(|p| p.keys().cloned().collect())
                        .unwrap_or_default(),
                    from_form: !t["backendNodeId"].is_null(),
                });
            }
        }
    }
    Some(out)
}

async fn run_axe(page: &Page) -> Option<(Vec<AxeViolation>, Vec<AxePass>)> {
    eval_unit(page, AXE).await.ok()?;
    let r = eval(page, AXE_RUN_JS).await.ok()?;
    let s = |v: &Value| v.as_str().unwrap_or("").to_string();
    let violations = r["violations"]
        .as_array()?
        .iter()
        .map(|v| AxeViolation {
            id: s(&v["id"]),
            impact: v["impact"].as_str().map(str::to_string),
            help: s(&v["help"]),
            description: s(&v["description"]),
            help_url: s(&v["helpUrl"]),
            nodes: v["nodes"].as_u64().unwrap_or(0) as u32,
            sample: v["sample"].as_str().map(str::to_string),
        })
        .collect();
    let passes = r["passes"].as_array()?.iter().map(|p| AxePass { id: s(&p["id"]), help: s(&p["help"]) }).collect();
    Some((violations, passes))
}

fn params(js: &str, by_value: bool) -> chromiumoxide::Result<EvaluateParams> {
    EvaluateParams::builder()
        .expression(js)
        .await_promise(true)
        .return_by_value(by_value)
        .build()
        .map_err(chromiumoxide::error::CdpError::msg)
}

/// Evaluates our own script in the page and returns its JSON value.
async fn eval(page: &Page, js: &str) -> chromiumoxide::Result<Value> {
    let r = page.evaluate_expression(params(js, true)?).await?;
    Ok(r.into_value::<Value>().unwrap_or(Value::Null))
}

/// Evaluates our own script for its side effects (defining `axe`).
async fn eval_unit(page: &Page, js: &str) -> chromiumoxide::Result<()> {
    page.evaluate_expression(params(js, false)?).await.map(|_| ())
}

/// Linux CI containers often run as root, where Chrome refuses to start sandboxed.
fn running_as_root() -> bool {
    cfg!(target_os = "linux")
        && std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|s| s.lines().find(|l| l.starts_with("Uid:")).map(|l| l.split_whitespace().nth(1) == Some("0")))
            .unwrap_or(false)
}

/// `chrome_path`, then `SITEVET_CHROME`, then the usual install places for this OS.
fn find_chrome(options: &Options) -> Result<PathBuf> {
    if let Some(p) = &options.chrome_path {
        return if p.is_file() {
            Ok(p.clone())
        } else {
            Err(Error::BrowserNotFound { tried: vec![format!("{} (chrome_path)", p.display())] })
        };
    }
    if let Ok(p) = std::env::var("SITEVET_CHROME") {
        let p = PathBuf::from(p);
        return if p.is_file() {
            Ok(p)
        } else {
            Err(Error::BrowserNotFound { tried: vec![format!("{} (SITEVET_CHROME)", p.display())] })
        };
    }
    let candidates = candidates();
    candidates
        .iter()
        .find(|p| p.is_file())
        .cloned()
        .ok_or_else(|| Error::BrowserNotFound { tried: candidates.iter().map(|p| p.display().to_string()).collect() })
}

fn candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    let names: &[&str] = if cfg!(windows) {
        &["chrome.exe"]
    } else {
        &["google-chrome", "google-chrome-stable", "chromium", "chromium-browser", "chrome"]
    };
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            out.extend(names.iter().map(|n| dir.join(n)));
        }
    }
    if cfg!(target_os = "macos") {
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
        for base in [Path::new("/Applications").to_path_buf(), home.join("Applications")] {
            out.push(base.join("Google Chrome.app/Contents/MacOS/Google Chrome"));
            out.push(base.join("Chromium.app/Contents/MacOS/Chromium"));
        }
    }
    if cfg!(windows) {
        for var in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
            if let Some(base) = std::env::var_os(var).map(PathBuf::from) {
                out.push(base.join(r"Google\Chrome\Application\chrome.exe"));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::engine::Events;

    use super::Renderer;

    /// Counts connections to a local port.
    fn listener() -> (u16, Arc<AtomicUsize>) {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let hits = Arc::new(AtomicUsize::new(0));
        let h = hits.clone();
        std::thread::spawn(move || {
            for _ in l.incoming().flatten() {
                h.fetch_add(1, Ordering::SeqCst);
            }
        });
        (port, hits)
    }

    /// Serves a small page, but drops the first `drops` requests for `/flaky` without an answer.
    fn flaky_server(drops: usize) -> (String, Arc<AtomicUsize>) {
        use std::io::{Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", l.local_addr().unwrap());
        let hits = Arc::new(AtomicUsize::new(0));
        let h = hits.clone();
        std::thread::spawn(move || {
            for mut c in l.incoming().flatten() {
                let h = h.clone();
                std::thread::spawn(move || {
                    let mut buf = [0; 4096];
                    let n = c.read(&mut buf).unwrap_or(0);
                    if buf[..n].starts_with(b"GET /flaky ") && h.fetch_add(1, Ordering::SeqCst) < drops {
                        return;
                    }
                    let body = "<title>x</title><h1>Hello</h1>";
                    let _ = write!(
                        c,
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                });
            }
        });
        (origin, hits)
    }

    /// Issue #29: a page that fails once renders on the second try. One that keeps failing is
    /// tried twice and keeps its reason. Each page is reported once.
    #[tokio::test]
    async fn failed_pages_are_rendered_once_more() {
        if std::env::var("SITEVET_TEST_CHROME").as_deref() != Ok("1") {
            return;
        }
        let mut options = crate::Options::default();
        options.browser = true;
        for (drops, ok) in [(1, true), (usize::MAX, false)] {
            let (origin, hits) = flaky_server(drops);
            let urls = [format!("{origin}/flaky"), format!("{origin}/a"), format!("{origin}/b")];
            let (tx, rx) = async_channel::bounded(16);
            let mut r = Renderer::launch(&options, false).await.unwrap();
            let out = r.render(&urls, &Events(Some(tx))).await;
            // Chrome starts with one blank tab. A closed tab leaves the list a moment later.
            let browser = &r.running.as_ref().unwrap().browser;
            let mut tabs = usize::MAX;
            for _ in 0..50 {
                tabs = browser.pages().await.unwrap().len();
                if tabs <= 1 {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
            r.close().await;
            // At least: Chrome sometimes sends a dropped request again by itself.
            assert!(hits.load(Ordering::SeqCst) >= 2);
            assert!(out.failed.is_none());
            assert_eq!(out.pages.len(), 3);
            let flaky = &out.pages[&urls[0]];
            assert_eq!(flaky.ok, ok, "{:?}", flaky.error);
            assert_eq!(flaky.error.as_deref(), (!ok).then_some("net::ERR_EMPTY_RESPONSE"));
            let mut seen = Vec::new();
            while let Ok(e) = rx.try_recv() {
                if let crate::AuditEvent::PageRendered { ok, index, pages, .. } = e {
                    seen.push((ok, index, pages));
                }
            }
            assert_eq!(seen, [(true, 1, 3), (true, 2, 3), (ok, 3, 3)]);
            assert!(tabs <= 1, "{tabs} tabs left open");
        }
    }

    /// A page Chrome loads from a public-looking start must not reach private addresses.
    #[tokio::test]
    async fn chrome_requests_to_private_addresses_are_blocked() {
        if std::env::var("SITEVET_TEST_CHROME").as_deref() != Ok("1") {
            return;
        }
        let (port, hits) = listener();
        let page = format!(
            "data:text/html,<title>x</title><img src=\"http://127.0.0.1:{port}/img\"><script>fetch('http://127.0.0.1:{port}/api').catch(()=>{{}})</script>"
        );
        let mut options = crate::Options::default();
        options.browser = true;

        let mut open = Renderer::launch(&options, false).await.unwrap();
        let out = open.render(std::slice::from_ref(&page), &Events(None)).await;
        open.close().await;
        assert!(out.pages[&page].ok);
        assert!(hits.load(Ordering::SeqCst) > 0, "without the guard Chrome reaches the listener");

        hits.store(0, Ordering::SeqCst);
        let mut guarded = Renderer::launch(&options, true).await.unwrap();
        let out = guarded.render(std::slice::from_ref(&page), &Events(None)).await;
        guarded.close().await;
        assert!(out.pages[&page].ok, "{:?}", out.pages[&page].error);
        assert_eq!(hits.load(Ordering::SeqCst), 0, "with the guard nothing reaches the private address");
    }
}
