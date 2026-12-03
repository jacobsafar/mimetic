pub mod claude;
pub mod codex;

use crate::model::{Event, Harness};

/// Parse `text` (the new bytes of a transcript file) starting at 1-based line `first_line`.
pub fn parse(harness: Harness, path: &str, text: &str, first_line: u64) -> Vec<Event> {
    let mut out = Vec::new();
    let mut session = SessionCtx::default();
    for (i, raw) in text.lines().enumerate() {
        let line = first_line + i as u64;
        let raw = raw.trim();
        if raw.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(raw) else { continue };
        match harness {
            Harness::Claude => claude::parse_line(&v, path, line, &mut session, &mut out),
            Harness::Codex => codex::parse_line(&v, path, line, &mut session, &mut out),
        }
    }
    out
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
}
