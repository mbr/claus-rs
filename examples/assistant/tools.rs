//! Executes client-side tools requested by the assistant.

use std::{error::Error, io::Read, net::IpAddr, time::Duration};

use claus::anthropic::{Content, ToolResult};
use jiff::Timestamp;
use reqwest::{
    Url,
    blocking::Client,
    header::{ACCEPT, CONTENT_TYPE, HeaderValue},
    redirect::Policy,
};
use schemars::JsonSchema;
use sec::Secret;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Maximum size of a page before parsing HTML.
const MAX_PAGE_BYTES: u64 = 2 * 1024 * 1024;

/// Maximum number of page characters to send to the model.
const MAX_TEXT_CHARS: usize = 50_000;

/// Input to the web search tool.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WebSearchInput {
    /// The query to search for.
    query: String,
}

/// Requests the current time without any parameters.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DateTimeInput {}

/// Input to the page reader.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FetchPageInput {
    /// The public HTTPS URL of the page to fetch.
    url: String,
}

/// Returns one result per client tool call, in the order requested.
pub fn execute(
    client: &Client,
    brave_api_key: &Secret<String>,
    contents: Vec<Content>,
) -> Vec<ToolResult> {
    let mut results = Vec::new();
    for item in contents {
        if let Content::ToolUse(call) = item {
            let result = match run(client, brave_api_key, &call.name, call.input) {
                Ok(output) => ToolResult::success(call.id, output),
                Err(error) => ToolResult::error(call.id, error.to_string()),
            };
            results.push(result);
        }
    }
    results
}

/// Validates the arguments before running a tool.
fn run(
    client: &Client,
    brave_api_key: &Secret<String>,
    name: &str,
    input: Value,
) -> Result<String, Box<dyn Error>> {
    // Serde also accepts positional arrays for structs, unlike the tool schemas.
    if !input.is_object() {
        return Err("expected a JSON object for tool arguments".into());
    }
    match name {
        "web_search" => {
            let WebSearchInput { query } = serde_json::from_value(input)?;
            if query.trim().is_empty() {
                return Err("expected a non-empty search query".into());
            }
            web_search(client, brave_api_key, &query)
        }
        "get_datetime" => {
            let _: DateTimeInput = serde_json::from_value(input)?;
            Ok(Timestamp::now().to_string())
        }
        "fetch_page" => {
            let FetchPageInput { url } = serde_json::from_value(input)?;
            fetch_page(&url)
        }
        _ => Err(format!("unknown tool: {name}").into()),
    }
}

/// Web results may be absent when Brave finds no matches.
#[derive(Deserialize)]
struct SearchResponse {
    /// The web portion of the search response.
    web: Option<WebResults>,
}

/// The search hits for a query.
#[derive(Default, Deserialize)]
struct WebResults {
    /// Pages in relevance order.
    results: Vec<SearchResult>,
}

/// Fields of a search hit returned to the model.
#[derive(Deserialize, Serialize)]
struct SearchResult {
    /// The page title.
    title: String,
    /// A snippet from the page, if available.
    description: Option<String>,
    /// The full URL of the page.
    url: String,
}

/// Queries Brave Search and returns the hits as JSON.
fn web_search(
    client: &Client,
    api_key: &Secret<String>,
    query: &str,
) -> Result<String, Box<dyn Error>> {
    let mut token = HeaderValue::from_str(api_key.reveal_str())?;
    token.set_sensitive(true);
    let request = client
        .get("https://api.search.brave.com/res/v1/web/search")
        .query(&[("q", query)])
        .header(ACCEPT, "application/json")
        .header("X-Subscription-Token", token)
        .build()?;
    let raw = super::send_request(client, request)?;
    let response: SearchResponse = serde_json::from_str(&raw)?;
    let results = response.web.unwrap_or_default().results;
    Ok(serde_json::to_string(&results)?)
}

/// Fetches a public page without following redirects or sending credentials.
fn fetch_page(input: &str) -> Result<String, Box<dyn Error>> {
    let url = Url::parse(input)?;
    if input.chars().any(char::is_control)
        || url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("expected an HTTPS URL without credentials or a custom port".into());
    }
    let domain = url
        .domain()
        .filter(|host| host.trim_end_matches('.').contains('.'))
        .ok_or("expected a public domain name")?;
    let addresses = url.socket_addrs(|| None)?;
    if addresses.is_empty() || addresses.iter().any(|addr| !public_address(addr.ip())) {
        return Err("the page must resolve to public addresses only".into());
    }

    // Pin the checked addresses so DNS cannot change between check and use.
    let client = Client::builder()
        .no_proxy()
        .resolve_to_addrs(domain, &addresses)
        .redirect(Policy::none())
        .timeout(Duration::from_secs(15))
        .build()?;
    let response = client
        .get(url)
        .send()
        .map_err(reqwest::Error::without_url)?;
    if !response.status().is_success() {
        return Err(format!("page returned HTTP {}", response.status()).into());
    }
    let media_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next());
    if !media_type.is_some_and(|ty| ty.trim().eq_ignore_ascii_case("text/html")) {
        return Err("expected a text/html page".into());
    }
    page_text(response)
}

/// Excludes local and special-purpose networks, including IPv6 tunnels.
fn public_address(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            !ip.is_private()
                && !ip.is_loopback()
                && !ip.is_link_local()
                && !ip.is_documentation()
                && !matches!(
                    ip.octets(),
                    [0 | 224.., ..]
                        | [100, 64..=127, ..]
                        | [192, 0, 0, _]
                        | [192, 88, 99, _]
                        | [198, 18 | 19, ..]
                )
        }
        IpAddr::V6(ip) => {
            matches!(ip.segments(), [0x2000..=0x3fff, ..])
                && !matches!(
                    ip.segments(),
                    [0x2001, 0..=0x1ff | 0xdb8, ..] | [0x2002, ..] | [0x3fff, 0..=0xfff, ..]
                )
        }
    }
}

/// Bounds the download before rendering and truncates on a character boundary.
fn page_text(reader: impl Read) -> Result<String, Box<dyn Error>> {
    let mut html = Vec::new();
    reader.take(MAX_PAGE_BYTES + 1).read_to_end(&mut html)?;
    if html.len() as u64 > MAX_PAGE_BYTES {
        return Err("page exceeds the download limit".into());
    }
    let html = str::from_utf8(&html)?;
    let mut text = html2text::from_read(html.as_bytes(), 80)?;
    if let Some((end, _)) = text.char_indices().nth(MAX_TEXT_CHARS) {
        text.truncate(end);
        text.push_str("\n[page truncated]");
    }
    Ok(text)
}

/// Exercises tool handling without making requests.
#[cfg(test)]
mod tests {
    use std::{
        error::Error,
        io::{self, Read},
    };

    use reqwest::blocking::Client;
    use sec::Secret;
    use serde_json::json;

    use super::{MAX_PAGE_BYTES, MAX_TEXT_CHARS, execute, fetch_page, page_text, public_address};

    /// A failed call does not discard other results from the same message.
    #[test]
    fn batches_successes_and_errors() -> Result<(), Box<dyn Error>> {
        let contents = serde_json::from_value(json!([
            {"type": "tool_use", "id": "a", "name": "web_search", "input": {}},
            {"type": "text", "text": "Checking the time"},
            {"type": "tool_use", "id": "b", "name": "get_datetime", "input": {}},
            {"type": "future_block"},
            {"type": "tool_use", "id": "c", "name": "get_datetime", "input": []},
            {"type": "tool_use", "id": "d", "name": "fetch_page", "input": {"url": 42}},
            {"type": "tool_use", "id": "e", "name": "unknown", "input": {}}
        ]))?;
        let results = execute(&Client::builder().build()?, &Secret::default(), contents);
        let statuses: Vec<_> = results
            .iter()
            .map(|r| (r.tool_use_id.as_str(), r.is_error.unwrap_or(false)))
            .collect();
        assert_eq!(
            statuses,
            [
                ("a", true),
                ("b", false),
                ("c", true),
                ("d", true),
                ("e", true)
            ]
        );
        Ok(())
    }

    /// Rejects invalid targets and non-public DNS answers.
    #[test]
    fn rejects_unsafe_destinations() -> Result<(), Box<dyn Error>> {
        for url in [
            "not a URL",
            "file:///etc/hosts",
            "https://127.0.0.1/",
            "https://[::1]/",
        ] {
            assert!(fetch_page(url).is_err());
        }
        for ip in ["10.0.0.1", "169.254.169.254", "::ffff:127.0.0.1", "fd00::1"] {
            assert!(!public_address(ip.parse()?));
        }
        assert!(public_address("1.1.1.1".parse()?));
        Ok(())
    }

    /// Downloads and rendered text have distinct byte and character limits.
    #[test]
    fn bounds_page_processing() -> Result<(), Box<dyn Error>> {
        assert!(page_text(io::repeat(b'x').take(MAX_PAGE_BYTES + 1)).is_err());
        assert!(page_text(&b"\xff"[..]).is_err());
        let html = "\u{e9}".repeat(MAX_TEXT_CHARS + 1);
        let text = page_text(html.as_bytes())?;
        let body = text
            .strip_suffix("\n[page truncated]")
            .ok_or("expected truncation")?;
        assert_eq!(body.chars().count(), MAX_TEXT_CHARS);
        Ok(())
    }
}
