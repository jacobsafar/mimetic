//! Wires it together: transcript bytes in, ledger updates and verdicts out.
//! Phase 1 is read-only. On Stop it records what it *would* say as you; it never posts.

use crate::extract::Extractor;
use crate::ledger::{Evidence, Ledger};
use crate::model::{Event, EventKind, Harness, Pointer};
use crate::transcript;
use crate::triage::{Judge, Keep};
use anyhow::Result;
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::io::{Read, Seek, SeekFrom};
use std::time::{Duration, Instant};

pub struct Engine {
    pub ledger: Ledger,
    pub extractor: Extractor,
    pub judge: Judge,
    /// Short-lived memory: events that might matter in the next few minutes. Never persisted.
    pub attention: VecDeque<(Instant, String, Pointer)>,
    pub ttl: Duration,
    last_call: HashMap<String, String>,
    pub stats: Stats,
    /// What Mimetic saw lately in each thread and what it decided, for the app's
    /// "What Jev saw" list. In memory only and capped: this is a window, not a record.
    pub seen: HashMap<String, VecDeque<Seen>>,
    /// Events seen per thread since the daemon started.
    pub counts: HashMap<String, u64>,
    /// T3 Code's own titles and sub-agent marks, by Claude session id (refreshed by the daemon).
    pub t3: HashMap<String, crate::t3::T3Thread>,
}

pub const SEEN_CAP: usize = 200;

#[derive(Debug, Clone, serde::Serialize)]
pub struct Seen {
    pub at: Option<String>,
    pub line: u64,
    pub kind: &'static str,
    pub text: String,
    /// forgotten | held | kept | to-dos | proof | claimed | brief | failed
    pub verdict: &'static str,
    pub todo: Option<i64>,
}

#[derive(Debug, Default, Clone, serde::Serialize)]
pub struct Stats {
    pub events: u64,
    pub dropped: u64,
    pub attended: u64,
    pub kept: u64,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Nudge {
    pub thread: String,
    pub remaining: Vec<String>,
    pub draft: String,
}

impl Engine {
    pub fn new(ledger: Ledger, extractor: Extractor, judge: Judge) -> Self {
        // a ledger built by looser rules is rechecked once
        if let Ok((d, r)) = ledger.recheck(matches!(extractor, Extractor::Heuristic))
            && d + r > 0
        {
            eprintln!(
                "mimetic: rechecked the ledger: {d} non-asks removed, {r} to-dos lost weak proof"
            );
        }
        let mut seen: HashMap<String, VecDeque<Seen>> = HashMap::new();
        for (tid, at, line, kind, text, verdict, todo) in ledger.seen().unwrap_or_default() {
            let q = seen.entry(tid).or_default();
            q.push_back(Seen {
                at,
                line,
                kind: intern(&kind),
                text,
                verdict: intern(&verdict),
                todo,
            });
            if q.len() > SEEN_CAP {
                q.pop_front();
            }
        }
        Self {
            ledger,
            extractor,
            judge,
            attention: VecDeque::new(),
            ttl: Duration::from_secs(300),
            last_call: HashMap::new(),
            stats: Stats::default(),
            seen,
            counts: HashMap::new(),
            t3: HashMap::new(),
        }
    }

    /// Read whatever was appended to a transcript since last time and process it.
    pub async fn ingest_file(&mut self, harness: Harness, path: &str) -> Result<usize> {
        // one file reached through a symlinked folder is still one file
        let real = std::fs::canonicalize(path).map(|p| p.to_string_lossy().to_string());
        let path = real.as_deref().unwrap_or(path);
        let (bytes, lines) = self.ledger.offset(path)?;
        let mut f = std::fs::File::open(path)?;
        let len = f.metadata()?.len();
        let (bytes, lines) = if len < bytes { (0, 0) } else { (bytes, lines) }; // file was rewritten
        f.seek(SeekFrom::Start(bytes))?;
        let mut buf = Vec::new();
        f.read_to_end(&mut buf)?;
        // only whole lines; a half-written line waits for the next pass
        let Some(end) = buf.iter().rposition(|&b| b == b'\n') else {
            return Ok(0);
        };
        let chunk = String::from_utf8_lossy(&buf[..=end]).to_string();
        let n_lines = chunk.lines().count() as u64;
        let events = transcript::parse(harness, path, &chunk, lines + 1);
        let n = events.len();
        for ev in &events {
            self.process(ev, Some(path)).await?;
        }
        self.ledger
            .set_offset(path, bytes + end as u64 + 1, lines + n_lines)?;
        Ok(n)
    }

    pub async fn process(&mut self, ev: &Event, transcript: Option<&str>) -> Result<()> {
        self.stats.events += 1;
        let tid = ev.session_id.clone();
        self.ledger.upsert_thread(
            &tid,
            ev.harness.as_str(),
            ev.cwd.as_deref(),
            transcript,
            ev.timestamp.as_deref(),
        )?;
        self.expire();
        let (verdict, todo): (&'static str, Option<i64>) = match &ev.kind {
            EventKind::UserPrompt { text } => {
                self.ledger.set_title(&tid, &title_of(text), "you")?;
                let mut added = 0;
                if let Some(pid) = self.ledger.add_prompt(&tid, text, &ev.at)? {
                    let existing: Vec<String> = self
                        .ledger
                        .todos(&tid)?
                        .into_iter()
                        .map(|t| t.text)
                        .collect();
                    let room = crate::extract::THREAD_CAP.saturating_sub(existing.len());
                    for t in self
                        .extractor
                        .todos(text, &existing)
                        .await?
                        .into_iter()
                        .take(room)
                    {
                        self.ledger.add_todo(&tid, Some(pid), &t)?;
                        added += 1;
                    }
                    self.ledger.set_state(&tid, "working")?;
                }
                self.stats.kept += 1;
                (if added > 0 { "to-dos" } else { "kept" }, None)
            }
            EventKind::Relayed { text } => {
                // another agent's brief: it names the thread but its lines are not your to-dos
                self.ledger
                    .set_title(&tid, &title_of(strip_relay_tag(text)), "agent")?;
                self.stats.dropped += 1;
                ("brief", None)
            }
            EventKind::ToolCall { name, input } => {
                self.last_call.insert(
                    tid.clone(),
                    format!("{name} {}", crate::model::clip(input, 300)),
                );
                self.stats.dropped += 1;
                ("forgotten", None)
            }
            EventKind::Stop { .. } => ("kept", None),
            _ => {
                let ctx = match ev.kind {
                    EventKind::ToolResult { .. } => {
                        self.last_call.get(&tid).cloned().unwrap_or_default()
                    }
                    _ => String::new(),
                };
                let todos = self.ledger.todos(&tid)?;
                let j = self.judge.judge(ev, &ctx, &todos).await;
                let mut verdict = match j.keep {
                    Keep::Drop => {
                        self.stats.dropped += 1;
                        "forgotten"
                    }
                    Keep::Attend => {
                        self.stats.attended += 1;
                        self.attention.push_back((
                            Instant::now(),
                            crate::model::clip(&ev.text(), 200),
                            ev.at.clone(),
                        ));
                        "held"
                    }
                    Keep::Evidence => {
                        self.stats.kept += 1;
                        "kept"
                    }
                };
                if matches!(ev.kind, EventKind::ToolResult { is_error: true, .. }) {
                    verdict = "failed";
                }
                if let (Some(id), true) = (j.todo, j.proof >= 0.5) {
                    let is_result = matches!(
                        ev.kind,
                        EventKind::ToolResult {
                            is_error: false,
                            ..
                        }
                    );
                    let note = crate::model::clip(format!("{} {}", ctx, ev.text()).trim(), 160);
                    let cur = todos
                        .iter()
                        .find(|t| t.id == id)
                        .map(|t| t.status.clone())
                        .unwrap_or_default();
                    if is_result && j.proof >= 0.8 {
                        self.ledger.mark(
                            id,
                            "done",
                            Some(Evidence {
                                note,
                                at: ev.at.clone(),
                            }),
                        )?;
                        verdict = "proof";
                    } else if cur == "open" {
                        // the agent says so; Mimetic waits for proof before checking it off
                        self.ledger.mark(
                            id,
                            "claimed",
                            Some(Evidence {
                                note: format!("claimed: {note}"),
                                at: ev.at.clone(),
                            }),
                        )?;
                        verdict = "claimed";
                    }
                }
                (verdict, j.todo)
            }
        };
        *self.counts.entry(tid.clone()).or_default() += 1;
        let s = Seen {
            at: ev.timestamp.clone(),
            line: ev.at.line,
            kind: crate::triage::kind_name(&ev.kind),
            text: crate::model::clip(&ev.text().replace('\n', " "), 220),
            verdict,
            todo,
        };
        self.ledger.add_seen(
            &tid,
            s.at.as_deref(),
            s.line,
            s.kind,
            &s.text,
            s.verdict,
            s.todo,
            SEEN_CAP,
        )?;
        let q = self.seen.entry(tid).or_default();
        q.push_back(s);
        while q.len() > SEEN_CAP {
            q.pop_front();
        }
        Ok(())
    }

    /// The agent tried to stop. Decide whether the user would push back, and draft what they'd say.
    pub fn on_stop(&mut self, thread: &str) -> Result<Option<Nudge>> {
        let todos = self.ledger.todos(thread)?;
        if todos.is_empty() {
            return Ok(None);
        }
        let remaining: Vec<String> = todos
            .iter()
            .filter(|t| t.status != "done" && t.status != "dropped")
            .map(|t| t.text.clone())
            .collect();
        if remaining.is_empty() {
            self.ledger.set_state(thread, "done")?;
            self.ledger
                .verdict(thread, "all_done", "Every to-do has proof.")?;
            return Ok(None);
        }
        let draft = draft_for(&remaining);
        self.ledger.set_state(thread, "would_nudge")?;
        // say it once; the same nudge again with nothing changed is noise
        let last = self
            .ledger
            .verdicts(thread)?
            .into_iter()
            .rev()
            .find(|v| v.kind == "would_nudge");
        if last.is_some_and(|v| v.detail == draft) {
            return Ok(None);
        }
        self.ledger.verdict(thread, "would_nudge", &draft)?;
        Ok(Some(Nudge {
            thread: thread.to_string(),
            remaining,
            draft,
        }))
    }

    /// Handle a raw hook payload from Claude Code or Codex.
    pub async fn on_hook(&mut self, harness: Harness, payload: &Value) -> Result<Option<Nudge>> {
        let sid = payload
            .get("session_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let event = payload
            .get("hook_event_name")
            .and_then(Value::as_str)
            .unwrap_or("");
        let cwd = payload.get("cwd").and_then(Value::as_str);
        let tp = payload
            .get("transcript_path")
            .and_then(Value::as_str)
            .filter(|p| !p.is_empty());
        let now = chrono::Utc::now().to_rfc3339();
        if !sid.is_empty() {
            self.ledger
                .upsert_thread(&sid, harness.as_str(), cwd, tp, Some(&now))?;
        }
        if let Some(p) = tp
            && std::path::Path::new(p).exists()
        {
            self.ingest_file(harness, p).await?;
        }
        if event == "Stop" && !sid.is_empty() {
            return self.on_stop(&sid);
        }
        Ok(None)
    }

    fn expire(&mut self) {
        while let Some((t, _, _)) = self.attention.front() {
            if t.elapsed() > self.ttl {
                self.attention.pop_front();
            } else {
                break;
            }
        }
    }
}

/// What Mimetic would say as you about the open to-dos. Names at most three, so it reads like a
/// person and not a checklist dump.
pub fn draft_for(remaining: &[String]) -> String {
    // lead with the most specific asks; they're the ones the agent can act on
    let mut remaining = remaining.to_vec();
    remaining.sort_by_key(|t| std::cmp::Reverse(crate::triage::words(t).len().min(4)));
    let list = remaining
        .iter()
        .take(3)
        .map(|t| lower_first(t))
        .collect::<Vec<_>>();
    let more = remaining.len().saturating_sub(3);
    match (list.len(), more) {
        (0, _) => String::new(),
        (1, _) => format!(
            "nice. one thing from my first message isn't done yet: {}. can you finish it?",
            list[0]
        ),
        (n, 0) => format!(
            "nice. {} things from my first message aren't done yet: {}. can you finish those?",
            count_word(n),
            join_and(&list)
        ),
        (_, m) => format!(
            "nice. {} things from my messages aren't done yet, starting with {}, and {} more. can you finish those?",
            count_word(remaining.len()),
            list.join(", "),
            count_word(m)
        ),
    }
}

/// A thread's name: the first line of its first message, cut to a few words.
pub fn title_of(text: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('<'))
        .unwrap_or("");
    let line = line
        .split_inclusive(['.', '!', '?'])
        .next()
        .unwrap_or(line)
        .trim_end_matches(['.', '!']);
    let words: Vec<&str> = line.split_whitespace().collect();
    if words.len() > 9 {
        words[..9].join(" ") + "…"
    } else {
        words.join(" ")
    }
}

/// "[T3 Code: the agent in T3 thread X sent this message, not the user.] Do the art" → "Do the art"
fn strip_relay_tag(text: &str) -> &str {
    let t = text.trim_start();
    if t.starts_with('[')
        && let Some(i) = t.find(']')
    {
        return t[i + 1..].trim_start();
    }
    t
}

fn lower_first(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        // keep acronyms like "PR" intact
        Some(f) if c.clone().next().is_some_and(|n| n.is_lowercase()) => {
            f.to_lowercase().collect::<String>() + c.as_str()
        }
        Some(f) => f.to_string() + c.as_str(),
        None => String::new(),
    }
}

fn join_and(v: &[String]) -> String {
    match v.len() {
        0 => String::new(),
        1 => v[0].clone(),
        2 => format!("{}, and {}", v[0], v[1]),
        _ => format!("{}, and {}", v[..v.len() - 1].join(", "), v[v.len() - 1]),
    }
}

fn count_word(n: usize) -> String {
    [
        "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine",
    ]
    .get(n)
    .map(|s| s.to_string())
    .unwrap_or(n.to_string())
}

/// Kinds and verdicts read back from the ledger, as the static names the engine uses.
fn intern(s: &str) -> &'static str {
    const NAMES: &[&str] = &[
        "user_prompt",
        "relayed",
        "assistant_message",
        "tool_call",
        "tool_result",
        "stop",
        "compact",
        "subagent_start",
        "subagent_stop",
        "forgotten",
        "held",
        "kept",
        "to-dos",
        "proof",
        "claimed",
        "brief",
        "failed",
    ];
    NAMES.iter().find(|n| **n == s).copied().unwrap_or("other")
}
