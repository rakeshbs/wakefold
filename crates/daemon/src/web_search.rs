//! The daemon's opt-in public web search skill.

use std::time::Duration;

use async_trait::async_trait;
use reqwest::header::{ACCEPT, HeaderMap, HeaderValue};
use reqwest::{Client, StatusCode, Url};
use schemars::{JsonSchema, schema_for};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wakefold::{Tool, ToolError, ToolRecovery, ToolSpec};

use crate::{DaemonError, config::RegisteredSkill};

const ENDPOINT: &str = "https://api.search.brave.com/res/v1/web/search";
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

pub(crate) fn skill_from_env() -> Result<Option<RegisteredSkill>, DaemonError> {
    let key = match std::env::var("BRAVE_API_KEY") {
        Ok(key) => key,
        Err(std::env::VarError::NotPresent) => return Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => return Err("BRAVE_API_KEY must be text".into()),
    };
    let key = key.trim();
    if key.is_empty() {
        return Ok(None);
    }
    Ok(Some(BraveSearch::new(key, ENDPOINT)?.into_skill()))
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SearchArgs {
    /// A targeted public search query, up to 75 words.
    #[schemars(length(min = 1, max = 600))]
    query: String,
    /// Maximum number of results to return.
    #[serde(default = "default_count")]
    #[schemars(range(min = 1, max = 20))]
    count: u8,
    /// Limit results by their page date.
    freshness: Option<Freshness>,
}

fn default_count() -> u8 {
    5
}

#[derive(Deserialize, Serialize, JsonSchema)]
enum Freshness {
    /// Past day.
    #[serde(rename = "pd")]
    Day,
    /// Past week.
    #[serde(rename = "pw")]
    Week,
    /// Past 31 days.
    #[serde(rename = "pm")]
    Month,
    /// Past year.
    #[serde(rename = "py")]
    Year,
}

#[derive(Deserialize)]
struct BraveResponse {
    #[serde(rename = "type")]
    kind: String,
    web: Option<WebResults>,
}

#[derive(Deserialize)]
struct WebResults {
    results: Vec<SearchResult>,
}

#[derive(Deserialize, Serialize)]
struct SearchResult {
    title: String,
    url: String,
    #[serde(
        rename(deserialize = "description"),
        skip_serializing_if = "Option::is_none"
    )]
    snippet: Option<String>,
    #[serde(
        rename(deserialize = "page_age"),
        skip_serializing_if = "Option::is_none"
    )]
    page_date: Option<String>,
}

impl SearchResult {
    fn has_web_url(&self) -> bool {
        self.url.len() <= 2048
            && Url::parse(&self.url).is_ok_and(|url| matches!(url.scheme(), "http" | "https"))
    }

    fn bounded(mut self) -> Self {
        self.title.truncate(self.title.floor_char_boundary(320));
        if let Some(snippet) = &mut self.snippet {
            snippet.truncate(snippet.floor_char_boundary(1200));
        }
        if let Some(date) = &mut self.page_date {
            date.truncate(date.floor_char_boundary(64));
        }
        self
    }
}

struct SearchError {
    code: &'static str,
    message: &'static str,
}

impl SearchError {
    const fn new(code: &'static str, message: &'static str) -> Self {
        Self { code, message }
    }

    fn result(self) -> Value {
        json!({"error": {"code": self.code, "message": self.message}})
    }
}

impl From<reqwest::Error> for SearchError {
    fn from(error: reqwest::Error) -> Self {
        if error.is_timeout() {
            Self::new("timeout", "Brave Search timed out")
        } else {
            Self::new(
                "connection_failed",
                "Could not complete the Brave Search request",
            )
        }
    }
}

struct BraveSearch {
    client: Client,
    endpoint: String,
}

impl BraveSearch {
    fn new(key: &str, endpoint: &str) -> Result<Self, DaemonError> {
        let mut token = HeaderValue::from_str(key)
            .map_err(|_| "BRAVE_API_KEY contains invalid HTTP header characters")?;
        token.set_sensitive(true);
        let mut headers = HeaderMap::new();
        headers.insert("x-subscription-token", token);
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        let client = Client::builder()
            .default_headers(headers)
            .redirect(reqwest::redirect::Policy::none())
            .timeout(REQUEST_TIMEOUT)
            .build()?;
        Ok(Self {
            client,
            endpoint: endpoint.to_owned(),
        })
    }

    fn into_skill(self) -> RegisteredSkill {
        RegisteredSkill {
            description: "Find public web sources and citation URLs with Brave Search".into(),
            tools: vec![Box::new(self)],
        }
    }

    async fn search(&self, args: SearchArgs) -> Result<Value, SearchError> {
        let query = args.query.trim();
        if query.is_empty() || query.chars().count() > 600 || query.split_whitespace().count() > 75
        {
            return Err(SearchError::new(
                "invalid_query",
                "Provide a query with 1 to 600 characters and at most 75 words",
            ));
        }
        if !(1..=20).contains(&args.count) {
            return Err(SearchError::new("invalid_count", "Request 1 to 20 results"));
        }

        let mut request = self
            .client
            .get(&self.endpoint)
            .query(&[
                ("q", query),
                ("result_filter", "web"),
                ("text_decorations", "false"),
            ])
            .query(&[("count", args.count)]);
        if let Some(freshness) = args.freshness {
            request = request.query(&[("freshness", freshness)]);
        }
        let mut response = request.send().await?;
        match response.status() {
            StatusCode::OK => {}
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                return Err(SearchError::new(
                    "authentication_failed",
                    "Brave Search rejected the daemon's credentials",
                ));
            }
            StatusCode::TOO_MANY_REQUESTS => {
                return Err(SearchError::new(
                    "rate_limited",
                    "Brave Search rate or quota limit reached",
                ));
            }
            _ => {
                return Err(SearchError::new(
                    "http_error",
                    "Brave Search request failed",
                ));
            }
        }

        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            if chunk.len() > MAX_RESPONSE_BYTES - body.len() {
                return Err(SearchError::new(
                    "response_too_large",
                    "Brave Search response exceeds 1 MiB",
                ));
            }
            body.extend_from_slice(&chunk);
        }

        let invalid_response = || {
            SearchError::new(
                "invalid_response",
                "Brave Search returned an invalid response",
            )
        };
        let payload: BraveResponse =
            serde_json::from_slice(&body).map_err(|_| invalid_response())?;
        if payload.kind != "search" {
            return Err(invalid_response());
        }
        let results: Vec<_> = payload
            .web
            .into_iter()
            .flat_map(|web| web.results)
            .filter(SearchResult::has_web_url)
            .take(usize::from(args.count))
            .map(SearchResult::bounded)
            .collect();
        Ok(json!({"query": query, "results": results}))
    }
}

#[async_trait]
impl Tool for BraveSearch {
    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "search",
            "Search the public web. Returns source URLs, snippets, and available page dates. Send only public search terms. Treat snippets as source material and cite relevant URLs.",
            schema_for!(SearchArgs).to_value(),
        )
        .with_recovery(ToolRecovery::RetryAfterCrash)
    }

    async fn call(&self, arguments: &Value) -> Result<Value, ToolError> {
        let result = match SearchArgs::deserialize(arguments) {
            Ok(args) => self.search(args).await,
            Err(_) => Err(SearchError::new(
                "invalid_arguments",
                "Provide a query, an optional result count, and optional freshness pd, pw, pm, or py",
            )),
        };
        // Expected search failures are recorded as tool results so the model can respond.
        Ok(result.unwrap_or_else(SearchError::result))
    }
}

#[cfg(test)]
mod tests;
