use super::*;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header::AUTHORIZATION};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::post};
use serde_json::json;
use tokio::net::TcpListener;

async fn stateless_mcp(
    State(token): State<String>,
    headers: HeaderMap,
    Json(request): Json<JsonValue>,
) -> Response {
    let expected = format!("Bearer {token}");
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
        Some("tools/call") if request["params"]["name"] == "execute_action" => {
            json!({"structuredContent": request["params"]["arguments"], "content": []})
        }
        _ => return StatusCode::BAD_REQUEST.into_response(),
    };
    Json(json!({"jsonrpc":"2.0", "id":id, "result": result})).into_response()
}

#[tokio::test]
async fn discovers_and_calls_authenticated_stateless_http_tools() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/mcp", post(stateless_mcp))
        .with_state(std::env::var("PATH").unwrap());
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
    assert!(tool.call(&json!([])).await.unwrap()["error"].is_string());
    assert_eq!(
        tool.call(&json!({})).await.unwrap()["content"][0]["text"],
        "connected"
    );
    mcp.close("connector").await;
    server.abort();
}

#[tokio::test]
async fn managed_openconnector_calls_mcp_with_the_supplied_runtime_token() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let token = "test-per-account-token";
    let app = Router::new()
        .route("/mcp", post(stateless_mcp))
        .with_state(token.to_owned());
    let server = tokio::spawn(async { axum::serve(listener, app).await.unwrap() });
    let arguments = json!({ "actionId": "gmail.send_email", "connectionName": "work", "input": {
        "attachments":[{"filename":"webapp.wakefold.zip", "contentBase64":"UEs="}]
    }});
    let result = call_openconnector(&origin, token.to_owned(), arguments.clone())
        .await
        .unwrap();
    assert_eq!(result, arguments);
    assert!(
        call_openconnector(&origin, "ungranted".into(), arguments)
            .await
            .is_err()
    );
    server.abort();
}
