//! MCP over stdio: newline-delimited JSON-RPC 2.0 messages.

use crate::tools::{self, Ctx, ToolError};
use serde_json::{json, Map, Value};

/// Protocol versions this server speaks, newest first.
const VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;

fn reply(id: &Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn error(id: &Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

const INSTRUCTIONS: &str = "Read-only MSI Afterburner hardware monitoring. Call afterburner_status first to see which metrics are enabled; afterburner_readings for current values; afterburner_history for the last few minutes.";
const PROFILE_INSTRUCTIONS: &str = "MSI Afterburner hardware monitoring and saved profiles. Call afterburner_status first to see which metrics are enabled; afterburner_readings for current values; afterburner_history for the last few minutes; afterburner_profiles for the saved profile slots. afterburner_apply_profile changes the graphics card's settings: call it only when the user asks for a profile, and tell them first that they must approve a Windows administrator prompt at the PC.";

fn initialize(ctx: &Ctx, params: &Map<String, Value>) -> Value {
    let asked = params.get("protocolVersion").and_then(Value::as_str);
    let version = asked
        .filter(|v| VERSIONS.contains(v))
        .unwrap_or(VERSIONS[0]);
    let instructions = if ctx.profiles.is_some() {
        PROFILE_INSTRUCTIONS
    } else {
        INSTRUCTIONS
    };
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": { "listChanged": false } },
        "serverInfo": { "name": "afterburner-mcp", "title": "MSI Afterburner metrics", "version": env!("CARGO_PKG_VERSION") },
        "instructions": instructions
    })
}

fn tool_result(outcome: Result<Value, ToolError>) -> Value {
    match outcome {
        Ok(value) => json!({
            "content": [{ "type": "text", "text": value.to_string() }],
            "structuredContent": value,
            "isError": false,
        }),
        Err(ToolError(message)) => json!({
            "content": [{ "type": "text", "text": message }],
            "isError": true,
        }),
    }
}

fn call_tool(ctx: &Ctx, id: &Value, params: &Map<String, Value>) -> Value {
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return error(id, INVALID_PARAMS, "tools/call needs a tool name");
    };
    let empty = Map::new();
    let args = match params.get("arguments") {
        None | Some(Value::Null) => &empty,
        Some(Value::Object(args)) => args,
        Some(_) => return error(id, INVALID_PARAMS, "arguments must be an object"),
    };
    match tools::call(ctx, name, args) {
        Some(outcome) => reply(id, tool_result(outcome)),
        None => error(id, INVALID_PARAMS, &format!("unknown tool: {name}")),
    }
}

fn dispatch(ctx: &Ctx, message: &Map<String, Value>) -> Option<Value> {
    let method = message.get("method").and_then(Value::as_str);
    let Some(id) = message.get("id") else {
        return None; // A notification (initialized, cancelled) or a client response: no reply.
    };
    let Some(method) = method else {
        let is_response = message.contains_key("result") || message.contains_key("error");
        return (!is_response).then(|| error(id, INVALID_REQUEST, "missing method"));
    };
    let empty = Map::new();
    let params = message
        .get("params")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    Some(match method {
        "initialize" => reply(id, initialize(ctx, params)),
        "ping" => reply(id, json!({})),
        "tools/list" => reply(id, json!({ "tools": tools::definitions(ctx) })),
        "tools/call" => call_tool(ctx, id, params),
        other => error(id, METHOD_NOT_FOUND, &format!("method not found: {other}")),
    })
}

/// The reply to a line that is not JSON (or not UTF-8).
#[must_use]
pub fn parse_error() -> String {
    error(&Value::Null, PARSE_ERROR, "parse error").to_string()
}

/// Handles one input line; returns the line to write back, if any.
pub fn handle(ctx: &Ctx, line: &str) -> Option<String> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    let response = match serde_json::from_str::<Value>(trimmed) {
        Err(_) => return Some(parse_error()),
        Ok(Value::Object(message)) => dispatch(ctx, &message),
        Ok(_) => Some(error(
            &Value::Null,
            INVALID_REQUEST,
            "expected a JSON-RPC object",
        )),
    };
    response.map(|v| v.to_string())
}
