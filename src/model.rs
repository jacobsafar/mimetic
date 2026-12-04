//! Harness-neutral events. Every adapter (Claude Code, Codex, later T3 Code / Gemini)
//! turns its own transcript format into these, so the rest of Mimetic never sees a harness.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Harness {
    Claude,
    Codex,
}

impl Harness {
    pub fn as_str(&self) -> &'static str {
        match self {
            Harness::Claude => "claude",
            Harness::Codex => "codex",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "claude" | "claude-code" => Some(Harness::Claude),
            "codex" => Some(Harness::Codex),
            _ => None,
        }
    }
}

/// Where a piece of evidence lives: a line in a transcript. Mimetic keeps pointers, not copies,
/// so its own memory stays small and the proof can always be re-read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pointer {
    pub path: String,
    pub line: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EventKind {
    /// Something the human typed. The only source of to-dos.
    UserPrompt {
        text: String,
    },
    /// A message typed into the thread by another agent (a T3 Code hand-off, a teammate).
    /// It sets the thread's goal but its lines are never the user's to-dos.
    Relayed {
        text: String,
    },
    AssistantMessage {
        text: String,
    },
    ToolCall {
        name: String,
        input: String,
    },
    ToolResult {
        output: String,
        is_error: bool,
    },
    SubagentStart {
        name: String,
    },
    SubagentStop {
        name: String,
    },
    Compact,
    Stop {
        last_message: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub session_id: String,
    pub harness: Harness,
    pub cwd: Option<String>,
    pub timestamp: Option<String>,
    pub at: Pointer,
    #[serde(flatten)]
    pub kind: EventKind,
}

impl Event {
    /// Short text used by triage. Long tool output is clipped: only the tail matters
    /// for "did it pass", and the pointer keeps the rest reachable.
    pub fn text(&self) -> String {
        match &self.kind {
            EventKind::UserPrompt { text }
            | EventKind::Relayed { text }
            | EventKind::AssistantMessage { text } => text.clone(),
            EventKind::ToolCall { name, input } => format!("{name} {}", clip(input, 400)),
            EventKind::ToolResult { output, .. } => clip_tail(output, 800),
            EventKind::SubagentStart { name } => format!("subagent started: {name}"),
            EventKind::SubagentStop { name } => format!("subagent stopped: {name}"),
            EventKind::Compact => "context compacted".into(),
            EventKind::Stop { last_message } => last_message.clone().unwrap_or_default(),
        }
    }
}

pub fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        s.chars().take(n).collect::<String>() + "…"
    }
}

pub fn clip_tail(s: &str, n: usize) -> String {
    let c = s.chars().count();
    if c <= n {
        s.to_string()
    } else {
        "…".to_string() + &s.chars().skip(c - n).collect::<String>()
    }
}
