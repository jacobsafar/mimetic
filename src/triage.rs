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
    /// Probability the event is the agent's reply handing over what the to-do asks for in words
    /// (ideas, names, an answer).
    pub answer: f64,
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
            Some(key) => Judge::jev(
                &key,
                &std::env::var("TYPESAFE_URL")
                    .unwrap_or_else(|_| "https://api.typesafe.ai/v1/systemone".into()),
            ),
            None => Judge::Heuristic,
        }
    }

    /// Jev at `url` (TypeSafe's System One endpoint, or a stand-in server in tests).
    pub fn jev(key: &str, url: &str) -> Self {
        Judge::Jev(Jev {
            http: reqwest::Client::new(),
            key: key.to_string(),
            url: url.to_string(),
        })
    }
    pub fn name(&self) -> &'static str {
        match self {
            Judge::Heuristic => "heuristic",
            Judge::Jev(_) => "jev",
        }
    }
    /// `ctx` is the tool call a result answers, so "6 passed" can be tied to "pnpm test webhook".
    /// `remote` is false for chats you haven't attached a drop to: their events never leave the
    /// Mac, and the stand-in answers.
    pub async fn judge(&self, ev: &Event, ctx: &str, todos: &[Todo], remote: bool) -> Judgement {
        let open: Vec<&Todo> = todos
            .iter()
            .filter(|t| t.status != "done" && t.status != "dropped")
            .collect();
        if open.is_empty() {
            return Judgement {
                todo: None,
                proof: 0.0,
                answer: 0.0,
                keep: Keep::Drop,
            };
        }
        match self {
            Judge::Heuristic => heuristic(ev, ctx, &open),
            Judge::Jev(_) if !remote => heuristic(ev, ctx, &open),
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

impl Judge {
    /// Jev's pick for a question the agent stopped on: which option the person would most likely
    /// choose, from what they asked for. None without Jev or when the call fails.
    pub async fn pick(
        &self,
        q: &crate::decide::Question,
        reply: &str,
        asked: &[String],
    ) -> Option<(usize, f64)> {
        let Judge::Jev(j) = self else { return None };
        match j.pick(q, reply, asked).await {
            Ok(p) => p,
            Err(e) => {
                eprintln!("mimetic: Jev couldn't decide ({e})");
                None
            }
        }
    }
}

impl Jev {
    async fn pick(
        &self,
        q: &crate::decide::Question,
        reply: &str,
        asked: &[String],
    ) -> Result<Option<(usize, f64)>> {
        let mut criteria = Map::new();
        for (i, o) in q.options.iter().enumerate() {
            criteria.insert(format!("option_{}", i + 1), Value::String(o.clone()));
        }
        let body = json!({
            "model": "jev-latest",
            "state": {
                "question": q.text,
                "agent_message": crate::model::clip(reply, 2000),
                "agent_recommends": q.recommended.map(|i| format!("option_{}", i + 1)),
                "what_the_person_asked_for": asked,
            },
            "questions": {
                "pick": {"type": "choice", "instructions": "An AI coding agent stopped to ask the person this question. Using only what the person asked for, which option would they most likely pick?", "criteria": criteria}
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
            bail!("HTTP {status}");
        }
        let a = v.pointer("/answers/pick");
        let i = a
            .and_then(|a| a.get("choice"))
            .and_then(Value::as_str)
            .and_then(|c| c.strip_prefix("option_"))
            .and_then(|n| n.parse::<usize>().ok())
            .filter(|n| (1..=q.options.len()).contains(n));
        let c = a
            .and_then(|a| a.get("confidence"))
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        Ok(i.map(|i| (i - 1, c)))
    }

    async fn judge(&self, ev: &Event, ctx: &str, open: &[&Todo]) -> Result<Judgement> {
        let mut todo_criteria = Map::new();
        for t in open {
            todo_criteria.insert(format!("todo_{}", t.id), Value::String(said(t).into()));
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
                "open_todos": open.iter().map(|t| json!({"id": format!("todo_{}", t.id), "text": said(t), "status": t.status})).collect::<Vec<_>>()
            },
            "questions": {
                "relevant": {"type": "choice", "instructions": "Which open to-do is this event from an AI coding thread about?", "criteria": todo_criteria},
                "proof": {"type": "noul", "instructions": "Does this event show concrete proof that the to-do it is about is complete, such as a passing test run, a diff, or a PR link? An agent only saying it is done is not proof.",
                          "criteria": {"true": "Concrete proof the to-do is complete.", "false": "No concrete proof, or only a claim."}},
                "answer": {"type": "noul", "instructions": "The person may have asked for something handed over in words: ideas, names, options, an answer, an explanation or a plan. Is this event the agent's reply that gives exactly that?",
                           "criteria": {"true": "The reply itself gives what the to-do asks for.", "false": "Not a reply, the to-do asks for work rather than words, or the reply only says the work is done."}},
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
        let answer = a
            .pointer("/answer/noul")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        Ok(Judgement {
            todo,
            proof: if todo.is_some() { proof } else { 0.0 },
            answer: if todo.is_some() { answer } else { 0.0 },
            keep,
        })
    }
}

/// A to-do as Jev reads it: said plainly when Claude has, else your words.
fn said(t: &Todo) -> &str {
    t.plain.as_deref().unwrap_or(&t.text)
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
    "the",
    "and",
    "for",
    "with",
    "that",
    "this",
    "from",
    "into",
    "when",
    "then",
    "have",
    "your",
    "make",
    "sure",
    "keep",
    "add",
    "added",
    "adding",
    "all",
    "are",
    "can",
    "you",
    "use",
    "using",
    "now",
    "also",
    "them",
    "they",
    "just",
    "file",
    "files",
    // vague words that show up everywhere and prove nothing
    "start",
    "work",
    "working",
    "going",
    "get",
    "got",
    "done",
    "really",
    "good",
    "better",
    "more",
    "even",
    "thing",
    "what",
    "think",
    "sense",
    "want",
    "need",
    "let",
    "lets",
    "see",
    "okay",
    "those",
    "these",
    "there",
    "their",
    "here",
    "out",
    "about",
    "over",
    "some",
    "any",
    "each",
    "every",
    "very",
    "much",
    "most",
    "best",
    "new",
    "one",
    "until",
    "way",
    "it",
    "its",
    "project",
    "interesting",
    "able",
    "should",
    "would",
    "could",
    "will",
    "our",
    "my",
    "me",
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
/// Whether a piece of saved evidence still holds up under today's rules. Used once to recheck
/// a ledger built by looser rules. Claims are stored as "claimed: ...", checks as "<cmd> <output>".
pub fn still_proof(todo: &str, note: &str) -> bool {
    let (claim, body) = match note.strip_prefix("claimed: ") {
        Some(b) => (true, b),
        None => (false, note),
    };
    let tw = words(todo).len();
    if tw == 0 || (claim && tw < 2) {
        return false;
    }
    let l = body.to_lowercase();
    if !claim {
        // the saved note is clipped, so only the kind of command can be rechecked
        return is_check(body) || l.contains("/pull/") || l.contains("merged");
    }
    let (hits, frac) = overlap(todo, &words(body));
    hits >= tw.min(2) && frac >= 0.6 && !denies(&l)
}

/// "the install hasn't seen your phone", "I've stopped it": a report that it did NOT happen.
fn denies(l: &str) -> bool {
    [
        "hasn't",
        "haven't",
        "hasnt",
        "havent",
        "didn't",
        "didnt",
        "won't",
        "wont ",
        "not yet",
        "still waiting",
        "i've stopped",
        "couldn't",
        "can't",
        "failed",
        "isn't",
        "is not",
        "did not",
    ]
    .iter()
    .any(|k| l.contains(k))
}

fn is_check(ctx: &str) -> bool {
    // only a command the agent ran counts; a message it sent saying "tests pass" does not
    let (name, input) = ctx.split_once(' ').unwrap_or((ctx, ""));
    let n = name.to_lowercase();
    if !["bash", "shell", "exec", "command", "terminal"]
        .iter()
        .any(|k| n.contains(k))
    {
        return false;
    }
    // what runs, not what it searches for: drop quoted text ("grep 'install|passed'")
    // tool input is often JSON: {"command": "..."} or {"cmd": ["bash", "-lc", "..."]}
    let cmd = match serde_json::from_str::<Value>(input) {
        Ok(Value::Object(m)) => match m.get("command").or_else(|| m.get("cmd")) {
            Some(Value::String(c)) => c.clone(),
            Some(Value::Array(a)) => a
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(" "),
            _ => input.to_string(),
        },
        _ => input.to_string(),
    };
    let mut bare = String::new();
    let mut q: Option<char> = None;
    for c in cmd.to_lowercase().chars() {
        match q {
            Some(o) if c == o => q = None,
            Some(_) => {}
            None if c == '\'' || c == '"' => q = Some(c),
            None => bare.push(c),
        }
    }
    let toks: Vec<&str> = bare
        .split(|c: char| c.is_whitespace() || ";&|()".contains(c))
        .filter(|t| !t.is_empty())
        .map(|t| t.rsplit('/').next().unwrap_or(t))
        .collect();
    const PROGS: &[&str] = &[
        "xcodebuild",
        "pytest",
        "vitest",
        "jest",
        "tsc",
        "eslint",
        "ruff",
        "mypy",
        "playwright",
    ];
    const RUNNERS: &[&str] = &[
        "cargo",
        "npm",
        "pnpm",
        "yarn",
        "bun",
        "npx",
        "swift",
        "go",
        "make",
        "xcrun",
        "gh",
        "uv",
        "deno",
        "gradle",
        "./gradlew",
        "mix",
    ];
    const VERBS: &[&str] = &[
        "test",
        "tests",
        "build",
        "check",
        "lint",
        "typecheck",
        "clippy",
        "devicectl",
        "pr",
        "api",
        "vitest",
        "jest",
        "pytest",
        "e2e",
    ];
    toks.iter().any(|t| PROGS.contains(t))
        || toks
            .windows(2)
            .any(|w| RUNNERS.contains(&w[0]) && (VERBS.contains(&w[1]) || w[1] == "run"))
}

fn heuristic(ev: &Event, ctx: &str, open: &[&Todo]) -> Judgement {
    let text = ev.text();
    let claim = matches!(ev.kind, EventKind::AssistantMessage { .. });
    // an agent's long reply touches many words by chance; what it claims is up front
    let said = if claim {
        text.split_whitespace()
            .take(60)
            .collect::<Vec<_>>()
            .join(" ")
    } else {
        text.clone()
    };
    let ew = words(&format!("{ctx} {said}"));
    let mut best: Option<(i64, f64)> = None;
    for t in open {
        let tw = words(&t.text).len();
        // two words in common at least; a one-word to-do only matches a command's own output
        if tw < 2 && claim {
            continue;
        }
        let need = tw.min(2);
        let (hits, frac) = overlap(&t.text, &ew);
        let frac = if claim && frac < 0.6 { 0.0 } else { frac };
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
        || l.contains("finished `")
        || l.contains("app installed")
        || l.contains("installed on");
    let pr = ctx.to_lowercase().contains("gh ") && (l.contains("/pull/") || l.contains("merged"));
    let proof = match &ev.kind {
        // proof is a check that passed (or a PR), tied to the command that produced it
        EventKind::ToolResult {
            is_error: false, ..
        } if (passed && is_check(ctx)) || pr => 0.9,
        EventKind::ToolResult { .. } => 0.0,
        EventKind::AssistantMessage { .. } if denies(&said.to_lowercase()) => 0.1,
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
        answer: 0.0,
        keep,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Harness, Pointer};

    fn todo(id: i64, text: &str) -> Todo {
        Todo {
            id,
            thread_id: "t".into(),
            text: text.into(),
            status: "open".into(),
            evidence: vec![],
            context: None,
            plain: None,
        }
    }
    fn ev(kind: EventKind) -> Event {
        Event {
            session_id: "t".into(),
            harness: Harness::Claude,
            cwd: None,
            timestamp: None,
            at: Pointer {
                path: "p".into(),
                line: 1,
            },
            kind,
        }
    }

    #[test]
    fn a_message_saying_tests_pass_is_not_a_check() {
        let t = [todo(1, "Install to my phone")];
        let open: Vec<&Todo> = t.iter().collect();
        let e = ev(EventKind::ToolResult {
            output: "sent: Garden progress, all 7 garden tests pass, install to phone next".into(),
            is_error: false,
        });
        let j = heuristic(
            &e,
            "mcp__t3-code__send_to_user {\"message\":\"tests pass\"}",
            &open,
        );
        assert!(j.proof < 0.8, "{j:?}");
        let j = heuristic(
            &e,
            "Bash xcodebuild test -destination phone && install",
            &open,
        );
        assert!(j.proof >= 0.8 && j.todo == Some(1), "{j:?}");
    }

    #[test]
    fn searching_output_for_words_is_not_a_check() {
        assert!(!is_check(
            "Bash tmux capture-pane -p | grep -nE 'install|Install|TEST passed'"
        ));
        assert!(!is_check("Bash python3 - <<'EOF' open('build.swift') EOF"));
        assert!(is_check(
            "Bash cd ~/gg && xcodebuild -scheme G -destination 'id=1' build"
        ));
        assert!(is_check("Bash pnpm test webhook"));
        assert!(is_check("exec_command cargo test -q"));
        assert!(is_check("Bash {\"command\":\"pnpm test webhook handler\"}"));
        assert!(is_check(
            "shell {\"cmd\":[\"bash\",\"-lc\",\"cargo test\"]}"
        ));
    }

    #[test]
    fn vague_or_one_word_todos_are_not_claimed_by_chance() {
        let t = [
            todo(1, "The nails"),
            todo(2, "Start working on a personal project"),
        ];
        let open: Vec<&Todo> = t.iter().collect();
        let e = ev(EventKind::AssistantMessage { text: "Done. Right now plants are just money, and the nails and timber in the project are only decoration.".into() });
        let j = heuristic(&e, "", &open);
        assert_eq!(j.todo, None, "{j:?}");
    }
}
