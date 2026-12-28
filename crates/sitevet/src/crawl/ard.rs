//! Agentic Resource Discovery (ARD): a JSON file that lists the agents, MCP servers and skills a
//! site offers. The lookup order and the checks follow Lighthouse's port of the ARD v0.91
//! conformance test (`third-party/ard/ard.js`, upstream commit ed38eb8).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::LazyLock;

use reqwest::Method;
use serde_json::{Map, Value};
use url::Url;

use super::fetch::{Body, Fetcher, HTML_CAP};
use super::llms::is_html;
use crate::rules::kit::{clip, re};
use crate::{PageData, SiteData};

const WELL_KNOWN: [&str; 2] = ["/.well-known/ai-catalog.json", "/.well-known/ard.json"];
/// Limits on what a hostile site can make the audit do: links followed, and entries checked.
const MAX_LINKS: usize = 5;
const MAX_ENTRIES: usize = 1_000;

static IDENTIFIER: LazyLock<regex::Regex> = LazyLock::new(|| {
    let part = r"(?:[a-zA-Z0-9._~!$&'()*+,;=@/-]|%[0-9a-fA-F]{2})+";
    re(&format!("^urn:air:[a-zA-Z0-9.-]+:{part}(?::{part})?$"))
});
static MEDIA_TYPE: LazyLock<regex::Regex> = LazyLock::new(|| {
    let name = r"[0-9A-Za-z][0-9A-Za-z!#$&^_.+-]{0,126}";
    re(&format!("^{name}/{name}$"))
});

/// What the ARD lookup found, once per audit.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum Ard {
    /// Nothing advertised and nothing at the well-known paths.
    #[default]
    Absent,
    /// The site may have one: the server failed to answer. Holds the reason.
    Unknown(String),
    Found(Manifest),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Manifest {
    pub(crate) url: String,
    pub(crate) entries: usize,
    /// Breaks the ARD rules, or can't be loaded from where the site says it is.
    pub(crate) errors: Vec<String>,
    /// Valid, but harder for agents to find or use.
    pub(crate) suggestions: Vec<String>,
}

/// Absolute URLs from `rel="ai-catalog"` and `rel="ard"`: the `Link` header first, then the page's
/// `<link>` tags (`tags` holds their rel and href).
pub(crate) fn links(page: &PageData, tags: &[(String, String)]) -> Vec<String> {
    let base = Url::parse(&page.final_url).ok();
    let rel_is = |rels: &str, want: &str| rels.split_whitespace().any(|r| r.eq_ignore_ascii_case(want));
    // <url>; rel="ard"; other=x, <url2>; rel=ai-catalog
    let link = re(r#"<([^>]*)>((?:\s*;\s*[^=;,\s]+(?:\s*=\s*(?:"[^"]*"|[^",;\s]*))?)*)"#);
    let rel = re(r#"(?i);\s*rel\s*=\s*(?:"([^"]*)"|([^",;\s]*))"#);
    let mut headers: Vec<(String, String)> = Vec::new();
    for (_, value) in page.headers.iter().filter(|(k, _)| k == "link") {
        for c in link.captures_iter(value) {
            if let Some(r) = rel.captures(&c[2]) {
                let rels = r.get(1).or_else(|| r.get(2)).map_or("", |m| m.as_str());
                headers.push((rels.to_string(), c[1].to_string()));
            }
        }
    }
    [headers.as_slice(), tags]
        .into_iter()
        .flat_map(|source| {
            ["ai-catalog", "ard"].map(|want| source.iter().find(|(r, h)| rel_is(r, want) && !h.trim().is_empty()))
        })
        .flatten()
        .filter_map(|(_, href)| base.as_ref()?.join(href.trim()).ok().map(String::from))
        .collect()
}

/// Reads the locations the site advertises (robots.txt, then the start page), then the two
/// well-known paths. The first advertised one that loads wins.
pub(crate) async fn load(fetcher: &Fetcher, start: &Url, site: &SiteData, page_links: &[String]) -> Ard {
    let agentmap =
        re(r"(?im)^\s*Agentmap:\s*(\S+)").captures(&site.robots.content).and_then(|c| start.join(&c[1]).ok());
    let mut failed: Vec<(Url, String)> = Vec::new();
    for url in agentmap.into_iter().chain(page_links.iter().filter_map(|l| Url::parse(l).ok())).take(MAX_LINKS) {
        if failed.iter().any(|(u, _)| *u == url) {
            continue;
        }
        match get(fetcher, &url).await {
            Ok(body) => return found(&url, &body, &failed),
            Err(e) => failed.push((url, e.0)),
        }
    }

    let mut probes: Vec<(Url, String)> = Vec::new();
    let mut unknown = None;
    for url in WELL_KNOWN.iter().filter_map(|p| start.join(p).ok()) {
        if failed.iter().any(|(u, _)| *u == url) {
            continue;
        }
        match get(fetcher, &url).await {
            // A site that answers every path with a web page has no file here.
            Ok(body) if !is_html(&body) => probes.push((url, body)),
            Ok(_) | Err(Failure(_, true)) => {}
            Err(Failure(reason, false)) => unknown = unknown.or(Some(format!("{} {reason}", url.path()))),
        }
    }
    let is_json = |body: &str| serde_json::from_str::<Value>(body).is_ok();
    let json: Vec<&(Url, String)> = probes.iter().filter(|(_, b)| is_json(b)).collect();
    if let Some((url, body)) = json.first() {
        let mut ard = found(url, body, &failed);
        if let (Ard::Found(m), Some((other, _))) = (&mut ard, json.iter().find(|(_, b)| b != body)) {
            m.suggestions.push(format!("{} holds different content than {}", other.path(), url.path()));
        }
        ard
    } else if let Some((url, reason)) = failed.first() {
        let errors = vec![format!("the site points agents to {url}, which {reason}")];
        Ard::Found(Manifest { url: url.to_string(), errors, ..Default::default() })
    } else if let Some((url, body)) = probes.first() {
        found(url, body, &failed)
    } else {
        unknown.map_or(Ard::Absent, Ard::Unknown)
    }
}

/// Why a file did not load, and whether that means it is not there.
struct Failure(String, bool);

async fn get(fetcher: &Fetcher, url: &Url) -> Result<String, Failure> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err(Failure("is not an http or https URL".into(), true));
    }
    match fetcher.fetch(url, Method::GET, Body::Read(HTML_CAP)).await {
        Ok(f) if f.truncated => Err(Failure("is over 10 MB".into(), false)),
        Ok(f) if (200..300).contains(&f.status) && !f.body.is_empty() => {
            Ok(String::from_utf8_lossy(&f.body).trim_start_matches('\u{feff}').to_string())
        }
        Ok(f) if (200..300).contains(&f.status) => Err(Failure("is empty".into(), true)),
        Ok(f) => {
            let gone = (400..500).contains(&f.status) && f.status != 429;
            Err(Failure(format!("answered {}", f.status), gone))
        }
        Err(_) => Err(Failure("did not answer".into(), false)),
    }
}

fn found(url: &Url, body: &str, failed: &[(Url, String)]) -> Ard {
    let mut m = validate(body);
    m.url = url.to_string();
    m.suggestions
        .extend(failed.iter().map(|(u, reason)| format!("the site also points agents to {u}, which {reason}")));
    Ard::Found(m)
}

/// Types ARD defines, without parameters.
const STANDARD_TYPES: [&str; 12] = [
    "application/ai-catalog+json",
    "application/agent-card+json",
    "application/a2a-agent-card+json",
    "application/mcp-server-card+json",
    "application/agent-skills+json",
    "application/agent-skills+md",
    "application/agent-skills+zip",
    "application/agent-skills+gzip",
    "application/agent-plugins+zip",
    "application/agent-plugins+gzip",
    "application/ai-registry",
    "application/ai-registry+json",
];
/// Types whose file carries a name of its own, so an entry can leave `displayName` out.
const SELF_NAMED_TYPES: [&str; 6] = [
    "application/ai-catalog+json",
    "application/agent-card+json",
    "application/a2a-agent-card+json",
    "application/mcp-server-card+json",
    "application/agent-skills+json",
    "application/ai-registry+json",
];

// ponytail: the inner shape of trust manifests (attestations, provenance, signatures) and the
// ordering of several versions of one entry are not checked. Port them from ard.js if sites start
// publishing either.
fn validate(body: &str) -> Manifest {
    let mut m = Manifest::default();
    let root = match serde_json::from_str::<Value>(body) {
        Ok(Value::Object(o)) => o,
        Ok(_) => {
            m.errors.push("the file is not a JSON object".into());
            return m;
        }
        Err(e) => {
            m.errors.push(format!("the file is not valid JSON ({e})"));
            return m;
        }
    };
    match root.get("specVersion") {
        None | Some(Value::Null) => m.suggestions.push("add a \"specVersion\"".into()),
        Some(Value::String(_)) => {}
        Some(_) => m.errors.push("\"specVersion\" must be a string".into()),
    }
    match root.get("host") {
        None => {}
        Some(Value::Object(h)) if h.get("displayName").is_some_and(Value::is_string) => {}
        Some(_) => m.errors.push("\"host\" must be an object with a \"displayName\"".into()),
    }
    if root.contains_key("collections") {
        m.suggestions.push("move \"collections\" into \"entries\": ARD no longer reads it".into());
    }
    let Some(entries) = root.get("entries").and_then(Value::as_array) else {
        m.errors.push("the \"entries\" array is missing".into());
        return m;
    };
    m.entries = entries.len();
    let empty = Map::new();
    if entries.len() > MAX_ENTRIES {
        m.suggestions.push(format!("only the first {MAX_ENTRIES} entries were checked"));
    }
    // One identifier may be listed once per version.
    let mut versions: HashMap<&str, HashSet<Option<String>>> = HashMap::new();
    let mut repeated: BTreeSet<&str> = BTreeSet::new();
    for (i, entry) in entries.iter().take(MAX_ENTRIES).enumerate() {
        let e = entry.as_object().unwrap_or(&empty);
        let text = |key: &str| e.get(key).and_then(Value::as_str).filter(|s| !s.is_empty());
        let label = text("displayName")
            .or_else(|| text("identifier"))
            .map_or_else(|| format!("entry {}", i + 1), |s| format!("\"{}\"", clip(s, 60)));
        let (mut errors, mut suggestions) = (Vec::new(), Vec::new());
        check_entry(e, &mut errors, &mut suggestions);
        m.errors.extend(errors.into_iter().map(|p| format!("{label}: {p}")));
        m.suggestions.extend(suggestions.into_iter().map(|p| format!("{label}: {p}")));
        if let Some(id) = text("identifier") {
            let version = e.get("version").map(Value::to_string);
            let seen = versions.entry(id).or_default();
            let unversioned = !seen.is_empty() && (version.is_none() || seen.contains(&None));
            if !seen.insert(version) || unversioned {
                repeated.insert(id);
            }
        }
    }
    m.errors.extend(
        repeated.into_iter().map(|id| format!("\"{}\" is listed twice without its own \"version\"", clip(id, 60))),
    );
    m
}

fn check_entry(e: &Map<String, Value>, errors: &mut Vec<String>, suggestions: &mut Vec<String>) {
    let text = |key: &str| e.get(key).and_then(Value::as_str).filter(|s| !s.is_empty());
    for key in ["identifier", "type"] {
        if text(key).is_none() {
            errors.push(format!("\"{key}\" is missing"));
        }
    }
    for key in ["displayName", "url", "description", "version", "digest", "updatedAt"] {
        if e.get(key).is_some_and(|v| !v.is_string()) {
            errors.push(format!("\"{key}\" must be a string"));
        }
    }
    for key in ["representativeQueries", "capabilities", "tags"] {
        let strings = |v: &Value| v.as_array().is_some_and(|a| a.iter().all(Value::is_string));
        if e.get(key).is_some_and(|v| !strings(v)) {
            errors.push(format!("\"{key}\" must be a list of strings"));
        }
    }
    if e.get("metadata")
        .is_some_and(|v| !v.as_object().is_some_and(|o| o.values().all(|v| !v.is_array() && !v.is_object())))
    {
        errors.push("\"metadata\" must be an object of plain values".into());
    }
    let has = |v: &Value, key: &str| v.get(key).is_some_and(Value::is_string);
    if e.get("publisher").is_some_and(|p| !has(p, "identifier") || !has(p, "displayName")) {
        errors.push("\"publisher\" needs an \"identifier\" and a \"displayName\"".into());
    }
    match (e.contains_key("url"), e.contains_key("data")) {
        (true, true) => errors.push("has both \"url\" and \"data\", and only one is allowed".into()),
        (false, false) => errors.push("needs a \"url\" or \"data\"".into()),
        _ => {}
    }
    match e.get("trustManifests") {
        None => {}
        Some(Value::Array(manifests)) => {
            fn contributor(t: &Value) -> Option<&str> {
                t.get("contributor").and_then(Value::as_str).filter(|c| !c.is_empty())
            }
            if manifests.iter().any(|t| contributor(t).is_none()) {
                errors.push("a trust manifest has no \"contributor\"".into());
            }
            if manifests.iter().any(|t| {
                let signer = t.pointer("/signature/signer").filter(|s| !s.is_null());
                contributor(t).is_some_and(|c| signer.is_some_and(|s| s.as_str() != Some(c)))
            }) {
                errors.push("a trust manifest is signed by someone other than its \"contributor\"".into());
            }
        }
        Some(_) => errors.push("\"trustManifests\" must be a list".into()),
    }

    if text("identifier").is_some_and(|id| !IDENTIFIER.is_match(id)) {
        suggestions.push("write the identifier as urn:air:<domain>:<name>".into());
    }
    if let Some(ty) = text("type") {
        let base = ty.split(';').next().unwrap_or(ty).trim().to_ascii_lowercase();
        if !MEDIA_TYPE.is_match(&base) {
            suggestions.push(format!("\"{}\" is not a media type", clip(ty, 60)));
        } else if base == "application/mcp-server+json" {
            suggestions.push("the type is now called application/mcp-server-card+json".into());
        } else if base == "text/markdown" && !ty.contains("urn:air:agent-skills") {
            suggestions.push("a Markdown skill needs the type text/markdown; profile=\"urn:air:agent-skills\"".into());
        } else if !base.starts_with("application/") && base != "text/markdown" {
            suggestions.push(format!("\"{}\" is not a type ARD defines", clip(ty, 60)));
        } else if STANDARD_TYPES.contains(&base.as_str()) && ty.contains(';') {
            suggestions.push(format!("write the type as {base}, without parameters"));
        }
        if text("displayName").is_none() && !SELF_NAMED_TYPES.contains(&base.as_str()) {
            suggestions.push("add a \"displayName\"".into());
        }
    }
    match e.get("representativeQueries").map(|v| v.as_array().map(Vec::len)) {
        None => suggestions.push("add 2 to 5 \"representativeQueries\", or search won't find it".into()),
        Some(Some(n)) if !(2..=5).contains(&n) => {
            suggestions.push(format!("has {n} \"representativeQueries\", and 2 to 5 work best"));
        }
        Some(_) => {}
    }
    if e.contains_key("trustManifest") {
        suggestions.push("rename \"trustManifest\" to \"trustManifests\", which is a list".into());
    }
}

#[cfg(test)]
mod tests {
    use super::{links, validate};
    use crate::PageData;

    fn entry(extra: &str) -> String {
        format!(
            r#"{{"specVersion":"1.0","entries":[{{"identifier":"urn:air:acme.com:server/weather","displayName":"Weather",
            "type":"application/mcp-server-card+json","representativeQueries":["wind in Chicago","rain in Seattle"]{extra}}}]}}"#
        )
    }

    #[test]
    fn a_good_manifest_has_nothing_to_report() {
        let m = validate(&entry(r#","url":"https://acme.com/w.json""#));
        assert_eq!((m.entries, m.errors.len(), m.suggestions.len()), (1, 0, 0), "{m:?}");
    }

    #[test]
    fn broken_manifests_name_the_problem() {
        let url = r#","url":"https://acme.com/w.json""#;
        for (body, want) in [
            ("{".to_string(), "not valid JSON"),
            ("[]".into(), "not a JSON object"),
            ("{}".into(), "\"entries\" array is missing"),
            (r#"{"entries":[5]}"#.into(), "entry 1: \"identifier\" is missing"),
            (entry(""), "needs a \"url\" or \"data\""),
            (entry(&format!(r#"{url},"data":{{}}"#)), "both \"url\" and \"data\""),
            (entry(&format!(r#"{url},"capabilities":"x""#)), "\"capabilities\" must be a list of strings"),
            (entry(&format!(r#"{url},"version":2"#)), "\"version\" must be a string"),
            (entry(&format!(r#"{url},"metadata":{{"a":[1]}}"#)), "\"metadata\" must be"),
            (entry(&format!(r#"{url},"publisher":"Acme""#)), "\"publisher\" needs"),
            (entry(&format!(r#"{url},"trustManifests":[{{}}]"#)), "no \"contributor\""),
            (
                entry(&format!(r#"{url},"trustManifests":[{{"contributor":"a:b","signature":{{"signer":"c:d"}}}}]"#)),
                "signed by someone other",
            ),
        ] {
            let m = validate(&body);
            assert!(m.errors.iter().any(|e| e.contains(want)), "{want}: {:?}", m.errors);
        }
    }

    #[test]
    fn repeated_identifiers_need_versions() {
        let one =
            |v: &str| format!(r#"{{"identifier":"urn:air:a.com:x","type":"application/ai-registry","data":1{v}}}"#);
        let doc = |a: &str, b: &str| format!(r#"{{"entries":[{},{}]}}"#, one(a), one(b));
        assert!(validate(&doc(r#","version":"1""#, r#","version":"2""#)).errors.is_empty());
        assert_eq!(validate(&doc(r#","version":"1""#, "")).errors.len(), 1);
        assert_eq!(validate(&doc(r#","version":"1""#, r#","version":"1""#)).errors.len(), 1);
    }

    #[test]
    fn weak_manifests_get_suggestions_only() {
        let m = validate(
            r#"{"collections":[],"entries":[{"identifier":"weather","type":"application/mcp-server+json","url":"/w","trustManifest":{}}]}"#,
        );
        assert!(m.errors.is_empty(), "{:?}", m.errors);
        for want in [
            "specVersion",
            "collections",
            "urn:air",
            "mcp-server-card",
            "displayName",
            "representativeQueries",
            "trustManifests",
        ] {
            assert!(m.suggestions.iter().any(|s| s.contains(want)), "{want}: {:?}", m.suggestions);
        }
    }

    #[test]
    fn advertised_links_in_order() {
        let page = PageData {
            final_url: "https://a.com/en/".into(),
            headers: vec![
                ("link".into(), r#"</s.css>; rel=preload; as=style, <h-ard.json>; rel="ARD""#.into()),
                ("link".into(), r#"<https://b.com/c.json>; title="x, y"; rel="alternate ai-catalog""#.into()),
            ],
            ..Default::default()
        };
        let tags = [("ard".to_string(), "/t.json".to_string()), ("ai-catalog".to_string(), " ".to_string())];
        assert_eq!(
            links(&page, &tags),
            ["https://b.com/c.json", "https://a.com/en/h-ard.json", "https://a.com/t.json"]
        );
    }

    #[test]
    fn huge_manifests_are_cut_short() {
        let m = validate(&format!(r#"{{"specVersion":"1.0","entries":[{}0]}}"#, "0,".repeat(200_000)));
        assert_eq!(m.entries, 200_001);
        assert!(m.errors.len() < 4_000, "{}", m.errors.len());
        assert_eq!(m.suggestions[0], "only the first 1000 entries were checked");
        let trust = format!(r#","url":"https://a.com","trustManifests":[{}0]"#, "0,".repeat(200_000));
        assert_eq!(validate(&entry(&trust)).errors.len(), 1);
    }

    /// A public site must not steer the audit to a private address through its ARD links. The
    /// fetcher refuses both an IP address and a name that resolves to one.
    #[tokio::test]
    async fn private_ard_links_are_never_requested() {
        use std::time::Duration;
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = server.local_addr().unwrap().port();
        let start = url::Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap();
        let second = Duration::from_secs(1);
        let fetcher =
            crate::crawl::Fetcher::new("test".into(), start.origin(), 1, Duration::ZERO, second, true).unwrap();
        let links = ["127.0.0.1", "localhost", "[::ffff:127.0.0.1]"].map(|h| format!("http://{h}:{port}/ard.json"));
        let ard = super::load(&fetcher, &start, &Default::default(), &links).await;
        assert!(matches!(ard, super::Ard::Found(m) if m.entries == 0 && m.errors.len() == 1));
        assert!(tokio::time::timeout(Duration::from_millis(100), server.accept()).await.is_err(), "it connected");
    }
}
