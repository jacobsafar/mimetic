//! Claude Code transcripts: ~/.claude/projects/<project>/<session>.jsonl
//! Each line is {type: "user"|"assistant"|..., sessionId, cwd, timestamp, isMeta?, message: {content}}.

use super::{SessionCtx, user_kind};
use crate::model::{Event, EventKind, Harness, Pointer};
use serde_json::Value;

/// Line types Claude Code writes that Mimetic knows: read below, or bookkeeping with nothing in
/// it for Mimetic (requests, titles, modes, snapshots). Any other type is noted as a new shape.
const KNOWN_TYPES: &[&str] = &[
    "user",
    "assistant",
    "attachment",
    "system",
    "summary",
    "queue-operation",
    "api-request",
    "api-request-blob",
    "api-request-shape",
    "last-prompt",
    "custom-title",
    "ai-title",
    "agent-name",
    "atis-latch",
    "isolation-latch",
    "bridge-session",
    "session-owner",
    "pr-link",
    "frame-link",
    "mode",
    "permission-mode",
    "data-flow-records",
    "data-flow-incomplete",
    "file-history-snapshot",
    "file-history-delta",
    "tools-used",
    "relocated",
    "cost-state",
    "artifact-autoreact-ledger",
    "artifact-comment-monitor",
    "history-suppression",
    "derived-from",
    "fork-context-ref",
    "agent-setting",
    "worktree-state",
    // a background job's own log: launched, started, then a result or a failure
    "launched",
    "started",
    "result",
    "failed",
];

/// Attachments Claude Code adds to a turn. Only `queued_command` (what you typed while the
/// agent worked) is read; the rest are the harness's own context.
const KNOWN_ATTACHMENTS: &[&str] = &[
    "queued_command",
    "total_tokens_reminder",
    "deferred_tools_record",
    "deferred_tools_delta",
    "silent_turn_reminder",
    "environment",
    "prompt_snapshot",
    "mcp_instructions_delta",
    "remote_session_change",
    "date",
    "skill_listing",
    "instructions",
    "session_context",
    "edited_text_file",
    "model",
    "credential_org",
    "agent_listing_delta",
    "auto_mode",
    "hook_additional_context",
    "file",
    "compact_file_reference",
    "command_permissions",
    "thinking_drop",
    "critical_system_reminder",
    "goal_status",
    "ultra_effort_enter",
    "ultra_effort_exit",
    "task_status",
    "batching_reminder_sent",
    "inlined_image_paths",
    "invoked_skills",
    "bash_output_audience_note",
    "hook_blocking_error",
    "read_truncation_notice",
    "hook_permission_decision",
    "hook_cancelled",
    "hook_system_message",
    "nested_memory",
    "unknown_command_fallback",
    "structured_output",
    "task_reminder",
    "todo_reminder",
    "hook_success",
    "hook_non_blocking_error",
    "date_change",
    "auto_mode_exit",
    "skill_mention",
    "pdf_reference",
    "output_style",
    "companion_intro",
];

/// System line subtypes. Only `compact_boundary` is read.
const KNOWN_SYSTEM: &[&str] = &[
    "compact_boundary",
    "stop_hook_summary",
    "turn_duration",
    "bridge_status",
    "informational",
    "api_error",
    "scheduled_task_fire",
    "local_command",
    "away_summary",
    "model_refusal_fallback",
];

/// Content blocks in a message. Tool calls, results and text are read; the rest carry nothing
/// Mimetic uses.
const KNOWN_BLOCKS: &[&str] = &[
    "text",
    "tool_use",
    "tool_result",
    "thinking",
    "redacted_thinking",
    "image",
    "document",
    "server_tool_use",
    "web_search_tool_result",
    "fallback",
];

/// Whether this kind of line (as noted in a shape key) is one Mimetic knows.
pub fn knows(kind: &str, name: &str) -> bool {
    match kind {
        "type" => KNOWN_TYPES.contains(&name),
        "attachment" => KNOWN_ATTACHMENTS.contains(&name),
        "system" => KNOWN_SYSTEM.contains(&name),
        "block" => KNOWN_BLOCKS.contains(&name),
        _ => false,
    }
}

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
    if !KNOWN_TYPES.contains(&ty) {
        s.note(
            format!("claude:type:{}", if ty.is_empty() { "(none)" } else { ty }),
            line,
        );
    }
    if ty == "system" {
        let st = v.get("subtype").and_then(Value::as_str).unwrap_or("(none)");
        if !KNOWN_SYSTEM.contains(&st) {
            s.note(format!("claude:system:{st}"), line);
        }
    }
    // only the conversation's own lines: request logs carry blocks of their own
    if (ty == "user" || ty == "assistant")
        && let Some(Value::Array(blocks)) = content
    {
        for b in blocks {
            let bt = b.get("type").and_then(Value::as_str).unwrap_or("(none)");
            if !KNOWN_BLOCKS.contains(&bt) {
                s.note(format!("claude:block:{bt}"), line);
            }
        }
    }
    match ty {
        "user" => match content {
            Some(Value::String(text)) => {
                if !meta && let Some(tag) = super::unknown_tag(text) {
                    s.note(format!("claude:user_tag:{tag}"), line);
                }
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
                if !meta && let Some(tag) = super::unknown_tag(&text) {
                    s.note(format!("claude:user_tag:{tag}"), line);
                }
                if !meta && let Some(k) = user_kind(&text) {
                    out.push(mk(if sub { as_brief(k) } else { k }, s));
                }
            }
            _ => {}
        },
        // what you typed while the agent was working: Claude Code hands it over mid-turn as a
        // queued command, never as a user line of its own
        "attachment" => {
            let a = v.get("attachment");
            let at = a
                .and_then(|a| a.get("type"))
                .and_then(Value::as_str)
                .unwrap_or("(none)");
            if !KNOWN_ATTACHMENTS.contains(&at) {
                s.note(format!("claude:attachment:{at}"), line);
            }
            let queued = a.and_then(|a| a.get("type")).and_then(Value::as_str)
                == Some("queued_command")
                && a.and_then(|a| a.get("commandMode"))
                    .and_then(Value::as_str)
                    .is_none_or(|m| m == "prompt");
            // written by the harness or sent by another session or agent: never yours, though
            // another agent's message still reads as relayed
            let not_you = a.is_some_and(|a| {
                a.get("isMeta").and_then(Value::as_bool) == Some(true)
                    || a.get("rowSource").and_then(Value::as_str) == Some("harness")
                    || a.pointer("/origin/kind")
                        .and_then(Value::as_str)
                        .is_some_and(|k| k != "human")
            });
            if queued {
                let text = block_text(a.and_then(|a| a.get("prompt")));
                if !meta && let Some(tag) = super::unknown_tag(&text) {
                    s.note(format!("claude:user_tag:{tag}"), line);
                }
                if !meta && let Some(k) = user_kind(&text) {
                    let harness = a.and_then(|a| a.get("rowSource")).and_then(Value::as_str)
                        == Some("harness");
                    if sub {
                        if !harness {
                            out.push(mk(as_brief(k), s));
                        }
                    } else if !not_you || matches!(k, EventKind::Relayed { .. }) {
                        out.push(mk(k, s));
                    }
                }
            }
        }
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

/// The last `bytes` of a file, as text (the first line may be cut).
pub fn tail(path: &str, bytes: u64) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(bytes))).ok()?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// Whether a Claude Code transcript ends mid-turn: on a tool call, or on a message (a tool result
/// or a new instruction) the agent hasn't answered yet. A helper that finished, hit a limit or
/// failed ends on a reply that isn't a tool call. None when the file holds no messages.
pub fn mid_turn(path: &str) -> Option<bool> {
    // a turn's last lines are near the end; one big tool result can push them back
    let text = tail(path, 512 * 1024)?;
    for line in text.lines().rev() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        match v.get("type").and_then(Value::as_str) {
            Some("assistant") => {
                let stop = v.pointer("/message/stop_reason").and_then(Value::as_str);
                // a few tool calls are logged without a stop reason
                let calls = v
                    .pointer("/message/content")
                    .and_then(Value::as_array)
                    .is_some_and(|c| {
                        c.iter()
                            .any(|b| b.get("type").and_then(Value::as_str) == Some("tool_use"))
                    });
                return Some(stop == Some("tool_use") || (stop.is_none() && calls));
            }
            Some("user") => return Some(true),
            // a message queued for it: it's about to pick it up
            Some("attachment")
                if v.pointer("/attachment/type").and_then(Value::as_str)
                    == Some("queued_command") =>
            {
                return Some(true);
            }
            _ => continue,
        }
    }
    None
}

/// The last report a background helper sent its parent (`<task-notification>` with its task id
/// in the parent's transcript): its status ("completed", "killed", …) and when it arrived.
pub fn last_report(parent: &str, task_id: &str) -> Option<(String, String)> {
    let text = tail(parent, 4 * 1024 * 1024)?;
    let needle = format!("<task-id>{task_id}</task-id>");
    // only where it arrived: a request log replays old reports under each new call's time
    let (line, v) = text
        .lines()
        .rev()
        .filter(|l| l.contains(&needle))
        .find_map(|l| {
            let v: Value = serde_json::from_str(l).ok()?;
            matches!(
                v.get("type").and_then(Value::as_str),
                Some("user") | Some("queue-operation")
            )
            .then_some((l, v))
        })?;
    let after = &line[line.rfind(&needle)?..];
    // this report only, not the next one on the line
    let report = after.split("</task-notification>").next()?;
    let status = report
        .split_once("<status>")?
        .1
        .split_once("</status>")?
        .0
        .to_string();
    let at = v.get("timestamp")?.as_str()?.to_string();
    Some((status, at))
}

/// When a task T3 Code delegated last reported back to its parent ("Delegated task node: … in
/// child thread <thread id> [completed]:" in the parent's transcript).
pub fn delegate_reported(parent: &str, thread_id: &str) -> Option<String> {
    let text = tail(parent, 4 * 1024 * 1024)?;
    let needle = format!("child thread {thread_id} [");
    text.lines()
        .rev()
        .filter(|l| l.contains("Delegated task node:") && l.contains(&needle))
        .find_map(|l| {
            let v: Value = serde_json::from_str(l).ok()?;
            // a report that came while the parent was busy is queued as an attachment
            let queued =
                v.pointer("/attachment/type").and_then(Value::as_str) == Some("queued_command");
            match v.get("type").and_then(Value::as_str) {
                Some("user") => {}
                Some("attachment") if queued => {}
                _ => return None,
            }
            v.get("timestamp")?.as_str().map(str::to_string)
        })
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
