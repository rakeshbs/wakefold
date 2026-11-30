use std::collections::BTreeMap;
use std::future::pending;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::extract::Query;
use axum::response::IntoResponse;
use axum::{Json, Router, routing::get};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use wakefold::{
    CancellationToken, Message, ModelRequest, ModelResponse, Provider, ProviderError, RunError,
    RunOptions, Skill, ToolCall, WorkspaceStore,
};

use super::*;

const KEY: &str = "fixture-brave-key";
const QUERY: &str = "weather & climate";
const SOURCE: &str = "https://example.org/climate";
const ANSWER: &str = "See the [climate guide](https://example.org/climate).";

struct Fixture {
    endpoint: String,
    requests: Arc<AtomicUsize>,
    task: JoinHandle<std::io::Result<()>>,
}

impl Fixture {
    async fn start() -> Result<Self, DaemonError> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}/", listener.local_addr()?);
        let requests = Arc::new(AtomicUsize::new(0));
        let seen = requests.clone();
        let app = Router::new().route(
            "/",
            get(move |headers: HeaderMap, Query(params): Query<BTreeMap<String, String>>| async move {
                seen.fetch_add(1, Ordering::Relaxed);
                assert_eq!(headers["x-subscription-token"], KEY);
                assert_eq!(headers[ACCEPT], "application/json");
                assert_eq!(params["result_filter"], "web");
                assert_eq!(params["text_decorations"], "false");
                match params["q"].as_str() {
                    "limited" => (StatusCode::TOO_MANY_REQUESTS, KEY).into_response(),
                    "oversized" => " ".repeat(MAX_RESPONSE_BYTES + 1).into_response(),
                    "empty" => Json(json!({"type": "search"})).into_response(),
                    QUERY => {
                        assert_eq!(params["count"], "5");
                        assert_eq!(params["freshness"], "pw");
                        Json(json!({
                            "type": "search",
                            "web": {"results": [
                                {"title": "Unsafe link", "url": "javascript:alert(1)"},
                                {"title": "Climate guide", "url": SOURCE,
                                 "description": "An introduction to climate.",
                                 "page_age": "2026-11-28T00:00:00Z"},
                            ]}
                        })).into_response()
                    }
                    query => panic!("unexpected search query {query}"),
                }
            }),
        );
        let task = tokio::spawn(async move { axum::serve(listener, app).await });
        Ok(Self {
            endpoint,
            requests,
            task,
        })
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[tokio::test]
async fn invalid_queries_and_provider_failures_return_safe_results() -> Result<(), DaemonError> {
    let fixture = Fixture::start().await?;
    let tool = BraveSearch::new(KEY, &fixture.endpoint)?;
    let cases = [
        (json!({"query": "  "}), "invalid_query"),
        (json!({"query": QUERY, "count": 21}), "invalid_count"),
        (
            json!({"query": QUERY, "freshness": "other"}),
            "invalid_arguments",
        ),
    ];
    for (args, code) in cases {
        assert_eq!(tool.call(&args).await?["error"]["code"], code);
    }
    assert_eq!(fixture.requests.load(Ordering::Relaxed), 0);

    for (query, code) in [
        ("limited", "rate_limited"),
        ("oversized", "response_too_large"),
    ] {
        let result = tool.call(&json!({"query": query})).await?;
        assert_eq!(result["error"]["code"], code);
        assert!(!result.to_string().contains(KEY));
    }
    assert_eq!(
        tool.call(&json!({"query": "empty"})).await?["results"],
        json!([])
    );
    Ok(())
}

struct SearchProvider(Option<CancellationToken>);

#[async_trait]
impl Provider for SearchProvider {
    async fn complete_response(
        &self,
        request: ModelRequest<'_>,
    ) -> Result<ModelResponse, ProviderError> {
        Ok(match request.messages.last() {
            Some(Message::User(_)) => {
                ToolCall::new("load", "load_skill", json!({"name": "web"})).into()
            }
            Some(Message::Tool(result)) if result.call_id.as_str() == "load" => ToolCall::new(
                "search",
                "call_tool",
                json!({
                    "tool_name": "web.search", "arguments": {"query": QUERY, "freshness": "pw"}
                }),
            )
            .into(),
            Some(Message::Tool(result)) => {
                assert_eq!(result.call_id.as_str(), "search");
                assert_eq!(
                    result.value,
                    json!({"query": QUERY, "results": [{
                        "title": "Climate guide", "url": SOURCE, "snippet": "An introduction to climate.",
                        "page_date": "2026-11-28T00:00:00Z"
                    }]})
                );
                if let Some(stop) = &self.0 {
                    stop.cancel();
                    pending::<()>().await;
                }
                ModelResponse::Final(ANSWER.into())
            }
            message => panic!("unexpected search conversation boundary: {message:?}"),
        })
    }
}

#[tokio::test]
async fn journal_reuses_a_completed_search_after_reopening() -> Result<(), DaemonError> {
    let fixture = Fixture::start().await?;
    let state = tempfile::tempdir()?;
    let chat = wakefold::ChatId::new_v4();
    let prompt = "Find a source about climate.";
    {
        let mut store = WorkspaceStore::open(state.path())?;
        let skill = BraveSearch::new(KEY, &fixture.endpoint)?.into_skill();
        let tools = [skill.tools[0].as_ref()];
        let stop = CancellationToken::new();
        let result = store
            .open_journal(chat, "search")?
            .run_or_resume(
                prompt,
                &SearchProvider(Some(stop.clone())),
                &[Skill::new("web", &skill.description, &tools)],
                RunOptions::new(3).with_cancellation(stop),
            )
            .await;
        assert!(matches!(result, Err(RunError::Cancelled)), "{result:?}");
    }
    assert_eq!(fixture.requests.load(Ordering::Relaxed), 1);

    let mut reopened = WorkspaceStore::open(state.path())?;
    let skill = BraveSearch::new(KEY, &fixture.endpoint)?.into_skill();
    let tools = [skill.tools[0].as_ref()];
    let report = reopened
        .open_journal(chat, "search")?
        .run_or_resume(
            prompt,
            &SearchProvider(None),
            &[Skill::new("web", &skill.description, &tools)],
            RunOptions::new(3),
        )
        .await?;
    assert_eq!(report.answer, ANSWER);
    assert_eq!(fixture.requests.load(Ordering::Relaxed), 1);
    Ok(())
}
