//! Codex rollouts: ~/.codex/sessions/YYYY/MM/DD/rollout-*.jsonl
//! Current lines are {timestamp, type, payload}. The user's words are event_msg/user_message
//! (and again as response_item/message role=user), the agent's are event_msg/agent_message,
//! tools are response_item/function_call(+_output). Older rollouts have no wrapper: the first
//! line is {id, timestamp, instructions} and the rest are bare response items. Both are read.

use super::{SessionCtx, user_kind};
use crate::model::{Event, EventKind, Harness, Pointer};
use serde_json::Value;

pub fn parse_line(v: &Value, path: &str, line: u64, s: &mut SessionCtx, out: &mut Vec<Event>) {
    let ts = v
        .get("timestamp")
        .and_then(Value::as_str)
        .map(str::to_string);
    let (ty, p) = match (v.get("type").and_then(Value::as_str), v.get("payload")) {
        (Some(t), Some(p)) => (t, p),
        // legacy: bare response item, or the header line
        (Some(_), None) => ("response_item", v),
        (None, _) => {
            if let Some(id) = v.get("id").and_then(Value::as_str) {
                s.session_id.get_or_insert_with(|| id.to_string());
            }
            return;
        }
    };
    if ty == "session_meta" {
        let meta = p.get("meta").unwrap_or(p);
        if let Some(id) = meta
            .get("id")
            .or_else(|| meta.get("session_id"))
            .and_then(Value::as_str)
        {
            s.session_id = Some(id.to_string());
        }
        if let Some(cwd) = meta.get("cwd").and_then(Value::as_str) {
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
    let sid = s.session_id.clone().unwrap_or_else(|| stem_id(path));
    let mk = |kind: EventKind, s: &SessionCtx| Event {
        session_id: s.session_id.clone().unwrap_or_else(|| sid.clone()),
        harness: Harness::Codex,
        cwd: s.cwd.clone(),
        timestamp: ts.clone(),
        at: Pointer {
            path: path.to_string(),
            line,
        },
        kind,
    };
    let pty = p.get("type").and_then(Value::as_str).unwrap_or("");
    match (ty, pty) {
        ("event_msg", "user_message") => user(s, &text_of(p), |k, s| out.push(mk(k, s))),
        ("response_item", "message") if p.get("role").and_then(Value::as_str) == Some("user") => {
            user(s, &text_of(p), |k, s| out.push(mk(k, s)))
        }
        ("event_msg", "agent_message") => agent(s, &text_of(p), |k, s| out.push(mk(k, s))),
        ("response_item", "message")
            if p.get("role").and_then(Value::as_str) == Some("assistant") =>
        {
            agent(s, &text_of(p), |k, s| out.push(mk(k, s)))
        }
        ("event_msg", "context_compacted") | ("compacted", _) => {
            out.push(mk(EventKind::Compact, s))
        }
        ("response_item", "function_call")
        | ("response_item", "custom_tool_call")
        | ("response_item", "local_shell_call") => {
            let name = p
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("shell")
                .to_string();
            let input = p
                .get("arguments")
                .or_else(|| p.get("input"))
                .or_else(|| p.get("action"))
                .map(|a| {
                    a.as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| a.to_string())
                })
                .unwrap_or_default();
            out.push(mk(EventKind::ToolCall { name, input }, s));
        }
        ("response_item", "function_call_output")
        | ("response_item", "custom_tool_call_output") => {
            let o = p.get("output").unwrap_or(&Value::Null);
            // shell output is often a JSON string {"output": "...", "metadata": {"exit_code": n}}
            let (output, code) = match o
                .as_str()
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
            {
                Some(inner) if inner.is_object() => (
                    inner
                        .get("output")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    inner
                        .get("metadata")
                        .and_then(|m| m.get("exit_code"))
                        .and_then(Value::as_i64),
                ),
                _ => {
                    let text = o
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| o.to_string());
                    // newer Codex: "Exit code: 1\nWall time: ...\nOutput:\n..."
                    let code = text
                        .lines()
                        .find_map(|l| {
                            l.trim()
                                .strip_prefix("Exit code:")
                                .or_else(|| l.trim().strip_prefix("Process exited with code"))
                        })
                        .and_then(|n| n.split_whitespace().next()?.parse().ok());
                    (text, code)
                }
            };
            out.push(mk(
                EventKind::ToolResult {
                    output,
                    is_error: code.is_some_and(|c| c != 0),
                },
                s,
            ));
        }
        _ => {}
    }
}

fn user(s: &mut SessionCtx, text: &str, mut push: impl FnMut(EventKind, &SessionCtx)) {
    let t = text.trim();
    if t.is_empty() || s.last_user.as_deref() == Some(t) {
        return;
    }
    s.last_user = Some(t.to_string());
    if let Some(k) = user_kind(t) {
        push(k, s);
    }
}

fn agent(s: &mut SessionCtx, text: &str, mut push: impl FnMut(EventKind, &SessionCtx)) {
    let t = text.trim();
    if t.is_empty() || s.last_agent.as_deref() == Some(t) {
        return;
    }
    s.last_agent = Some(t.to_string());
    push(
        EventKind::AssistantMessage {
            text: t.to_string(),
        },
        s,
    );
}

/// The words of a message, whatever shape: "message", "text", or a content array of
/// input_text / output_text / text blocks.
fn text_of(p: &Value) -> String {
    for k in ["message", "text"] {
        if let Some(t) = p.get(k).and_then(Value::as_str) {
            return t.to_string();
        }
    }
    match p.get("content") {
        Some(Value::String(t)) => t.clone(),
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|b| b.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// rollout-2026-11-03T10-00-00-<uuid>.jsonl → <uuid>
fn stem_id(path: &str) -> String {
    let stem = std::path::Path::new(path)
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let parts: Vec<&str> = stem.split('-').collect();
    if parts.len() >= 5 {
        parts[parts.len() - 5..].join("-")
    } else {
        stem
    }
}

/// Whether a Codex transcript ends mid-turn: its last task event is a start, not a finish or an
/// abort. None when it has no task events.
pub fn mid_turn(path: &str) -> Option<bool> {
    let text = super::claude::tail(path, 512 * 1024)?;
    for line in text.lines().rev() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if v.get("type").and_then(Value::as_str) != Some("event_msg") {
            continue;
        }
        match v.pointer("/payload/type").and_then(Value::as_str) {
            Some("task_started") => return Some(true),
            Some("task_complete") | Some("turn_aborted") => return Some(false),
            _ => continue,
        }
    }
    None
}
