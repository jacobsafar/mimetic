pub mod claude;
pub mod codex;

use crate::model::{Event, Harness};

/// Parse `text` (the new bytes of a transcript file) starting at 1-based line `first_line`.
pub fn parse(harness: Harness, path: &str, text: &str, first_line: u64) -> Vec<Event> {
    parse_noting(harness, path, text, first_line).0
}

/// Parse, and also note the lines whose shape Mimetic doesn't know (see `Shape`).
pub fn parse_noting(
    harness: Harness,
    path: &str,
    text: &str,
    first_line: u64,
) -> (Vec<Event>, Vec<Shape>, Option<String>) {
    let mut out = Vec::new();
    let mut session = SessionCtx::default();
    for (i, raw) in text.lines().enumerate() {
        let line = first_line + i as u64;
        let raw = raw.trim();
        if raw.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(raw) else {
            continue;
        };
        match harness {
            Harness::Claude => claude::parse_line(&v, path, line, &mut session, &mut out),
            Harness::Codex => codex::parse_line(&v, path, line, &mut session, &mut out),
        }
    }
    (out, session.shapes, session.cwd)
}

/// A kind of transcript line Mimetic doesn't know, like `claude:attachment:new_thing` or
/// `claude:user_tag:new-note`. Harnesses change their formats without warning, and a line read
/// wrong (a harness note taken for your words, your words never read) fails quietly; noting the
/// shapes it has never seen makes the next change show up on the dashboard the day it lands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shape {
    pub key: String,
    /// the first line it was on
    pub line: u64,
    /// how many lines had it
    pub count: u64,
}

impl SessionCtx {
    pub fn note(&mut self, key: String, line: u64) {
        match self.shapes.iter_mut().find(|s| s.key == key) {
            Some(s) => s.count += 1,
            None => self.shapes.push(Shape {
                key,
                line,
                count: 1,
            }),
        }
    }
}

/// Tags that may open a message in the user's seat on purpose: what you pasted (and HTML you
/// pasted), kept as yours.
const YOURS_TAGS: &[&str] = &[
    "pasted_content",
    "a",
    "b",
    "body",
    "button",
    "code",
    "div",
    "form",
    "h1",
    "h2",
    "h3",
    "head",
    "html",
    "i",
    "img",
    "input",
    "label",
    "li",
    "p",
    "pre",
    "script",
    "section",
    "span",
    "style",
    "svg",
    "table",
    "td",
    "template",
    "tr",
    "ul",
];

/// The tag a user-seat message opens with when no rule knows it: a harness note Mimetic may be
/// taking for your words. `None` for plain words and for every tag a rule above handles. Only a
/// lowercase tag that's closed later counts, so "<div> is off" or "<T> generic" aren't tags.
pub fn unknown_tag(text: &str) -> Option<String> {
    // what's left once known notes are cut: a new note can sit right behind one
    let cleaned = strip_blocks(text);
    let t = cleaned.trim_start();
    let rest = t.strip_prefix('<')?;
    let name: String = rest
        .chars()
        .take_while(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '-' || *c == '_')
        .collect();
    if !name.starts_with(|c: char| c.is_ascii_lowercase())
        || !rest[name.len()..].starts_with([' ', '>', '\n', '/'])
        || !t.contains(&format!("</{name}"))
        || YOURS_TAGS.contains(&name.as_str())
        || is_injected(t)
        || is_relayed(t)
    {
        return None;
    }
    Some(name)
}

/// Whether the current rules know a shape noted earlier (a later version learned it), so the
/// dashboard stops warning about it.
pub fn known_now(key: &str) -> bool {
    let mut parts = key.splitn(3, ':');
    let (Some(h), Some(kind), Some(name)) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    match (h, kind) {
        (_, "user_tag") => unknown_tag(&format!("<{name}>x</{name}>")).is_none(),
        ("claude", _) => claude::knows(kind, name),
        ("codex", _) => codex::knows(kind, name),
        _ => false,
    }
}

/// Guess the harness from a transcript path.
pub fn detect(path: &str) -> Option<Harness> {
    if path.contains("/.codex/") || path.contains("rollout-") {
        Some(Harness::Codex)
    } else if path.contains("/.claude/") || path.ends_with(".jsonl") {
        Some(Harness::Claude)
    } else {
        None
    }
}

#[derive(Default)]
pub struct SessionCtx {
    pub session_id: Option<String>,
    pub cwd: Option<String>,
    /// Codex writes the user's words twice (event_msg and response_item); keep one.
    pub last_user: Option<String>,
    pub last_agent: Option<String>,
    /// shapes of line this pass didn't know, each once with its count
    pub shapes: Vec<Shape>,
}

/// Prompts that a harness injects on the user's behalf. They are not the user's words,
/// so they must never become to-dos.
pub fn is_injected(text: &str) -> bool {
    let t = text.trim_start();
    t.is_empty()
        || t.starts_with("<command-")
        || t.starts_with("<local-command")
        || t.starts_with("Caveat:")
        || t.starts_with("<environment_context")
        || t.starts_with("<user_instructions")
        || t.starts_with("# AGENTS.md")
        || t.starts_with("<system-reminder")
        || t.starts_with("[Request interrupted")
        || t.starts_with("This session is being continued")
        || t.starts_with("<user-prompt-submit-hook")
        || t.starts_with("<local-command-stdout")
        || t.starts_with("<bash-")
        || t.starts_with("<INSTRUCTIONS>")
        || t.starts_with("<turn_aborted")
        // a Stop hook's reply (Mimetic's own nudge, said as you) comes back in the user's seat
        || t.starts_with("Stop hook feedback:")
        || t.starts_with("Stop hook blocking error")
        || t.starts_with(crate::engine::SENT_MARK)
        // Mimetic's own message, sent through T3 Code, under T3's "[T3 Code: …]" label
        || (t.starts_with("[T3 Code:")
            && crate::engine::strip_relay_tag(t).starts_with(crate::engine::SENT_MARK))
        // T3 Code's own notes: a PR it watches for you changed, or a chat moved to another account
        || (t.starts_with("Update on pull request #") && t.contains("which T3 Code is watching"))
        || (t.starts_with("Pull request #") && t.contains("T3 Code stopped watching"))
        || t.starts_with("Continue where you left off. The other Claude account")
        // a scheduled task, CI watchers and artifact notes (a skill's instructions are handled in
        // user_kind: only what you typed after the command is yours)
        || t.starts_with("<scheduled-task")
        // a helper reporting back: what it found or suggests is its report, not your ask
        || t.starts_with("<task-notification")
        // a task T3 Code delegated, reporting back to the chat that started it
        || t.starts_with("Delegated task node:")
        || t.starts_with("<ci-monitor-event")
        || t.starts_with("<artifact-content-authored-by-others")
        // a slash command's instructions, like a skill's
        || t.starts_with("<create-pr-command")
        // Claude Code's note about its other sessions, in the user's seat
        || t.starts_with("<side-sessions-event")
}

/// Messages another agent sent into the thread in the user's seat. T3 Code tags its hand-offs
/// "[T3 Code: the agent in T3 thread ... sent this message, not the user.]".
pub fn is_relayed(text: &str) -> bool {
    let t = text.trim_start();
    t.starts_with("[T3 Code:")
        || text.contains("sent this message, not the user")
        || t.starts_with("<teammate-message")
        || t.starts_with("<subagent")
        // T3 Code's orchestrator briefs its sub-agents and hands context to new threads like this
        || (t.starts_with("Act as the ") && t.contains("sub-agent"))
        || t.starts_with("Context handoff (")
        // a coordinator session handing work to a thread session
        || t.starts_with("The note below was written by the coordinator")
        || t.starts_with("<coordinator-relay")
        || t.starts_with("<relay from=")
        // another session speaking in the user's seat
        || t.starts_with("Another Claude session sent a message")
        || t.starts_with("<cross-session-message")
        || t.starts_with("<agent-message")
        // a worker fork's directive, written by the agent that forked it
        || t.starts_with("<fork-boilerplate")
}

/// The user-seat message as an event: the user's own prompt, a relayed one, or nothing.
pub fn user_kind(text: &str) -> Option<crate::model::EventKind> {
    use crate::model::EventKind;
    let cleaned = strip_blocks(text);
    let mut text = cleaned.trim();
    // a skill's instructions: only the arguments you typed after the slash command are yours
    if text.starts_with("Base directory for this skill:") {
        text = text
            .rsplit_once("\nARGUMENTS:")
            .map(|(_, a)| a.trim())
            .unwrap_or("");
    }
    if is_injected(text) {
        None
    } else if is_relayed(text) {
        Some(EventKind::Relayed {
            text: text.to_string(),
        })
    } else {
        Some(EventKind::UserPrompt {
            text: text.to_string(),
        })
    }
}

/// Harness notes that ride along inside a user message (reminders, IDE selections, what you were
/// looking at). They are not the user's words, so they are cut out before anything reads it.
const STRIPPED: &[&str] = &[
    "system-reminder",
    "system-note",
    "ide_selection",
    "ide_opened_file",
    "user-prompt-submit-hook",
    // T3 Code's quotes of earlier replies, when you answer part of one
    "assistant_citations",
    // the artifact or simulator screenshot you were looking at when you wrote
    "artifact-view-context",
    "preview-annotation-context",
];

/// Cut the harness notes (`STRIPPED`) out of a user message.
pub fn strip_blocks(text: &str) -> String {
    let mut out = text.to_string();
    for tag in STRIPPED {
        let (open, close) = (format!("<{tag}"), format!("</{tag}>"));
        while let Some(i) = out.find(&open) {
            match out[i..].find(&close) {
                Some(j) => out.replace_range(i..i + j + close.len(), ""),
                None => {
                    out.truncate(i);
                    break;
                }
            }
        }
    }
    // "[Image: original 1320x2868, ...]" and "[Image #1]": a pasted image, not words; what you
    // wrote beside it stays. "[assistant-quote-1]" marks where a quoted reply sat
    for open in ["[Image #", "[Image:", "[assistant-quote-"] {
        while let Some(i) = out.find(open) {
            match out[i..].find(']') {
                Some(j) => out.replace_range(i..i + j + 1, ""),
                None => break,
            }
        }
    }
    out
}
