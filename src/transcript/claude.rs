//! Claude Code transcripts: ~/.claude/projects/<project>/<session>.jsonl
//! Each line is {type: "user"|"assistant"|..., sessionId, cwd, timestamp, isMeta?, message: {content}}.

use super::{SessionCtx, user_kind};
use crate::model::{Event, EventKind, Harness, Pointer};
use serde_json::Value;

pub fn parse_line(v: &Value, path: &str, line: u64, s: &mut SessionCtx, out: &mut Vec<Event>) {
    if let Some(id) = v.get("sessionId").and_then(Value::as_str) {
        s.session_id = Some(id.to_string());
    }
    if let Some(cwd) = v.get("cwd").and_then(Value::as_str) {
        s.cwd = Some(cwd.to_string());
    }
    let ty = v.get("type").and_then(Value::as_str).unwrap_or("");
    let ts = v
        .get("timestamp")
        .and_then(Value::as_str)
        .map(str::to_string);
    let sidechain = v
        .get("isSidechain")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let meta = v.get("isMeta").and_then(Value::as_bool).unwrap_or(false);
    // a sub-agent's own transcript (<session>/subagents/agent-*.jsonl) is its own thread,
    // "<parent session>/<agent>", so its work and what it was asked are tracked apart
    let sub = sidechain || path.contains("/subagents/");
    let mk = |kind: EventKind, s: &SessionCtx| Event {
        session_id: match (s.session_id.clone(), sub) {
            (Some(id), true) => format!("{id}/{}", file_stem(path)),
            (Some(id), false) => id,
            (None, _) => file_stem(path),
        },
        harness: Harness::Claude,
        cwd: s.cwd.clone(),
        timestamp: ts.clone(),
        at: Pointer {
            path: path.to_string(),
            line,
        },
        kind,
    };
    let content = v.get("message").and_then(|m| m.get("content"));
    match ty {
        "user" => match content {
            Some(Value::String(text)) => {
                if !meta && let Some(k) = user_kind(text) {
                    out.push(mk(if sub { as_brief(k) } else { k }, s));
                }
            }
            Some(Value::Array(blocks)) => {
                let mut typed = Vec::new();
                for b in blocks {
                    match b.get("type").and_then(Value::as_str) {
                        Some("tool_result") => {
                            let output = block_text(b.get("content"));
                            let is_error =
                                b.get("is_error").and_then(Value::as_bool).unwrap_or(false);
                            out.push(mk(EventKind::ToolResult { output, is_error }, s));
                        }
                        Some("text") => {
                            if let Some(t) = b.get("text").and_then(Value::as_str) {
                                typed.push(t.to_string());
                            }
                        }
                        _ => {}
                    }
                }
                let text = typed.join("\n");
                if !meta && let Some(k) = user_kind(&text) {
                    out.push(mk(if sub { as_brief(k) } else { k }, s));
                }
            }
            _ => {}
        },
        "assistant" => {
            if let Some(Value::Array(blocks)) = content {
                for b in blocks {
                    match b.get("type").and_then(Value::as_str) {
                        Some("text") => {
                            if let Some(t) = b.get("text").and_then(Value::as_str)
                                && !t.trim().is_empty()
                            {
                                out.push(mk(
                                    EventKind::AssistantMessage {
                                        text: t.trim().to_string(),
                                    },
                                    s,
                                ));
                            }
                        }
                        Some("tool_use") => {
                            let name = b
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or("tool")
                                .to_string();
                            let input = b.get("input").map(|i| i.to_string()).unwrap_or_default();
                            if name == "Task" || name == "Agent" {
                                let d = b
                                    .get("input")
                                    .and_then(|i| i.get("description"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("subagent")
                                    .to_string();
                                out.push(mk(EventKind::SubagentStart { name: d }, s));
                            }
                            out.push(mk(EventKind::ToolCall { name, input }, s));
                        }
                        _ => {}
                    }
                }
            }
        }
        "summary" | "system"
            if v.get("subtype").and_then(Value::as_str) == Some("compact_boundary") =>
        {
            out.push(mk(EventKind::Compact, s));
        }
        _ => {}
    }
}

fn block_text(c: Option<&Value>) -> String {
    match c {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|b| b.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn file_stem(path: &str) -> String {
    std::path::Path::new(path)
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| path.to_string())
}

/// In a sub-agent's transcript the "user" is the agent that started it.
fn as_brief(k: EventKind) -> EventKind {
    match k {
        EventKind::UserPrompt { text } => EventKind::Relayed { text },
        k => k,
    }
}
