use super::*;
use axum::http::{HeaderMap, StatusCode, header::AUTHORIZATION};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::post};
use serde_json::json;
use tokio::net::TcpListener;

async fn stateless_mcp(headers: HeaderMap, Json(request): Json<JsonValue>) -> Response {
    // PATH is available even when the test binary is run directly. The server
    // validates that the daemon resolves the reference for every request.
    let expected = format!("Bearer {}", std::env::var("PATH").unwrap());
    if headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        != Some(&expected)
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let id = &request["id"];
    let result = match request["method"].as_str() {
        // OpenConnector uses initialized requests over stateless HTTP.
        Some("server/discover") => {
            return Json(json!({"jsonrpc":"2.0", "id":id, "error":{
                "code": -32601, "message": "Method not found"
            }}))
            .into_response();
        }
        Some("initialize") => json!({
            "protocolVersion": request["params"]["protocolVersion"],
            "capabilities": {"tools": {}},
            "serverInfo": {"name":"fixture","version":"1"}
        }),
        Some("notifications/initialized") => return StatusCode::ACCEPTED.into_response(),
        Some("tools/list") => json!({"tools":[{
            "name":"list_connections", "inputSchema":{"type":"object"}
        }]}),
        Some("tools/call") if request["params"]["name"] == "list_connections" => {
            json!({"content":[{"type":"text","text":"connected"}]})
        }
        _ => return StatusCode::BAD_REQUEST.into_response(),
    };
    Json(json!({"jsonrpc":"2.0", "id":id, "result": result})).into_response()
}

#[tokio::test]
async fn discovers_and_calls_authenticated_stateless_http_tools() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let app = Router::new().route("/mcp", post(stateless_mcp));
    let server = tokio::spawn(async { axum::serve(listener, app).await.unwrap() });
    let config: ServerConfig = serde_json::from_value(json!({
        "url": url, "bearer_token_env": "PATH"
    }))
    .unwrap();
    let mut mcp = McpServer::start("connector", &config, Path::new("."))
        .await
        .unwrap();
    assert_eq!(mcp.discovered()[0]["name"], "list_connections");
    let tool = mcp
        .tool("connector", "list_connections".into(), None)
        .unwrap();
    assert_eq!(
        tool.call(&json!({})).await.unwrap()["content"][0]["text"],
        "connected"
    );
    mcp.close("connector").await;
    server.abort();
}
