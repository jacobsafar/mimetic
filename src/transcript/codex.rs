//! Codex rollouts: ~/.codex/sessions/YYYY/MM/DD/rollout-*.jsonl
//! Each line is {timestamp, type, payload}. The user's words are event_msg/user_message,
//! the agent's are event_msg/agent_message, tools are response_item/function_call(+_output).

use super::{is_injected, SessionCtx};
use crate::model::{Event, EventKind, Harness, Pointer};
use serde_json::Value;

pub fn parse_line(v: &Value, path: &str, line: u64, s: &mut SessionCtx, out: &mut Vec<Event>) {
    let ty = v.get("type").and_then(Value::as_str).unwrap_or("");
    let p = v.get("payload").unwrap_or(&Value::Null);
    let ts = v.get("timestamp").and_then(Value::as_str).map(str::to_string);
    if ty == "session_meta" {
        if let Some(id) = p.get("id").and_then(Value::as_str) {
            s.session_id = Some(id.to_string());
        }
        if let Some(cwd) = p.get("cwd").and_then(Value::as_str) {
            s.cwd = Some(cwd.to_string());
        }
        return;
    }
    if ty == "turn_context" {
        if let Some(cwd) = p.get("cwd").and_then(Value::as_str) {
            s.cwd = Some(cwd.to_string());
        }
        return;
    }
    let mk = |kind: EventKind, s: &SessionCtx| Event {
        session_id: s.session_id.clone().unwrap_or_else(|| path.to_string()),
        harness: Harness::Codex,
        cwd: s.cwd.clone(),
        timestamp: ts.clone(),
        at: Pointer { path: path.to_string(), line },
        kind,
    };
    let pty = p.get("type").and_then(Value::as_str).unwrap_or("");
    match (ty, pty) {
        ("event_msg", "user_message") => {
            let text = p.get("message").and_then(Value::as_str).unwrap_or("");
            if !is_injected(text) {
                out.push(mk(EventKind::UserPrompt { text: text.trim().to_string() }, s));
            }
        }
        ("event_msg", "agent_message") => {
            if let Some(t) = p.get("message").and_then(Value::as_str) {
                out.push(mk(EventKind::AssistantMessage { text: t.trim().to_string() }, s));
            }
        }
        ("event_msg", "context_compacted") => out.push(mk(EventKind::Compact, s)),
        ("response_item", "function_call") | ("response_item", "custom_tool_call") | ("response_item", "local_shell_call") => {
            let name = p.get("name").and_then(Value::as_str).unwrap_or("shell").to_string();
            let input = p
                .get("arguments")
                .or_else(|| p.get("input"))
                .or_else(|| p.get("action"))
                .map(|a| a.as_str().map(str::to_string).unwrap_or_else(|| a.to_string()))
                .unwrap_or_default();
            out.push(mk(EventKind::ToolCall { name, input }, s));
        }
        ("response_item", "function_call_output") | ("response_item", "custom_tool_call_output") => {
            let o = p.get("output").unwrap_or(&Value::Null);
            // Codex wraps shell output as a JSON string {"output": "...", "metadata": {"exit_code": n}}
            let (output, code) = match o.as_str().and_then(|s| serde_json::from_str::<Value>(s).ok()) {
                Some(inner) => (
                    inner.get("output").and_then(Value::as_str).unwrap_or("").to_string(),
                    inner.get("metadata").and_then(|m| m.get("exit_code")).and_then(Value::as_i64),
                ),
                None => (o.as_str().map(str::to_string).unwrap_or_else(|| o.to_string()), None),
            };
            out.push(mk(EventKind::ToolResult { output, is_error: code.is_some_and(|c| c != 0) }, s));
        }
        _ => {}
    }
}
