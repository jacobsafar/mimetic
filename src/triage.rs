//! The forgetting engine's judge. For each event Jev answers three typed questions:
//! which to-do is it about, is it proof that to-do is done, and should Mimetic keep it.
//! Without TYPESAFE_API_KEY a word-overlap stand-in answers the same questions.

use crate::ledger::Todo;
use crate::model::{Event, EventKind};
use anyhow::{Result, bail};
use serde_json::{Map, Value, json};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Keep {
    /// Noise: forget it now.
    Drop,
    /// Might matter soon: hold it in the attention buffer with a short TTL.
    Attend,
    /// Proof or a decision: keep a pointer in the ledger for good.
    Evidence,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Judgement {
    pub todo: Option<i64>,
    /// Probability the event proves that to-do is done.
    pub proof: f64,
    pub keep: Keep,
}

pub enum Judge {
    Heuristic,
    Jev(Jev),
}

pub struct Jev {
    http: reqwest::Client,
    key: String,
    url: String,
}

impl Judge {
    pub fn from_env() -> Self {
        match std::env::var("TYPESAFE_API_KEY")
            .ok()
            .filter(|k| !k.is_empty())
        {
            Some(key) => Judge::Jev(Jev {
                http: reqwest::Client::new(),
                key,
                url: std::env::var("TYPESAFE_URL")
                    .unwrap_or_else(|_| "https://api.typesafe.ai/v1/systemone".into()),
            }),
            None => Judge::Heuristic,
        }
    }
    pub fn name(&self) -> &'static str {
        match self {
            Judge::Heuristic => "heuristic",
            Judge::Jev(_) => "jev",
        }
    }
    /// `ctx` is the tool call a result answers, so "6 passed" can be tied to "pnpm test webhook".
    pub async fn judge(&self, ev: &Event, ctx: &str, todos: &[Todo]) -> Judgement {
        let open: Vec<&Todo> = todos
            .iter()
            .filter(|t| t.status != "done" && t.status != "dropped")
            .collect();
        if open.is_empty() {
            return Judgement {
                todo: None,
                proof: 0.0,
                keep: Keep::Drop,
            };
        }
        match self {
            Judge::Heuristic => heuristic(ev, ctx, &open),
            Judge::Jev(j) => match j.judge(ev, ctx, &candidates(ev, ctx, &open, 6)).await {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("mimetic: Jev call failed ({e}); using the stand-in");
                    heuristic(ev, ctx, &open)
                }
            },
        }
    }
}

impl Jev {
    async fn judge(&self, ev: &Event, ctx: &str, open: &[&Todo]) -> Result<Judgement> {
        let mut todo_criteria = Map::new();
        for t in open {
            todo_criteria.insert(format!("todo_{}", t.id), Value::String(t.text.clone()));
        }
        todo_criteria.insert(
            "none".into(),
            Value::String("The event is not about any of these to-dos.".into()),
        );
        let body = json!({
            "model": "jev-latest",
            "state": {
                "event_kind": kind_name(&ev.kind),
                "event": ev.text(),
                "answers_tool_call": ctx,
                "open_todos": open.iter().map(|t| json!({"id": format!("todo_{}", t.id), "text": t.text, "status": t.status})).collect::<Vec<_>>()
            },
            "questions": {
                "relevant": {"type": "choice", "instructions": "Which open to-do is this event from an AI coding thread about?", "criteria": todo_criteria},
                "proof": {"type": "noul", "instructions": "Does this event show concrete proof that the to-do it is about is complete, such as a passing test run, a diff, or a PR link? An agent only saying it is done is not proof.",
                          "criteria": {"true": "Concrete proof the to-do is complete.", "false": "No concrete proof, or only a claim."}},
                "keep": {"type": "choice", "instructions": "Should an overwatcher with a tiny memory keep this event?",
                         "criteria": {"drop": "Routine noise that can be forgotten now.", "attend": "Might matter in the next few minutes, such as a failure that may be retried.", "evidence": "Proof of a to-do or a decision worth keeping."}}
            }
        });
        let resp = self
            .http
            .post(&self.url)
            .bearer_auth(&self.key)
            .json(&body)
            .send()
            .await?;
        let status = resp.status();
        let v: Value = resp.json().await?;
        if !status.is_success() {
            bail!(
                "HTTP {status}: {}",
                v.get("detail").map(|d| d.to_string()).unwrap_or_default()
            );
        }
        let a = v.get("answers").cloned().unwrap_or(Value::Null);
        let todo = a
            .pointer("/relevant/choice")
            .and_then(Value::as_str)
            .and_then(|c| c.strip_prefix("todo_"))
            .and_then(|n| n.parse().ok());
        let proof = a
            .pointer("/proof/noul")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let keep = match a.pointer("/keep/choice").and_then(Value::as_str) {
            Some("evidence") => Keep::Evidence,
            Some("attend") => Keep::Attend,
            _ => Keep::Drop,
        };
        Ok(Judgement {
            todo,
            proof: if todo.is_some() { proof } else { 0.0 },
            keep,
        })
    }
}

pub fn kind_name(k: &EventKind) -> &'static str {
    match k {
        EventKind::UserPrompt { .. } => "user_prompt",
        EventKind::Relayed { .. } => "relayed",
        EventKind::AssistantMessage { .. } => "assistant_message",
        EventKind::ToolCall { .. } => "tool_call",
        EventKind::ToolResult { .. } => "tool_result",
        EventKind::SubagentStart { .. } => "subagent_start",
        EventKind::SubagentStop { .. } => "subagent_stop",
        EventKind::Compact => "compact",
        EventKind::Stop { .. } => "stop",
    }
}

const STOP: &[&str] = &[
    "the", "and", "for", "with", "that", "this", "from", "into", "when", "then", "have", "your",
    "make", "sure", "keep", "add", "added", "adding", "all", "are", "can", "you", "use", "using",
    "now", "also", "them", "they", "just", "file", "files",
];

pub fn words(s: &str) -> Vec<String> {
    s.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() >= 3 && !STOP.contains(w))
        .map(|w| w.trim_end_matches('s').to_string())
        .collect()
}

/// How well a to-do matches some text: (matched words, fraction of the to-do's words matched).
pub fn overlap(todo: &str, text_words: &[String]) -> (usize, f64) {
    let tw = words(todo);
    if tw.is_empty() {
        return (0, 0.0);
    }
    let hits = tw.iter().filter(|w| text_words.contains(w)).count();
    (hits, hits as f64 / tw.len() as f64)
}

/// The open to-dos an event could plausibly be about, best first. Jev gets only these, one
/// short list per question, never every to-do in the thread.
pub fn candidates<'a>(ev: &Event, ctx: &str, open: &[&'a Todo], n: usize) -> Vec<&'a Todo> {
    let ew = words(&format!("{ctx} {}", ev.text()));
    let mut scored: Vec<(f64, &Todo)> = open
        .iter()
        .map(|t| {
            let (hits, frac) = overlap(&t.text, &ew);
            (frac + hits as f64 * 0.01, *t)
        })
        .filter(|(s, _)| *s > 0.0)
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    scored.into_iter().take(n).map(|x| x.1).collect()
}

/// A command that checks work rather than changes it: tests, builds, linters, type checks, CI, PRs.
fn is_check(ctx: &str) -> bool {
    let l = ctx.to_lowercase();
    [
        "test",
        "vitest",
        "jest",
        "pytest",
        "cargo check",
        "cargo build",
        "build",
        "lint",
        "tsc",
        "typecheck",
        "type-check",
        "xcodebuild",
        "gh pr",
        "gh api",
        "pulls",
        "ci ",
        "check",
    ]
    .iter()
    .any(|k| l.contains(k))
}

fn heuristic(ev: &Event, ctx: &str, open: &[&Todo]) -> Judgement {
    let text = ev.text();
    let ew = words(&format!("{ctx} {text}"));
    let mut best: Option<(i64, f64)> = None;
    for t in open {
        let need = words(&t.text).len().min(2);
        let (hits, frac) = overlap(&t.text, &ew);
        // fraction of the to-do's words seen, with more matched words breaking ties
        let score = frac + hits as f64 * 0.01;
        if hits >= need.max(1) && frac >= 0.5 && best.is_none_or(|(_, s)| score > s) {
            best = Some((t.id, score));
        }
    }
    let l = text.to_lowercase();
    let passed = l.contains(" passed")
        || l.contains("0 failed")
        || l.contains("tests pass")
        || l.contains("build succeeded")
        || l.contains("finished `");
    let pr = l.contains("/pull/") || l.contains("merged");
    let proof = match &ev.kind {
        // proof is a check that passed (or a PR), tied to the command that produced it
        EventKind::ToolResult {
            is_error: false, ..
        } if (passed && is_check(ctx)) || pr => 0.9,
        EventKind::ToolResult { .. } => 0.0,
        EventKind::AssistantMessage { .. }
            if l.contains("done")
                || l.contains("added")
                || l.contains("opened pr")
                || l.contains("complete")
                || l.contains("finished") =>
        {
            0.5
        }
        _ => 0.1,
    };
    let todo = best.map(|b| b.0);
    let keep = match (&ev.kind, todo) {
        (_, Some(_)) if proof >= 0.5 => Keep::Evidence,
        (EventKind::ToolResult { is_error: true, .. }, _) => Keep::Attend,
        (_, Some(_)) => Keep::Attend,
        _ => Keep::Drop,
    };
    Judgement {
        todo,
        proof: if todo.is_some() { proof } else { 0.0 },
        keep,
    }
}
