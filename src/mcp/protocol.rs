use super::{Config, State, tools};
use anyhow::{Result, ensure};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Request, State as Data},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::post,
};
use rune::AppHandle;
use serde_json::{Value, json};
use std::{
    io::{self, BufRead, Write},
    time::Duration,
};
use subtle::ConstantTimeEq;
use tokio::sync::{oneshot, watch};

const VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
const LIMIT: usize = 128 * 1024;
#[derive(Clone)]
struct Access {
    host: String,
    token: watch::Receiver<String>,
}

async fn reject(request: Request, response: impl IntoResponse) -> Response {
    // A client may write its headers and JSON separately. On Windows, closing
    // with that second write outstanding can reset the connection before the
    // client receives the rejection. Discard only bounded, already-sent data.
    let headers = request.headers();
    let length = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok()?.parse::<usize>().ok());
    if !headers.contains_key(header::EXPECT) && length.is_some_and(|n| (1..=LIMIT).contains(&n)) {
        let _ = tokio::time::timeout(
            Duration::from_millis(250),
            axum::body::to_bytes(request.into_body(), LIMIT),
        )
        .await;
    }
    response.into_response()
}

async fn authorize(Data(access): Data<Access>, request: Request, next: Next) -> Response {
    let headers = request.headers();
    let value = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    if value("host") != Some(&access.host) || headers.contains_key(header::ORIGIN) {
        return reject(request, StatusCode::FORBIDDEN).await;
    }
    let supplied = value("authorization")
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("");
    if !bool::from(supplied.as_bytes().ct_eq(access.token.borrow().as_bytes())) {
        return reject(
            request,
            (
                StatusCode::UNAUTHORIZED,
                [(header::WWW_AUTHENTICATE, "Bearer")],
            ),
        )
        .await;
    }
    if headers.contains_key("mcp-protocol-version")
        && !value("mcp-protocol-version").is_some_and(|v| VERSIONS.contains(&v))
    {
        return reject(request, StatusCode::BAD_REQUEST).await;
    }
    next.run(request).await
}
pub(super) fn router(port: u16, key: watch::Receiver<String>, handle: AppHandle<State>) -> Router {
    Router::new()
        .route("/mcp", post(receive))
        .layer(DefaultBodyLimit::max(LIMIT))
        .layer(middleware::from_fn_with_state(
            Access {
                host: format!("127.0.0.1:{port}"),
                token: key,
            },
            authorize,
        ))
        .with_state(handle)
}
fn error(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}
fn result(id: &Value, result: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"result":result})
}
fn tool_result(id: &Value, data: Result<Value>) -> Value {
    let body = match data {
        Ok(data) => {
            json!({"content":[{"type":"text","text":data.to_string()}],"structuredContent":data,"isError":false})
        }
        Err(e) => json!({"content":[{"type":"text","text":format!("{e:#}")}],"isError":true}),
    };
    result(id, body)
}
enum RequestKind {
    Notification,
    Respond(Value),
    Call(tools::Tool),
}
fn parse(msg: &Value) -> RequestKind {
    use RequestKind::*;
    let id = &msg["id"];
    if msg["jsonrpc"] != "2.0"
        || !msg["method"].is_string()
        || (msg.get("id").is_some() && !(id.is_string() || id.is_i64() || id.is_u64()))
    {
        return Respond(error(&Value::Null, -32600, "Invalid request"));
    }
    if msg.get("id").is_none() {
        return Notification;
    }
    let params = &msg["params"];
    if msg.get("params").is_some() && !params.is_object() {
        return Respond(error(id, -32602, "Expected named parameters"));
    }
    Respond(match msg["method"].as_str().unwrap() {
        "initialize" => {
            let Some(version) = params["protocolVersion"].as_str() else {
                return Respond(error(id, -32602, "Missing protocolVersion"));
            };
            let selected = if VERSIONS.contains(&version) {
                version
            } else {
                VERSIONS[0]
            };
            result(
                id,
                json!({"protocolVersion":selected,"capabilities":{"tools":{}},"serverInfo":{"name":"faderbird","version":env!("CARGO_PKG_VERSION")},
                "instructions":"Start with get_status and list_devices. Use device IDs, not names. Sending to voxarc:mic can transmit live audio to other apps. Respect mute and routing intent."}),
            )
        }
        "ping" => result(id, json!({})),
        "tools/list" => result(id, json!({"tools":tools::catalog()})),
        "tools/call" => {
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            if !args.is_object() {
                return Respond(error(id, -32602, "Expected arguments object"));
            }
            match tools::Tool::parse(params["name"].as_str().unwrap_or_default(), args) {
                Ok(tool) => return Call(tool),
                Err(e) => error(id, -32602, &e.to_string()),
            }
        }
        _ => error(id, -32601, "Method not found"),
    })
}
async fn receive(
    Data(handle): Data<AppHandle<State>>,
    payload: Result<Json<Value>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let Json(msg) = match payload {
        Ok(msg) => msg,
        Err(e) => {
            return (
                e.status(),
                Json(error(&Value::Null, -32700, "Invalid JSON request")),
            )
                .into_response();
        }
    };
    match parse(&msg) {
        RequestKind::Notification => StatusCode::ACCEPTED.into_response(),
        RequestKind::Respond(value) => Json(value).into_response(),
        RequestKind::Call(tool) => {
            let (tx, rx) = oneshot::channel();
            handle.update(move |s, _| {
                if !tx.is_closed() {
                    tool.dispatch(s, tx)
                }
            });
            let reply = match tokio::time::timeout(Duration::from_secs(22), rx).await {
                Ok(Ok(data)) => data,
                _ => Err(anyhow::anyhow!(
                    "Faderbird is busy or closed. Check status before retrying."
                )),
            };
            Json(tool_result(&msg["id"], reply)).into_response()
        }
    }
}

// Resolve the live port on every call so a running stdio client survives a rebind.
fn forward(agent: &ureq::Agent, msg: &Value) -> Result<Value> {
    let config = Config::load()?;
    ensure!(config.enabled, "MCP is off in Faderbird");
    let mut response = agent
        .post(config.url())
        .header("Authorization", format!("Bearer {}", config.token()?))
        .header("Accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version", VERSIONS[0])
        .send_json(msg)?;
    let reply: Value = response.body_mut().read_json()?;
    ensure!(
        reply["id"] == msg["id"] && reply["jsonrpc"] == "2.0",
        "Unexpected response"
    );
    Ok(reply)
}
pub fn stdio() -> Result<()> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(25)))
        .build()
        .into();
    let mut out = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(msg) if line.len() <= LIMIT => match parse(&msg) {
                RequestKind::Notification => continue,
                RequestKind::Respond(value) => value,
                RequestKind::Call(_) => forward(&agent, &msg).unwrap_or_else(|_| {
                    tool_result(
                        &msg["id"],
                        Err(anyhow::anyhow!(
                            "Open Faderbird and check that its MCP server is running."
                        )),
                    )
                }),
            },
            _ => error(&Value::Null, -32700, "Invalid or oversized JSON request"),
        };
        writeln!(out, "{reply}")?;
        out.flush()?;
    }
    Ok(())
}
