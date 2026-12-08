//! Wires it together: transcript bytes in, ledger updates and verdicts out.
//! Phase 1 is read-only. On Stop it records what it *would* say as you; it never posts.

use crate::extract::Extractor;
use crate::ledger::{Evidence, Ledger};
use crate::model::{Event, EventKind, Harness, Pointer};
use crate::transcript;
use crate::triage::{Judge, Keep};
use anyhow::Result;
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};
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
    /// sub-agents already read again once (see `catch_up`)
    reread: HashSet<String>,
    /// chats Mimetic just spoke in through T3 Code: their next stop is the agent's answer, the
    /// same as a stop right after the Stop hook spoke
    pub spoke_in_t3: HashSet<String>,
    /// held nudges (by when they were held) already sent or let go
    held_done: HashSet<String>,
    /// the last answer to /api/state per (days, all, brief), with what it was built from (see `state_key`)
    pub state_cache: HashMap<(i64, bool, bool), (StateKey, Instant, Value)>,
    /// bumped whenever T3 Code's titles are reloaded
    pub t3_gen: u64,
    /// what the agent did right after a message of yours, by (transcript, line); kept once the
    /// next message of yours closes it
    replies: HashMap<(String, u64), Vec<Seen>>,
    /// the older lines the judge was last shown per thread, so it can cite them
    shown: HashMap<String, Vec<Seen>>,
    /// a proof pass waiting on the judge, per thread: the claims it asks about and the lines shown
    proving: HashMap<String, Proving>,
    /// the last line the judge saw per thread; it's asked again only about what came after
    pub reviewed: HashMap<String, u64>,
}

/// Lines from before the last review the judge sees again, so new events have context.
const REVIEW_CONTEXT: usize = 20;

/// How much of what the agent did after an older message of yours the judge gets to see.
const REPLY_CAP: usize = 12;
/// The proof pass: at most this many claims per question, this many tool lines from the stretch
/// that led up to each claim, and from the end of each helper's transcript (at most
/// `PROOF_HELPERS` per claim, each shown once per question).
const PROOF_TODOS: usize = 4;
/// How proof the proof pass found is noted, so a later review that can't see it keeps it.
pub const PROOF_MARK: &str = "proof: ";

/// A note the proof pass wrote ("proof: claude: …"), not tool output that happens to start so.
fn is_proof_note(note: &str) -> bool {
    note.strip_prefix(PROOF_MARK)
        .is_some_and(|r| r.starts_with("claude: ") || r.starts_with("codex: "))
}
const PROOF_LINES: usize = 30;
const PROOF_HELPER_LINES: usize = 20;
const PROOF_HELPERS: usize = 3;

/// A tool call or result the proof pass shows the judge.
#[derive(Debug, Clone)]
struct ProofLine {
    path: String,
    line: u64,
    result: bool,
    failed: bool,
    text: String,
}

/// One claim the proof pass asks about.
#[derive(Debug, Clone)]
struct ProofClaim {
    id: i64,
    /// the to-do and the claim it's checked for, so a new claim is checked anew
    key: String,
    text: String,
    said: String,
    path: String,
    /// the lines after `from`, up to the claim at `line`, led up to it
    from: u64,
    line: u64,
}

/// What a proof pass needs from the ledger, gathered under the engine's lock; the transcripts
/// are read without it (`build_proof`).
#[derive(Debug, Clone)]
pub struct ProofJob {
    claims: Vec<ProofClaim>,
    /// each helper of the thread: the id the chat would mention it by, and its transcript
    helpers: Vec<(String, String)>,
}

/// One proof question in flight: per claim, its to-do, its key, and the proof lines (numbered
/// P1.. across the question) shown under it; a cite outside them doesn't count.
#[derive(Debug, Default)]
pub struct Proving {
    todos: Vec<(i64, String, Vec<std::ops::Range<usize>>)>,
    lines: Vec<ProofLine>,
}

pub const SEEN_CAP: usize = 300;

/// What an answer to /api/state depends on: ledger writes, events seen, T3 titles.
pub type StateKey = (u64, u64, u64);

/// Marks a chat Jev has read from the start.
const JEV_READ: &str = "jev_read";

/// How many questions go to Jev at once when reading a stretch of a chat (it allows ~80 a second).
const JEV_AT_ONCE: usize = 24;

async fn ask_jev(
    judge: &Judge,
    i: usize,
    ev: Event,
    ctx: String,
    todos: Vec<crate::ledger::Todo>,
) -> (usize, crate::triage::Judgement) {
    (i, judge.judge(&ev, &ctx, &todos, true).await)
}

/// Events the judge is asked about: what the agent said and what its tools returned.
fn judged(ev: &Event) -> bool {
    matches!(
        ev.kind,
        EventKind::AssistantMessage { .. }
            | EventKind::ToolResult { .. }
            | EventKind::SubagentStart { .. }
            | EventKind::SubagentStop { .. }
            | EventKind::Compact
    )
}

/// The part of your message around a to-do: what led up to it and a little after.
fn around(msg: &str, todo: &str) -> String {
    let lower = msg.to_lowercase();
    let head: String = todo
        .to_lowercase()
        .split_whitespace()
        .take(3)
        .collect::<Vec<_>>()
        .join(" ");
    let chars: Vec<char> = msg.chars().collect();
    let at = lower
        .find(&head)
        .map(|b| lower[..b].chars().count())
        .unwrap_or(0)
        .min(chars.len());
    let from = at.saturating_sub(300);
    let to = (at + todo.chars().count() + 100).min(chars.len());
    let mut s: String = chars[from..to].iter().collect();
    if from > 0 {
        s.insert(0, '…');
    }
    if to < chars.len() {
        s.push('…');
    }
    s
}

/// One line of what happened, as the judge reads it.
/// Read what led up to each claim in a proof job and write the question. Returns the question
/// (None when no claim had anything that led up to it), its plan, and every claim's key.
pub fn build_proof(job: &ProofJob) -> (Option<String>, Proving, Vec<String>) {
    let mut plan = Proving::default();
    let mut p = String::from(PROOF_PROMPT);
    // each helper's lines are shown once per question; later claims point back at them
    let mut helper_lines: HashMap<String, std::ops::Range<usize>> = HashMap::new();
    let mut any = false;
    for (i, c) in job.claims.iter().enumerate() {
        let events = events_in(&c.path, c.from, c.line);
        p.push_str(&format!(
            "\nTO-DO {}: {}\nThe agent said (L{}): {}\nWhat led up to it:\n",
            i + 1,
            c.text,
            c.line,
            c.said
        ));
        let mut shown = Vec::new();
        let start = plan.lines.len();
        for l in tool_lines(&events, PROOF_LINES) {
            push_line(&mut p, &mut plan, l);
        }
        shown.push(start..plan.lines.len());
        // helpers this stretch heard from (a sub-agent's result, a delegated task's report),
        // the most recently heard first
        let heard: Vec<(usize, String)> = events
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                matches!(
                    e.kind,
                    EventKind::Relayed { .. } | EventKind::ToolResult { .. }
                )
            })
            .map(|(k, e)| (k, e.text()))
            .collect();
        let mut by_mention: Vec<(usize, &(String, String))> = job
            .helpers
            .iter()
            .filter(|(_, path)| *path != c.path)
            .filter_map(|h| {
                let last = heard.iter().rev().find(|(_, t)| t.contains(&h.0))?.0;
                Some((last, h))
            })
            .collect();
        by_mention.sort_by_key(|a| std::cmp::Reverse(a.0));
        for (_, (_, path)) in by_mention.into_iter().take(PROOF_HELPERS) {
            if let Some(r) = helper_lines.get(path) {
                if r.is_empty() {
                    continue;
                }
                p.push_str(&format!(
                    "(the helper lines P{}-P{} above, from {})\n",
                    r.start + 1,
                    r.end,
                    file_name(path)
                ));
                shown.push(r.clone());
                continue;
            }
            let start = plan.lines.len();
            for l in tool_lines(&events_in(path, 0, u64::MAX), PROOF_HELPER_LINES) {
                push_line(&mut p, &mut plan, l);
            }
            let r = start..plan.lines.len();
            helper_lines.insert(path.clone(), r.clone());
            shown.push(r);
        }
        if shown.iter().all(|r| r.is_empty()) {
            p.push_str("(no tool calls or results)\n");
        } else {
            any = true;
        }
        plan.todos.push((c.id, c.key.clone(), shown));
    }
    let keys = job.claims.iter().map(|c| c.key.clone()).collect();
    (any.then_some(p), plan, keys)
}

fn push_line(p: &mut String, plan: &mut Proving, l: ProofLine) {
    p.push_str(&format!(
        "P{} {} [{} L{}]: {}\n",
        plan.lines.len() + 1,
        if !l.result {
            "ran"
        } else if l.failed {
            "failed"
        } else {
            "result"
        },
        file_name(&l.path),
        l.line,
        l.text
    ));
    plan.lines.push(l);
}

/// The events on lines `from` < line <= `to` of a transcript.
fn events_in(path: &str, from: u64, to: u64) -> Vec<Event> {
    let Some(harness) = transcript::detect(path) else {
        return vec![];
    };
    let Ok(f) = std::fs::File::open(path) else {
        return vec![];
    };
    let mut out = Vec::new();
    let mut r = std::io::BufReader::new(f);
    let mut buf = Vec::new();
    let mut n = 0u64;
    while n < to {
        buf.clear();
        match std::io::BufRead::read_until(&mut r, b'\n', &mut buf) {
            Ok(0) | Err(_) => break,
            Ok(_) => n += 1,
        }
        if n <= from {
            continue;
        }
        out.extend(transcript::parse(
            harness,
            path,
            &String::from_utf8_lossy(&buf),
            n,
        ));
    }
    out
}

/// The last `n` tool calls and results among `events`, as the proof pass shows them.
fn tool_lines(events: &[Event], n: usize) -> Vec<ProofLine> {
    let all: Vec<ProofLine> = events
        .iter()
        .filter_map(|e| {
            let (result, failed) = match &e.kind {
                EventKind::ToolCall { .. } => (false, false),
                EventKind::ToolResult { is_error, .. } => (true, *is_error),
                _ => return None,
            };
            Some(ProofLine {
                path: e.at.path.clone(),
                line: e.at.line,
                result,
                failed,
                text: crate::model::clip(&e.text().replace('\n', " "), 260),
            })
        })
        .collect();
    all[all.len().saturating_sub(n)..].to_vec()
}

fn file_name(path: &str) -> String {
    std::path::Path::new(path)
        .file_name()
        .map(|f| f.to_string_lossy().to_string())
        .unwrap_or_else(|| path.to_string())
}

fn say(s: &Seen) -> Option<String> {
    let what = match s.kind {
        "user_prompt" => "user said",
        "assistant_message" => "agent said",
        "tool_call" => "ran",
        "tool_result" if s.verdict == "failed" => "failed",
        "tool_result" => "result",
        _ => return None,
    };
    Some(format!(
        "L{} {what}: {}\n",
        s.line,
        crate::model::clip(&s.text, 600)
    ))
}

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
    /// true when you let Mimetic send it: as a T3 Code message, or through the Stop hook
    pub send: bool,
}

/// The first line of everything Mimetic sends into a chat. In a T3 Code chat it arrives as a
/// message (T3 labels it as sent through its tools); elsewhere the agent gets it as Stop hook
/// feedback, shown as a hook note. Either way it isn't from you, so the line says who it's from.
pub const SENT_MARK: &str = "[Mimetic, speaking for you]";

impl Nudge {
    /// The message as the agent gets it.
    pub fn message(&self) -> String {
        format!("{SENT_MARK}\n{}", self.draft)
    }

    /// What the Stop hook prints so Claude Code or Codex keeps going with the nudge as its next
    /// instruction. None when the nudge is only a draft.
    pub fn hook_reply(&self) -> Option<Value> {
        self.send
            .then(|| serde_json::json!({"decision": "block", "reason": self.message()}))
    }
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
            reread: HashSet::new(),
            spoke_in_t3: HashSet::new(),
            held_done: HashSet::new(),
            replies: HashMap::new(),
            state_cache: HashMap::new(),
            t3_gen: 0,
            shown: HashMap::new(),
            proving: HashMap::new(),
            reviewed: HashMap::new(),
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
        let (events, shapes, cwd) = transcript::parse_noting(harness, path, &chunk, lines + 1);
        let n = events.len();
        let judge_dir = crate::judge_cli::workdir();
        // the judge's own sessions, even a stretch of them with nothing else in it
        let judges_own = cwd
            .iter()
            .chain(events.iter().filter_map(|ev| ev.cwd.as_ref()))
            .any(|c| std::path::Path::new(c).starts_with(&judge_dir));
        // the judge's own sessions are not chats to watch
        let events: Vec<&Event> = events
            .iter()
            .filter(|ev| {
                !ev.cwd
                    .as_deref()
                    .is_some_and(|c| std::path::Path::new(c).starts_with(&judge_dir))
            })
            .collect();
        let mut pre: HashMap<usize, crate::triage::Judgement> = HashMap::new();
        let mut asked_until = 0;
        for (i, ev) in events.iter().enumerate() {
            // Jev answers a stretch of events at once (up to the next message, when the to-dos
            // can change), so a long chat takes minutes, not hours
            if matches!(self.judge, Judge::Jev(_)) && i >= asked_until && judged(ev) {
                let (answers, end) = self.prejudge(&events[i..], i).await?;
                pre.extend(answers);
                asked_until = end;
            }
            self.process_judged(ev, Some(path), pre.remove(&i)).await?;
        }
        self.ledger
            .set_offset(path, bytes + end as u64 + 1, lines + n_lines)?;
        // noted once the lines are read for good (a pass that failed reads them again); only a
        // note, so it never stops the reading
        for sh in shapes.iter().filter(|_| !judges_own) {
            match self.ledger.note_shape(&sh.key, path, sh.line, sh.count) {
                Ok(true) => eprintln!(
                    "a transcript line Mimetic doesn't know yet: {} ({path}:{})",
                    sh.key, sh.line
                ),
                Ok(false) => {}
                Err(e) => eprintln!("couldn't note a transcript shape: {e}"),
            }
        }
        Ok(n)
    }

    /// Ask Jev about each event in `events` up to the next message, many at once. Keys are
    /// positions counted from `start`; the second value is where the stretch ends. Only chats
    /// you attached a drop to are sent.
    async fn prejudge(
        &mut self,
        events: &[&Event],
        start: usize,
    ) -> Result<(HashMap<usize, crate::triage::Judgement>, usize)> {
        let mut end = start + events.len();
        let watched = self.watched_all();
        let mut calls = self.last_call.clone();
        let mut todos: HashMap<String, Vec<crate::ledger::Todo>> = HashMap::new();
        let mut asks = Vec::new();
        for (k, ev) in events.iter().enumerate() {
            match &ev.kind {
                EventKind::UserPrompt { .. } | EventKind::Relayed { .. } if k > 0 => {
                    end = start + k;
                    break;
                }
                EventKind::ToolCall { name, input } => {
                    calls.insert(
                        ev.session_id.clone(),
                        format!("{name} {}", crate::model::clip(input, 300)),
                    );
                }
                _ if judged(ev) && watched.contains(&ev.session_id) => {
                    let ctx = match ev.kind {
                        EventKind::ToolResult { .. } => {
                            calls.get(&ev.session_id).cloned().unwrap_or_default()
                        }
                        _ => String::new(),
                    };
                    if !todos.contains_key(&ev.session_id) {
                        let list: Vec<_> = self
                            .ledger
                            .todos(&ev.session_id)?
                            .into_iter()
                            .filter(|t| !t.by_you())
                            .collect();
                        todos.insert(ev.session_id.clone(), list);
                    }
                    asks.push((start + k, *ev, ctx));
                }
                _ => {}
            }
        }
        let mut out = HashMap::new();
        for chunk in asks.chunks(JEV_AT_ONCE) {
            let mut calls = Vec::new();
            for (i, ev, ctx) in chunk {
                let list = todos[&ev.session_id].clone();
                calls.push(ask_jev(&self.judge, *i, (*ev).clone(), ctx.clone(), list));
            }
            out.extend(futures::future::join_all(calls).await);
        }
        Ok((out, end))
    }

    pub async fn process(&mut self, ev: &Event, transcript: Option<&str>) -> Result<()> {
        self.process_judged(ev, transcript, None).await
    }

    /// `pre` is Jev's answer when it was asked ahead of time (see `prejudge`).
    async fn process_judged(
        &mut self,
        ev: &Event,
        transcript: Option<&str>,
        pre: Option<crate::triage::Judgement>,
    ) -> Result<()> {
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
                // you spoke: the next stop answers you, not Mimetic
                self.spoke_in_t3.remove(&tid);
                self.ledger.set_title(&tid, &title_of(text), "you")?;
                let added = self
                    .add_todos(&tid, text, &ev.at, Some(ev.timestamp.clone()))
                    .await?;
                self.stats.kept += 1;
                (if added > 0 { "to-dos" } else { "kept" }, None)
            }
            EventKind::Relayed { text } => {
                // another agent's brief: it names the thread, and what it asks for becomes this
                // thread's to-dos (a sub-agent's job), never yours. In a chat you started, another
                // agent speaking (a session's status, a coordinator's note) asks nothing of it
                let yours = self.ledger.started_by_you(&tid)?;
                self.ledger
                    .set_title(&tid, &title_of(strip_relay_tag(text)), "agent")?;
                let added = if yours {
                    0
                } else {
                    self.add_todos(&tid, strip_relay_tag(text), &ev.at, None)
                        .await?
                };
                self.stats.dropped += 1;
                (if added > 0 { "to-dos" } else { "brief" }, None)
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
                // what you marked by hand stays as you left it
                let todos: Vec<_> = self
                    .ledger
                    .todos(&tid)?
                    .into_iter()
                    .filter(|t| !t.by_you())
                    .collect();
                let j = match pre {
                    Some(j) => j,
                    None => {
                        let remote = matches!(self.judge, Judge::Jev(_))
                            && self.watched_all().contains(&tid);
                        self.judge.judge(ev, &ctx, &todos, remote).await
                    }
                };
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
                let answered =
                    matches!(ev.kind, EventKind::AssistantMessage { .. }) && j.answer >= 0.8;
                if let (Some(id), true) = (j.todo, answered) {
                    // you asked for words (ideas, names, an answer) and this reply gives them
                    self.ledger.mark(
                        id,
                        "done",
                        Some(Evidence {
                            note: format!(
                                "answered: {}",
                                crate::model::clip(ev.text().trim(), 160)
                            ),
                            at: ev.at.clone(),
                        }),
                    )?;
                    verdict = "proof";
                } else if let (Some(id), true) = (j.todo, j.proof >= 0.5) {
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
        self.on_stop_sending(thread, false)
    }

    /// The same, for a chat Mimetic may speak in (`sending`): what counts as already said is the
    /// last nudge it sent there, not a draft from before you turned sending on.
    pub fn on_stop_sending(&mut self, thread: &str, sending: bool) -> Result<Option<Nudge>> {
        match self.stop_list(thread, sending)? {
            StopList::Nudge(n) => Ok(Some(n)),
            StopList::Quiet => Ok(None),
            StopList::Yours(q) => self.wait_for_you(thread, &q),
        }
    }

    /// `on_stop_sending`, saying what the stop comes to without acting on a hand-over to you.
    fn stop_list(&mut self, thread: &str, sending: bool) -> Result<StopList> {
        let todos = self.ledger.todos(thread)?;
        if todos.is_empty() {
            return Ok(StopList::Quiet);
        }
        let open: Vec<crate::ledger::Todo> = todos
            .iter()
            .filter(|t| t.status != "done" && t.status != "dropped")
            .cloned()
            .collect();
        if open.is_empty() {
            self.ledger.set_state(thread, "done")?;
            self.ledger
                .verdict(thread, "all_done", "Every to-do has proof.")?;
            return Ok(StopList::Quiet);
        }
        self.ledger.set_state(thread, "would_nudge")?;
        // each ask is said once: the agent's answer is in the chat for you to read, and asking
        // again (because its proof sits in a file or another thread Mimetic can't see) only
        // makes it repeat itself. A new to-do is said
        let said = if sending { "nudged" } else { "would_nudge" };
        let verdicts = self.ledger.verdicts(thread)?;
        let asked: std::collections::HashSet<&str> = verdicts
            .iter()
            .filter(|v| v.kind == said)
            .flat_map(|v| ask_lines(&v.detail))
            .collect();
        // the agent said it needs something from you first: that's yours to give, not its to do
        let (waits, open): (Vec<_>, Vec<_>) = open.into_iter().partition(is_waiting);
        if open.is_empty() {
            let line = waits
                .iter()
                .find_map(|t| t.evidence.last())
                .map(|e| waiting_line(&e.note))
                .unwrap_or_default();
            let q = crate::decide::Question {
                text: line,
                options: Vec::new(),
                recommended: None,
            };
            return Ok(StopList::Yours(q));
        }
        let open: Vec<crate::ledger::Todo> = open
            .into_iter()
            .filter(|t| !ask_names(t).iter().any(|a| asked.contains(a.as_str())))
            .collect();
        if open.is_empty() {
            return Ok(StopList::Quiet);
        }
        // a new ask waits until the last nudge is minutes old, unless you spoke since
        if let Some(v) = verdicts.iter().rev().find(|v| v.kind == said) {
            let spoke = self.ledger.you_spoke_since(thread, &v.at)?;
            let recent = minutes_since(&v.at).is_none_or(|m| m < REPEAT_AFTER_MIN);
            if !spoke && recent {
                return Ok(StopList::Quiet);
            }
        }
        let remaining: Vec<String> = open.iter().map(|t| t.text.clone()).collect();
        let draft = draft_for(&open);
        self.ledger.verdict(thread, "would_nudge", &draft)?;
        Ok(StopList::Nudge(Nudge {
            thread: thread.to_string(),
            remaining,
            draft,
            send: false,
        }))
    }

    /// The asks in a message become the thread's to-dos (once per message). Returns how many.
    /// `yours` is Some(transcript time) for a message you typed, None for another agent's brief.
    async fn add_todos(
        &mut self,
        tid: &str,
        text: &str,
        at: &Pointer,
        yours: Option<Option<String>>,
    ) -> Result<usize> {
        let mut added = 0;
        if let Some(pid) = self.ledger.add_prompt(tid, text, at)? {
            // a message without a time (older Codex lines) can't say it came after a nudge
            if let Some(Some(ts)) = yours {
                self.ledger.set_prompt_at(pid, &ts)?;
            }
            let existing: Vec<String> = self
                .ledger
                .todos(tid)?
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
                self.ledger.add_todo(tid, Some(pid), &t)?;
                added += 1;
            }
            self.ledger.set_state(tid, "working")?;
        }
        Ok(added)
    }

    /// Sub-agents a thread started: Claude Code's own ("<id>/agent-…") and T3 Code's.
    pub fn children(&self, id: &str) -> Vec<String> {
        // only the ids: loading every thread's to-dos here made the dashboard quadratic
        let mut out: Vec<String> = self.ledger.ids_under(id).unwrap_or_default();
        if let Some(me) = self.t3.get(id) {
            out.extend(
                self.t3
                    .iter()
                    .filter(|(_, t)| {
                        t.subagent && t.parent.as_deref() == Some(me.thread_id.as_str())
                    })
                    .map(|(sid, _)| sid.clone()),
            );
        }
        out.sort();
        out.dedup();
        out
    }

    /// Whether the thread is waiting on work it started: background work or a watched pull
    /// request (`pending_work`), or a sub-agent that's still working: its transcript ends mid-turn
    /// and, for a Claude Code helper, it hasn't since reported back to this thread as finished or
    /// killed. One whose state can't be read, or that's been quiet for half an hour, isn't.
    pub fn helpers_busy(&self, id: &str) -> bool {
        let own = self.ledger.transcript_of(id).ok().flatten();
        // a command or helper it sent to the background, or a pull request T3 Code watches for
        // it: each wakes it again when done, and that stop is when the list is checked
        if let Some((p, h)) = &own
            && h == "claude"
            && !crate::transcript::claude::pending_work(p).is_empty()
        {
            return true;
        }
        let parent = own.map(|(p, _)| p);
        self.children(id).iter().any(|c| {
            let Ok(Some((Some(last), harness))) = self.ledger.last_event_of(c) else {
                return false;
            };
            if minutes_since(&last).is_none_or(|m| m >= 30) {
                return false;
            }
            let Some((path, _)) = self.ledger.transcript_of(c).ok().flatten() else {
                return false;
            };
            let mid = match harness.as_str() {
                "claude" => crate::transcript::claude::mid_turn(&path),
                "codex" => crate::transcript::codex::mid_turn(&path),
                _ => None,
            };
            if mid != Some(true) {
                // a task T3 Code delegated finished minutes ago, but its report hasn't reached
                // this chat yet: T3 hands it over a little after, and the agent picks it up then
                return self.t3.get(c).filter(|t| t.subagent).is_some_and(|t| {
                    mid == Some(false)
                        && minutes_since(&last).is_some_and(|m| m < REPORT_WAIT_MIN)
                        && parent.as_deref().is_some_and(|p| {
                            !crate::transcript::claude::delegate_reported(p, &t.thread_id)
                                .is_some_and(|at| after(&at, &last))
                        })
                });
            }
            // killed, or failed on an error: its transcript stops mid-turn, but it told the
            // parent it's over
            let reported = c
                .rsplit_once("/agent-")
                .zip(parent.as_deref())
                .and_then(|((_, task), p)| crate::transcript::claude::last_report(p, task));
            !reported.is_some_and(|(status, at)| status != "running" && after(&at, &last))
        })
    }

    /// The thread that started this one, if it's a sub-agent.
    pub fn parent_of(&self, id: &str) -> Option<String> {
        if let Some((p, _)) = id.split_once('/') {
            return Some(p.to_string());
        }
        let parent = self.t3.get(id).filter(|t| t.subagent)?.parent.clone()?;
        self.t3
            .iter()
            .find(|(_, t)| t.thread_id == parent)
            .map(|(sid, _)| sid.clone())
    }

    /// What the dashboard's state was built from; the same key means the same answer.
    pub fn state_key(&self) -> StateKey {
        (self.ledger.changes(), self.stats.events, self.t3_gen)
    }

    /// The chats you attached a drop to, plus every sub-agent they started.
    pub fn watched_all(&self) -> std::collections::HashSet<String> {
        let mut w = self.ledger.watched().unwrap_or_default();
        let kids: Vec<String> = w.iter().flat_map(|id| self.children(id)).collect();
        w.extend(kids);
        w
    }

    /// Sub-agents of your chats whose brief was read before briefs became to-dos (or before the
    /// chat was watched) get their transcript read again once, so what they were asked shows up.
    pub async fn catch_up(&mut self) -> Result<usize> {
        let mut n = self.jev_catch_up().await?;
        for id in self.watched_all() {
            if self.parent_of(&id).is_none() || !self.reread.insert(id.clone()) {
                continue;
            }
            if !self.ledger.prompts(&id)?.is_empty() {
                continue;
            }
            let Some((path, h)) = self.ledger.transcript_of(&id)? else {
                continue;
            };
            let Some(h) = Harness::parse(&h) else {
                continue;
            };
            self.ledger.reread(&id, &path)?;
            self.seen.remove(&id);
            if self.ingest_file(h, &path).await.is_ok() {
                n += 1;
            }
        }
        Ok(n)
    }

    /// With Jev on, each chat you watch (and its sub-agents) is read once more from the start so
    /// Jev sees everything that happened before, not only what comes next.
    async fn jev_catch_up(&mut self) -> Result<usize> {
        if !matches!(self.judge, Judge::Jev(_)) {
            return Ok(0);
        }
        let mut n = 0;
        for id in self.watched_all() {
            if self
                .ledger
                .verdicts(&id)?
                .iter()
                .any(|v| v.kind == JEV_READ)
            {
                continue;
            }
            let Some((path, h)) = self.ledger.transcript_of(&id)? else {
                continue;
            };
            let Some(h) = Harness::parse(&h) else {
                continue;
            };
            self.ledger.reread(&id, &path)?;
            self.seen.remove(&id);
            self.reread.insert(id.clone());
            let events = self.ingest_file(h, &path).await?;
            self.ledger
                .verdict(&id, JEV_READ, &format!("jev read {events} events"))?;
            n += 1;
        }
        Ok(n)
    }

    /// What the AI judge is asked about a sub-agent's brief, once: which of it is work to deliver.
    /// None when the thread isn't a sub-agent, has no brief, or its brief was already read.
    pub fn brief_prompt(&self, thread: &str) -> Result<Option<String>> {
        if self.parent_of(thread).is_none()
            || self
                .ledger
                .verdicts(thread)?
                .iter()
                .any(|v| v.kind == BRIEF_READ)
        {
            return Ok(None);
        }
        let briefs = self.ledger.prompts(thread)?;
        if briefs.is_empty() {
            return Ok(None);
        }
        let mut p = String::from(BRIEF_PROMPT);
        p.push_str("\nCURRENT LIST\n");
        for t in self.ledger.todos(thread)? {
            p.push_str(&format!("- {}\n", t.text));
        }
        p.push_str("\nBRIEF\n");
        let text = briefs
            .iter()
            .map(|b| strip_relay_tag(b))
            .collect::<Vec<_>>()
            .join("\n\n---\n\n");
        p.push_str(&text.chars().take(16_000).collect::<String>());
        Ok(Some(p))
    }

    /// The judge's list of deliverables becomes the sub-agent's to-dos. Items already on the list
    /// keep their status and proof; what you set by hand stays. Returns how many changed.
    pub fn apply_brief(&mut self, thread: &str, answer: &str, judge: &str) -> Result<usize> {
        let Some(items) = crate::judge_cli::json_array(answer) else {
            anyhow::bail!(
                "the judge didn't answer in JSON: {}",
                crate::model::clip(answer.trim(), 200)
            );
        };
        let wanted: Vec<String> = items
            .iter()
            .filter_map(Value::as_str)
            .map(|t| t.trim().trim_end_matches('.').to_string())
            .filter(|t| t.chars().count() >= 4)
            .take(crate::extract::THREAD_CAP)
            .collect();
        let todos = self.ledger.todos(thread)?;
        let mut changed = 0;
        for t in &todos {
            let keep = t.by_you() || wanted.iter().any(|w| w.eq_ignore_ascii_case(&t.text));
            if !keep && t.status != "dropped" {
                self.ledger.set_todo(t.id, "dropped", &[])?;
                changed += 1;
            }
        }
        for w in &wanted {
            if !todos.iter().any(|t| t.text.eq_ignore_ascii_case(w)) {
                self.ledger.add_todo(thread, None, w)?;
                changed += 1;
            }
        }
        self.ledger.verdict(
            thread,
            BRIEF_READ,
            &format!("{judge} kept {} deliverables from the brief", wanted.len()),
        )?;
        Ok(changed)
    }

    /// What the AI judge is asked about a thread: its to-dos and what happened lately, plus what
    /// the agent did right after each older to-do was asked, so work done long ago can still be seen.
    /// None when there is nothing to judge.
    pub fn review_prompt(&mut self, thread: &str) -> Result<Option<(String, Vec<i64>)>> {
        let todos: Vec<_> = self
            .ledger
            .todos(thread)?
            .into_iter()
            .filter(|t| t.status != "dropped")
            .collect();
        let Some(seen) = self.seen.get(thread).filter(|_| !todos.is_empty()) else {
            return Ok(None);
        };
        let first = seen.iter().map(|s| s.line).min().unwrap_or(0);
        // to-dos asked before the lines shown, still to settle
        let asked = self.ledger.asked_at(thread)?;
        let older: Vec<&(i64, String, u64, String)> = asked
            .iter()
            .filter(|(id, _, line, _)| {
                *line < first
                    && todos
                        .iter()
                        .any(|t| t.id == *id && t.status != "done" && !t.by_you())
            })
            .collect();
        let mut after: HashMap<i64, Vec<Seen>> = HashMap::new();
        for (id, path, line, _) in older {
            after.insert(*id, self.reply_after(path, *line));
        }
        let here = self.ledger.transcript(thread)?;
        let seen = &self.seen[thread];
        let mut p = String::from(REVIEW_PROMPT);
        p.push_str("\nTO-DOS\n");
        for (i, t) in todos.iter().enumerate() {
            let ev = if t.by_you() {
                " (the person set this by hand; keep it)".to_string()
            } else {
                t.evidence
                    .last()
                    .map(|e| {
                        // proof in a helper's transcript isn't a line of this chat
                        let place = if here.as_deref().is_some_and(|h| h != e.at.path) {
                            format!("{} L{}", file_name(&e.at.path), e.at.line)
                        } else {
                            format!("L{}", e.at.line)
                        };
                        format!(
                            " (guessed from {place}: {})",
                            crate::model::clip(&e.note, 100)
                        )
                    })
                    .unwrap_or_default()
            };
            let status = if is_waiting(t) { "waiting" } else { &t.status };
            p.push_str(&format!("{}. [{status}] {}{}\n", i + 1, t.text, ev));
            // once per to-do: the words around it, so it can be said to stand on its own
            if t.plain.is_none()
                && let Some((.., msg)) = asked.iter().find(|a| a.0 == t.id)
            {
                p.push_str(&format!(
                    "   (the person's message: \"{}\")\n",
                    around(msg, &t.text).replace('\n', " ")
                ));
            }
        }
        let mut shown = Vec::new();
        if after.values().any(|v| !v.is_empty()) {
            p.push_str("\nRIGHT AFTER OLDER TO-DOS WERE ASKED (what the agent did next)\n");
            for (i, t) in todos.iter().enumerate() {
                let Some(lines) = after.get(&t.id).filter(|v| !v.is_empty()) else {
                    continue;
                };
                p.push_str(&format!("after to-do {}:\n", i + 1));
                for s in lines {
                    if let Some(l) = say(s) {
                        p.push_str(&l);
                    }
                }
                shown.extend(lines.iter().cloned());
            }
        }
        // only what's new since the judge last looked, with a little before it for context
        let from = match self.reviewed.get(thread) {
            Some(r) => seen
                .iter()
                .position(|s| s.line > *r)
                .unwrap_or(seen.len())
                .saturating_sub(REVIEW_CONTEXT),
            None => 0,
        };
        p.push_str("\nWHAT HAPPENED LATELY (oldest first; earlier lines are not shown)\n");
        for s in seen.iter().skip(from) {
            if let Some(l) = say(s) {
                p.push_str(&l);
            }
        }
        if let Some(last) = seen.back() {
            self.reviewed.insert(thread.to_string(), last.line);
        }
        self.shown.insert(thread.to_string(), shown);
        Ok(Some((p, todos.iter().map(|t| t.id).collect())))
    }

    /// The proof pass. A to-do the agent said is done stays "claimed" when the judge saw no
    /// result for it, but the proof is often just out of view: tool runs before the lines the
    /// judge was shown, or work a helper did in its own transcript. This asks about each claim
    /// once, showing the tool calls and results that led up to it (from the to-do's message to
    /// the claim, plus the end of each helper's transcript the chat heard from). None when no
    /// claim is left to check, or a pass for this thread is already under way.
    pub fn proof_job(&mut self, thread: &str) -> Result<Option<ProofJob>> {
        if self.proving.contains_key(thread) {
            return Ok(None);
        }
        let checked: HashSet<String> = self
            .ledger
            .verdicts(thread)?
            .into_iter()
            .filter(|v| v.kind == "proof_checked")
            .map(|v| v.detail)
            .collect();
        let asked = self.ledger.asked_at(thread)?;
        let claims: Vec<ProofClaim> = self
            .ledger
            .todos(thread)?
            .into_iter()
            .filter(|t| t.status == "claimed" && !t.by_you())
            .filter_map(|t| {
                let e = t.evidence.last()?;
                let at = e.at.clone();
                let key = format!("{}:{}:{}", t.id, at.path, at.line);
                if checked.contains(&key) || at.line == 0 {
                    return None;
                }
                // from the to-do's own message when the claim is in that transcript; a
                // helper's transcript from its start
                let from = asked
                    .iter()
                    .find(|a| a.0 == t.id && a.1 == at.path && a.2 < at.line)
                    .map(|a| a.2)
                    .unwrap_or(0);
                Some(ProofClaim {
                    id: t.id,
                    key,
                    text: t.plain.clone().unwrap_or(t.text.clone()),
                    said: crate::model::clip(e.note.trim_start_matches("claimed: "), 240)
                        .replace('\n', " "),
                    path: at.path,
                    from,
                    line: at.line,
                })
            })
            .take(PROOF_TODOS)
            .collect();
        if claims.is_empty() {
            return Ok(None);
        }
        let mut helpers = Vec::new();
        for c in self.children(thread) {
            let token = match self.t3.get(&c) {
                Some(t3) => t3.thread_id.clone(),
                None => match c.rsplit_once("/agent-") {
                    Some((_, a)) => a.to_string(),
                    None => continue,
                },
            };
            if token.len() < 6 {
                continue;
            }
            if let Some(path) = self.ledger.transcript(&c)? {
                helpers.push((token, path));
            }
        }
        // in flight from here: another review won't start a second pass for this thread
        self.proving.insert(thread.to_string(), Proving::default());
        Ok(Some(ProofJob { claims, helpers }))
    }

    /// The proof question built (`build_proof`): kept to apply the answer to, or, when nothing
    /// led up to any claim, those claims are settled as claims without asking. Returns the
    /// question to ask, if any.
    pub fn start_proof(
        &mut self,
        thread: &str,
        built: (Option<String>, Proving, Vec<String>),
    ) -> Result<Option<String>> {
        let (prompt, plan, keys) = built;
        let Some(prompt) = prompt else {
            self.proving.remove(thread);
            for key in &keys {
                self.ledger.verdict(thread, "proof_checked", key)?;
            }
            return Ok(None);
        };
        self.proving.insert(thread.to_string(), plan);
        Ok(Some(prompt))
    }

    /// `proof_job`, `build_proof` and `start_proof` in one go, holding the engine (for tests and
    /// tools; the daemon reads the transcripts without holding it).
    pub fn proof_prompt(&mut self, thread: &str) -> Result<Option<String>> {
        let Some(job) = self.proof_job(thread)? else {
            return Ok(None);
        };
        let built = build_proof(&job);
        self.start_proof(thread, built)
    }

    /// Apply the judge's answer to the proof pass. A claim backed by a result shown under it,
    /// that didn't fail, is done, with that result as its proof. Every claim asked about is
    /// checked, so it isn't asked again until the agent claims it anew. Returns how many to-dos
    /// changed.
    pub fn apply_proof(&mut self, thread: &str, answer: &str, judge: &str) -> Result<usize> {
        let Some(plan) = self.proving.remove(thread) else {
            return Ok(0);
        };
        let items = crate::judge_cli::json_array(answer);
        let todos = self.ledger.todos(thread)?;
        let mut changed = 0;
        for it in items.iter().flatten() {
            let Some(n) = it.get("id").and_then(Value::as_u64).filter(|n| *n >= 1) else {
                continue;
            };
            let Some((id, key, shown)) = plan.todos.get(n as usize - 1) else {
                continue;
            };
            if it.get("status").and_then(Value::as_str) != Some("done") {
                continue;
            }
            // a proof line shown under this to-do, a result, and not a failed one
            let Some(l) = it
                .get("proof")
                .and_then(|v| {
                    v.as_u64()
                        .or_else(|| v.as_str()?.trim_start_matches(['P', 'p']).parse().ok())
                })
                .and_then(|k| (k as usize).checked_sub(1))
                .filter(|k| shown.iter().any(|r| r.contains(k)))
                .and_then(|k| plan.lines.get(k))
                .filter(|l| l.result && !l.failed)
            else {
                continue;
            };
            // still the claim it was asked about (not marked by you, nor claimed anew since)
            if !todos.iter().any(|t| {
                t.id == *id
                    && t.status == "claimed"
                    && !t.by_you()
                    && t.evidence
                        .last()
                        .is_some_and(|e| format!("{}:{}:{}", t.id, e.at.path, e.at.line) == *key)
            }) {
                continue;
            }
            let why = it.get("why").and_then(Value::as_str).unwrap_or("").trim();
            let ev = vec![Evidence {
                note: format!(
                    "{PROOF_MARK}{judge}: {why} ({} L{}: {})",
                    file_name(&l.path),
                    l.line,
                    crate::model::clip(&l.text, 120)
                ),
                at: Pointer {
                    path: l.path.clone(),
                    line: l.line,
                },
            }];
            self.ledger.set_todo(*id, "done", &ev)?;
            changed += 1;
        }
        // asked once; an answer that wasn't JSON leaves them for the next look
        if items.is_some() {
            for (_, key, _) in &plan.todos {
                self.ledger.verdict(thread, "proof_checked", key)?;
            }
        }
        Ok(changed)
    }

    /// The judge couldn't answer the proof question: ask again on the next look.
    pub fn proof_failed(&mut self, thread: &str) {
        self.proving.remove(thread);
    }

    /// What the agent did right after the message of yours at `line`, up to your next message.
    /// A finished stretch is kept; the file is read again only for one still going.
    fn reply_after(&mut self, path: &str, line: u64) -> Vec<Seen> {
        let key = (path.to_string(), line);
        if let Some(v) = self.replies.get(&key) {
            return v.clone();
        }
        let Some(harness) = transcript::detect(path) else {
            return vec![];
        };
        let real = std::fs::canonicalize(path)
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or(path.to_string());
        let Ok(f) = std::fs::File::open(&real) else {
            return vec![];
        };
        let mut out = Vec::new();
        let mut closed = false;
        let mut buf = Vec::new();
        let mut r = std::io::BufReader::new(f);
        let mut n = 0u64;
        while !closed && out.len() < REPLY_CAP {
            buf.clear();
            match std::io::BufRead::read_until(&mut r, b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => n += 1,
            }
            if n <= line {
                continue;
            }
            let raw = String::from_utf8_lossy(&buf);
            // a message you queued while it worked lands mid-stretch; only a turn of yours ends it
            let queued = raw.contains("\"queued_command\"");
            for ev in transcript::parse(harness, path, &raw, n) {
                if matches!(ev.kind, EventKind::UserPrompt { .. }) && !queued {
                    closed = true;
                    break;
                }
                let kind = crate::triage::kind_name(&ev.kind);
                let failed = matches!(ev.kind, EventKind::ToolResult { is_error: true, .. });
                // the agent's own words can be the answer you asked for: keep more of them
                let room = if kind == "assistant_message" {
                    600
                } else {
                    220
                };
                out.push(Seen {
                    at: ev.timestamp.clone(),
                    line: ev.at.line,
                    kind,
                    text: crate::model::clip(&ev.text().replace('\n', " "), room),
                    verdict: if failed { "failed" } else { "kept" },
                    todo: None,
                });
                if out.len() >= REPLY_CAP {
                    closed = true;
                    break;
                }
            }
        }
        if closed {
            self.replies.insert(key, out.clone());
        }
        out
    }

    /// Apply the judge's answer. Returns how many to-dos changed.
    pub fn apply_review(
        &mut self,
        thread: &str,
        ids: &[i64],
        answer: &str,
        judge: &str,
    ) -> Result<usize> {
        let Some(items) = crate::judge_cli::json_array(answer) else {
            anyhow::bail!(
                "the judge didn't answer in JSON: {}",
                crate::model::clip(answer.trim(), 200)
            );
        };
        let path = self.ledger.transcript(thread)?.unwrap_or_default();
        let todos = self.ledger.todos(thread)?;
        let recent: HashMap<u64, &Seen> = self
            .seen
            .get(thread)
            .map(|q| q.iter().map(|s| (s.line, s)).collect())
            .unwrap_or_default();
        // the first line of the recent stretch; anything older the judge saw only if shown after a to-do
        let first = recent.keys().min().copied().unwrap_or(0);
        let mut lines = recent;
        for s in self.shown.get(thread).into_iter().flatten() {
            lines.entry(s.line).or_insert(s);
        }
        let claimed_before = |t: &crate::ledger::Todo| {
            t.status == "claimed"
                && t.evidence
                    .iter()
                    .any(|e| e.at.line > 0 && e.at.line < first)
        };
        let mut changed = 0;
        for it in items {
            let Some(n) = it.get("id").and_then(Value::as_u64).filter(|n| *n >= 1) else {
                continue;
            };
            let Some(&id) = ids.get(n as usize - 1) else {
                continue;
            };
            // the to-do said on its own, kept once; your own words stay as they were
            if let Some(plain) = it
                .get("plain")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|p| !p.is_empty() && p.chars().count() <= 160)
                && todos.iter().any(|t| t.id == id && t.plain.is_none())
            {
                self.ledger.set_plain(id, plain)?;
                changed += 1;
            }
            let Some(t) = todos.iter().find(|t| t.id == id && !t.by_you()) else {
                continue;
            };
            let why = it.get("why").and_then(Value::as_str).unwrap_or("").trim();
            let line = it.get("line").and_then(Value::as_u64);
            let cited = line.and_then(|l| lines.get(&l));
            let mut said = it.get("status").and_then(Value::as_str).unwrap_or("");
            // proof the proof pass found (in a helper's transcript, or a run long before) stands,
            // even if it found it while this question was out; only a failed run, or a line
            // saying it didn't happen, cited against it undoes it
            if t.status == "done"
                && t.evidence.last().is_some_and(|e| is_proof_note(&e.note))
                && said != "not_a_todo"
                && !(said == "open" && cited.is_some())
                && !cited.is_some_and(|s| s.kind == "tool_result" && s.verdict == "failed")
            {
                continue;
            }
            let answered = said == "answered";
            // it can't go on until you give it something: asking it again won't move it
            let waiting = said == "waiting" && cited.is_some_and(|s| s.kind == "assistant_message");
            if said == "waiting" && !waiting {
                // still waiting, on a line no longer shown: the note stands
                if cited.is_none() && is_waiting(t) {
                    continue;
                }
                // no line where the agent said so: it's an open to-do like any other
                said = "open";
            }
            let status = match said {
                "not_a_todo" => "dropped",
                "waiting" => "open",
                // you asked for something the agent hands over in words (ideas, names, an answer):
                // its reply giving it is the work
                "answered" if cited.is_some_and(|s| s.kind == "assistant_message") => "done",
                // done needs a cited result Mimetic itself saw; otherwise it's only a claim
                "done"
                    if cited.is_some_and(|s| s.kind == "tool_result" && s.verdict != "failed") =>
                {
                    "done"
                }
                "done" | "answered" | "claimed" if cited.is_some() => "claimed",
                // proof from before the lines shown: keep what was proven, not what was only claimed
                "done" | "answered" if t.status == "done" => "done",
                // a claim from before the lines shown stays a claim: the judge can't see it, and
                // nothing it cites says otherwise
                "done" | "answered" | "claimed" | "open"
                    if cited.is_none() && claimed_before(t) =>
                {
                    "claimed"
                }
                "done" | "answered" | "claimed" => "open",
                // proof from a line the judge wasn't shown (Jev saw it as it happened) stands unless
                // the judge cites something against it
                "open"
                    if cited.is_none()
                        && t.status == "done"
                        && t.evidence.iter().any(|e| {
                            e.at.line > 0 && (e.at.path != path || !lines.contains_key(&e.at.line))
                        }) =>
                {
                    "done"
                }
                "open" => "open",
                _ => continue,
            };
            let ev: Vec<Evidence> = match (status, cited) {
                ("done" | "claimed", Some(s)) => vec![Evidence {
                    note: format!(
                        "{}{judge}: {why} (L{}: {})",
                        match status {
                            "claimed" => "claimed: ",
                            _ if answered => "answered: ",
                            _ => "",
                        },
                        s.line,
                        crate::model::clip(&s.text, 120)
                    ),
                    at: Pointer {
                        path: path.clone(),
                        line: s.line,
                    },
                }],
                ("done" | "claimed", None) => t.evidence.clone(),
                ("open", Some(s)) if waiting => vec![Evidence {
                    note: format!(
                        "{WAITING_MARK}{judge}: {why} (L{}: {})",
                        s.line,
                        crate::model::clip(&s.text, 120)
                    ),
                    at: Pointer {
                        path: path.clone(),
                        line: s.line,
                    },
                }],
                _ => vec![],
            };
            if status != t.status || ev != t.evidence {
                self.ledger.set_todo(id, status, &ev)?;
                changed += 1;
            }
        }
        self.ledger.verdict(
            thread,
            "reviewed",
            &format!("{judge} checked the to-dos; {changed} changed"),
        )?;
        Ok(changed)
    }

    /// Read what a hook points at (the thread and its transcript) without acting on it.
    pub async fn read_hook(&mut self, harness: Harness, payload: &Value) -> Result<()> {
        let sid = payload
            .get("session_id")
            .and_then(Value::as_str)
            .unwrap_or("");
        let cwd = payload.get("cwd").and_then(Value::as_str);
        let tp = payload
            .get("transcript_path")
            .and_then(Value::as_str)
            .filter(|p| !p.is_empty());
        if !sid.is_empty() {
            let now = chrono::Utc::now().to_rfc3339();
            self.ledger
                .upsert_thread(sid, harness.as_str(), cwd, tp, Some(&now))?;
        }
        if let Some(p) = tp
            && std::path::Path::new(p).exists()
        {
            self.ingest_file(harness, p).await?;
        }
        Ok(())
    }

    /// At a stop: the watched chat and its sub-agents that have open to-dos and something new
    /// since the judge last looked. Empty means the judge isn't asked at all.
    pub fn due_for_review(&self, sid: &str) -> Vec<String> {
        if !self.ledger.watched().unwrap_or_default().contains(sid) {
            return vec![];
        }
        let mut ids = vec![sid.to_string()];
        ids.extend(self.children(sid));
        ids.into_iter()
            .filter(|id| {
                let Some(last) = self.seen.get(id).and_then(|q| q.back()).map(|s| s.line) else {
                    return false;
                };
                let open = self
                    .ledger
                    .todos(id)
                    .unwrap_or_default()
                    .iter()
                    .any(|t| t.status != "done" && t.status != "dropped");
                open && self.reviewed.get(id).is_none_or(|r| last > *r)
            })
            .collect()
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
            // never right after Mimetic spoke (the agent stopping again is its answer; you take
            // it from there)
            let hook_spoke = payload
                .get("stop_hook_active")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let again = self.spoke_in_t3.remove(&sid) || hook_spoke;
            let watched = self.ledger.watched()?.contains(&sid);
            // sent only into a chat with a drop on it and sending switched on
            let sending = watched && !again && self.ledger.sending()?.contains(&sid);
            // a question the agent stopped on: Mimetic doesn't answer it. Only "want me to carry
            // on?" with your to-dos still open gets the nudge, which is your own asks, not an answer
            let mut asked = None;
            if watched && !again {
                let reply = payload
                    .get("last_assistant_message")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or_else(|| tp.and_then(|p| last_reply(harness, p)));
                if let Some(reply) = &reply
                    && let Some(q) = crate::decide::question_in(reply)
                {
                    let open = self
                        .ledger
                        .todos(&sid)?
                        .iter()
                        .any(|t| t.status != "done" && t.status != "dropped");
                    // with sending off nothing goes, so the drop says the agent is waiting on you
                    if !(sending && open && carry_on(&q)) {
                        return self.wait_for_you(&sid, &q);
                    }
                    asked = Some(q);
                } else if let Some(reply) = &reply
                    && let Some(line) = crate::decide::waiting_on_you(reply)
                {
                    // not a question, but the next step is yours (sign in, a purchase, your go):
                    // nudging about your own asks wouldn't move it
                    let q = crate::decide::Question {
                        text: line,
                        options: Vec::new(),
                        recommended: None,
                    };
                    return self.wait_for_you(&sid, &q);
                }
            }
            // it stopped to wait for its helpers, not because it's done: they report back and
            // it stops again, and that's when the list is checked
            let open_left = self
                .ledger
                .todos(&sid)?
                .iter()
                .any(|t| t.status != "done" && t.status != "dropped");
            if !again && open_left && self.helpers_busy(&sid) {
                return match asked {
                    Some(q) => self.wait_for_you(&sid, &q),
                    None => {
                        self.ledger.verdict(
                            &sid,
                            "busy",
                            "The agent is waiting on work it started (a helper, a background job or a watched pull request); the list is checked when it reports back.",
                        )?;
                        Ok(None)
                    }
                };
            }
            let mut n = match self.stop_list(&sid, sending)? {
                StopList::Nudge(n) => n,
                // the nudge was already said: the question is yours
                StopList::Quiet => {
                    return match asked {
                        Some(q) => self.wait_for_you(&sid, &q),
                        None => Ok(None),
                    };
                }
                // what's left needs something from you; its own question says it best
                StopList::Yours(q) => return self.wait_for_you(&sid, &asked.unwrap_or(q)),
            };
            // you wrote minutes ago: you're in the chat and can read its answer yourself. The
            // nudge is held; in a T3 Code chat it goes later if you've stepped away (`due_held`)
            // (only in T3 Code, where a held nudge can go later; elsewhere only a stop can say it)
            let t3_chat = self
                .t3
                .get(&sid)
                .is_some_and(|t| !t.subagent && !t.archived);
            if sending && t3_chat && self.you_are_here(&sid)? {
                self.ledger.verdict(&sid, "held", &n.draft)?;
                return Ok(Some(n));
            }
            n.send = sending;
            if n.send {
                self.ledger.verdict(&sid, "nudged", &n.draft)?;
            }
            return Ok(Some(n));
        }
        Ok(None)
    }

    /// Whether you wrote in this chat in the last few minutes.
    fn you_are_here(&self, sid: &str) -> Result<bool> {
        let since = chrono::Utc::now() - chrono::Duration::minutes(PRESENT_MIN);
        self.ledger.you_spoke_since(sid, &since.to_rfc3339())
    }

    /// Nudges held because you were in the chat, now due: in a T3 Code chat with sending on,
    /// you haven't written for a while, the agent is still at rest where it stopped and its
    /// helpers aren't working. The caller sends each through T3 Code and records it as said
    /// (`sent_held`), or as unsent. A held nudge you answered yourself, or one an hour old, is
    /// let go.
    pub fn due_held(&mut self) -> Result<Vec<Nudge>> {
        let watched = self.ledger.watched()?;
        let mut out = Vec::new();
        for sid in self.ledger.sending()? {
            if !watched.contains(&sid)
                || !self
                    .t3
                    .get(&sid)
                    .is_some_and(|t| !t.subagent && !t.archived)
            {
                continue;
            }
            let verdicts = self.ledger.verdicts(&sid)?;
            // the stop's own decision, the newest one
            let Some(h) = verdicts.iter().rev().find(|v| {
                matches!(
                    v.kind.as_str(),
                    "held" | "nudged" | "needs_you" | "all_done"
                )
            }) else {
                continue;
            };
            if h.kind != "held" || self.held_done.contains(&h.at) {
                continue;
            }
            if self.ledger.you_spoke_since(&sid, &h.at)?
                || minutes_since(&h.at).is_none_or(|m| m >= HELD_FOR_MIN)
            {
                self.held_done.insert(h.at.clone());
                continue;
            }
            if self.you_are_here(&sid)? || self.helpers_busy(&sid) {
                continue;
            }
            let at_rest =
                self.ledger
                    .transcript_of(&sid)?
                    .and_then(|(path, harness)| match harness.as_str() {
                        "claude" => crate::transcript::claude::mid_turn(&path),
                        "codex" => crate::transcript::codex::mid_turn(&path),
                        _ => None,
                    })
                    == Some(false);
            if !at_rest {
                continue;
            }
            self.held_done.insert(h.at.clone());
            if let Some(mut n) = self.on_stop_sending(&sid, true)? {
                n.send = true;
                // its next stop is the agent's answer, even one that comes before T3 confirms
                self.spoke_in_t3.insert(sid.clone());
                out.push(n);
            }
        }
        Ok(out)
    }

    /// A held nudge went through T3 Code (`thread_id`), or didn't (`err`): only one that went
    /// counts as said; one that didn't is asked again at the next stop.
    pub fn sent_held(&mut self, n: &Nudge, thread_id: &str, err: Option<String>) -> Result<()> {
        match err {
            None => {
                self.ledger.verdict(&n.thread, "nudged", &n.draft)?;
                self.ledger.verdict(&n.thread, "sent_in_t3", thread_id)?;
            }
            Some(e) => {
                self.spoke_in_t3.remove(&n.thread);
                self.ledger.verdict(&n.thread, "unsent", &e)?;
            }
        }
        Ok(())
    }

    /// The agent stopped to ask you something. Mimetic doesn't answer for you: the question
    /// waits for you (the drop goes gold) and nothing is sent.
    fn wait_for_you(&mut self, sid: &str, q: &crate::decide::Question) -> Result<Option<Nudge>> {
        self.ledger.set_state(sid, "needs_you")?;
        self.ledger.verdict(sid, "needs_you", &q.text)?;
        Ok(None)
    }

    /// You changed an answer Mimetic gave for you (the one decided at `at`). It goes to the agent,
    /// as you, the next time it stops in a chat with sending on.
    pub fn change_decision(&mut self, sid: &str, at: &str, choice: usize) -> Result<String> {
        let vs = self.ledger.verdicts(sid)?;
        let Some(v) = vs.iter().find(|v| v.kind == "decided" && v.at == at) else {
            anyhow::bail!("that answer wasn't found");
        };
        let mut d: crate::decide::Decision = serde_json::from_str(&v.detail)?;
        let (Some(was), Some(now)) = (
            d.options.get(d.choice).cloned(),
            d.options.get(choice).cloned(),
        ) else {
            anyhow::bail!("no such option");
        };
        if choice == d.choice {
            return Ok(String::new());
        }
        d.choice = choice;
        d.changed = true;
        self.ledger
            .rewrite_verdict(sid, "decided", at, &serde_json::to_string(&d)?)?;
        let line = format!(
            "Change of plan on \"{}\": go with \"{now}\" instead of \"{was}\".",
            d.question
        );
        self.ledger.verdict(sid, "change", &line)?;
        Ok(line)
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

/// The agent's last message in a transcript.
fn last_reply(harness: Harness, path: &str) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    transcript::parse(harness, path, &text, 0)
        .into_iter()
        .rev()
        .find_map(|e| match e.kind {
            EventKind::AssistantMessage { text } => Some(text),
            _ => None,
        })
}

/// A yes/no question about carrying on with what's already asked ("Want me to continue with the
/// rest?"), as opposed to a choice, new scope ("Should I also add a test?"), or a step only you
/// should say yes to.
fn carry_on(q: &crate::decide::Question) -> bool {
    const ON: &[&str] = &[
        "continue",
        "carry on",
        "keep going",
        "proceed",
        "go on",
        "the rest",
        "remaining",
        "finish",
    ];
    let t = q.text.to_lowercase();
    q.options.len() == 2
        && q.options[0].starts_with("Yes")
        && q.options[1].starts_with("No,")
        && ON.iter().any(|w| t.contains(w))
        && !crate::decide::cannot_undo(&q.text)
}

/// What Mimetic would say as you about the open to-dos: every one, each with everything the
/// agent needs to know which ask it is and where it stands, so nothing is left to "and 2 more".
pub fn draft_for(remaining: &[crate::ledger::Todo]) -> String {
    // lead with the most specific asks; they're the ones the agent can act on
    let mut remaining = remaining.to_vec();
    remaining.sort_by_key(|t| std::cmp::Reverse(crate::triage::words(&t.text).len().min(4)));
    // past this much, the rest are named without the extras, so the reply stays readable
    const ROOM: usize = 8000;
    let mut used = 0;
    let mut quoted: Vec<String> = Vec::new();
    let mut item = |t: &crate::ledger::Todo, indent: &str| {
        let mut s = lower_first(t.plain.as_deref().unwrap_or(&t.text));
        // what I said around it, in full, when it says more than the to-do (once: bullets of one
        // message share their lead-in line)
        let said = match (&t.context, &t.plain) {
            (Some(c), _) => Some(c.clone()),
            (None, Some(_)) => Some(t.text.clone()),
            (None, None) => None,
        };
        // only the asks and your words count against the room, so what Mimetic sees (which
        // changes as the judge rewords it) never changes which asks are quoted
        if let Some(c) = said.filter(|c| !quoted.contains(c)) {
            let line = format!("\n{indent}I said: \"{c}\"");
            if used + s.len() + line.len() <= ROOM {
                s.push_str(&line);
                quoted.push(c);
            }
        }
        used += s.len();
        if let Some(w) = where_it_stands(t) {
            s.push_str(&format!("\n{indent}{SEE}{}", crate::model::clip(&w, 240)));
        }
        s
    };
    // asked, not told: Mimetic may have missed the proof
    match remaining.len() {
        0 => String::new(),
        1 => format!(
            "did this get done? {}\nif not, can you finish it?",
            item(&remaining[0], "")
        ),
        _ => {
            let mut s = String::from("did these get done?\n");
            for t in &remaining {
                s.push_str(&format!("- {}\n", item(t, "  ")));
            }
            s.push_str("if not, can you finish them?");
            s
        }
    }
}

const SEE: &str = "what I see: ";

/// A delegated task's report reaches its parent within this long of it finishing.
const REPORT_WAIT_MIN: i64 = 5;

/// A new ask waits this long after the last nudge, unless you spoke since.
const REPEAT_AFTER_MIN: i64 = 15;

/// You wrote this recently: you're in the chat, so Mimetic holds its nudge.
pub const PRESENT_MIN: i64 = 15;

/// A held nudge older than this is let go: the chat has moved on.
const HELD_FOR_MIN: i64 = 60;

/// Whether RFC 3339 time `a` is at or after `b`.
fn after(a: &str, b: &str) -> bool {
    match (
        chrono::DateTime::parse_from_rfc3339(a),
        chrono::DateTime::parse_from_rfc3339(b),
    ) {
        (Ok(a), Ok(b)) => a >= b,
        _ => false,
    }
}

/// How a to-do is named on its line in a nudge (what `ask_lines` reads back). The judge may give a to-do plainer words after it was asked; either name counts.
fn ask_names(t: &crate::ledger::Todo) -> Vec<String> {
    let line = |s: &str| {
        let name = lower_first(s);
        name.lines().next().unwrap_or("").trim().to_string()
    };
    let mut out = vec![line(&t.text)];
    if let Some(p) = &t.plain {
        out.push(line(p));
    }
    out
}

/// The asks a nudge names, one per to-do, without your words or what Mimetic saw.
fn ask_lines(draft: &str) -> Vec<&str> {
    draft
        .lines()
        .filter_map(|l| {
            l.strip_prefix("- ")
                .or_else(|| l.strip_prefix("did this get done? "))
        })
        .map(str::trim)
        .collect()
}

/// Whole minutes since an RFC 3339 time; None when it doesn't parse.
/// What a stop comes to for the to-do list.
enum StopList {
    /// a nudge to say (or that would be said)
    Nudge(Nudge),
    /// nothing to say
    Quiet,
    /// what's left is waiting on you
    Yours(crate::decide::Question),
}

/// The start of a judge's note on an open to-do the agent can't go on with until you give it
/// something (a choice, a key, a sign-in, your go).
pub const WAITING_MARK: &str = "waiting: ";

/// Whether an open to-do is waiting on you: the newest judge note says the agent needs
/// something only you can give first.
pub fn is_waiting(t: &crate::ledger::Todo) -> bool {
    t.status == "open"
        && t.evidence
            .last()
            .is_some_and(|e| e.note.starts_with(WAITING_MARK))
}

/// What the agent said it needs, from a waiting note ("waiting: judge: why (L12: the line)").
fn waiting_line(note: &str) -> String {
    let body = note.strip_prefix(WAITING_MARK).unwrap_or(note);
    let said = body
        .split_once(" (L")
        .and_then(|(_, r)| r.split_once(": "))
        .map(|(_, l)| l.strip_suffix(')').unwrap_or(l));
    said.unwrap_or(body).to_string()
}

fn minutes_since(at: &str) -> Option<i64> {
    let t = chrono::DateTime::parse_from_rfc3339(at).ok()?;
    Some((chrono::Utc::now() - t.with_timezone(&chrono::Utc)).num_minutes())
}

/// A nudge without its "what I see" lines: the asks themselves and your words.
pub fn asks_in(draft: &str) -> String {
    draft
        .lines()
        .filter(|l| !l.trim_start().starts_with(SEE))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Why an open to-do isn't checked off yet, from what Mimetic saw: the judge's reason, or the
/// agent's own claim that still lacks proof. None when nothing about it was seen.
fn where_it_stands(t: &crate::ledger::Todo) -> Option<String> {
    let last = t.evidence.last()?;
    if t.by_you() {
        return Some("I marked it not done".into());
    }
    let claim = last.note.strip_prefix("claimed: ")?;
    if let Some(why) = judges_reason(claim) {
        // one line, so it reads as one "what I see"
        return Some(why.split_whitespace().collect::<Vec<_>>().join(" "));
    }
    let said = claim.split_whitespace().collect::<Vec<_>>().join(" ");
    Some(format!(
        "you said it's done (\"{}\"), but I don't see proof yet",
        crate::model::clip(&said, 200)
    ))
}

/// The judge's own claim note is "<claude|codex>: <why> (L<line>: <the line it cites>)"; anything
/// else is the agent's words.
fn judges_reason(claim: &str) -> Option<&str> {
    let rest = claim
        .strip_prefix("claude: ")
        .or_else(|| claim.strip_prefix("codex: "))?;
    // the first " (L<digits>: ": the cited line may hold parentheses of its own
    let mut from = 0;
    while let Some(i) = rest[from..].find(" (L") {
        let at = from + i;
        let tail = &rest[at + 3..];
        let digits = tail.chars().take_while(char::is_ascii_digit).count();
        if digits > 0 && tail[digits..].starts_with(": ") {
            return Some(rest[..at].trim());
        }
        from = at + 3;
    }
    None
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

/// The message under a relay's wrapping: "[T3 Code: the agent in T3 thread X sent this message,
/// not the user.] Do the art" → "Do the art"; the same for an "Another Claude session sent a
/// message:" header line and a <relay>/<cross-session-message> tag.
pub fn strip_relay_tag(text: &str) -> &str {
    let mut t = text.trim_start();
    if t.starts_with('[')
        && let Some(i) = t.find(']')
    {
        return t[i + 1..].trim_start();
    }
    // the header is its own line, or ends at its colon when the message shares its line
    if t.starts_with("Another Claude session sent a message") {
        let line = t.find('\n').unwrap_or(t.len());
        let cut = t[..line].find(':').map_or(line, |c| c + 1);
        t = t[cut..].trim_start();
    }
    for tag in ["relay", "cross-session-message", "agent-message"] {
        let Some(rest) = t.strip_prefix(&format!("<{tag}")) else {
            continue;
        };
        if !(rest.starts_with('>') || rest.starts_with(char::is_whitespace)) {
            continue;
        }
        // the tag ends at the first '>' outside its quoted attributes
        let mut quoted = false;
        let end = rest.char_indices().find_map(|(i, c)| match c {
            '"' => {
                quoted = !quoted;
                None
            }
            '>' if !quoted => Some(i),
            _ => None,
        });
        if let Some(i) = end {
            t = rest[i + 1..].trim();
            if let Some(j) = t.rfind(&format!("</{tag}>")) {
                t = t[..j].trim();
            }
        }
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

/// Bumped when the question changes, so every brief is read again once.
const BRIEF_READ: &str = "brief_read_2";

const BRIEF_PROMPT: &str = "Below is a brief one AI agent wrote for a sub-agent, and the to-do list guessed from it by matching words. \
List only the work the sub-agent must deliver: things that will exist or be true when it is finished (a file written, a feature added, art drawn, a test passing, a result reported). \
Leave out reporting back (\"report the paths\", \"reply with\", \"confirm it compiles\"): that is how every sub-agent ends, not work. \
When one item covers others (\"draw the eight cloth forms\" covers \"Ribbon\"), keep only the one that covers them. \
Leave out rules and constraints on how to work (which folder, simulator or tools to use, what not to touch, style or tone), reading lists, file names on their own, background and examples. \
When an item on the current list is a deliverable, copy its text exactly. Otherwise write each deliverable in under 14 words, starting with a verb. At most 12 items.
Answer with only a JSON array of strings: [\"Draw the iron hook\", \"Add a materials array to each build\"]
";

const PROOF_PROMPT: &str = "You check an AI coding agent's work for the person who asked for it. \
For each to-do below, the agent said it was done, but no result proving it was seen. Below each one are the tool calls and results that led up to that claim (P<n> = a line you can cite; [file L<line>] = where it is). \
Answer done only if a result line shows this exact to-do happened: the change that does it (a file written or edited for exactly this, with nothing later saying it broke), or a successful run when the to-do is to run, build, test or install something. Cite that result's P number. A result that only says similar words, a failed run, or a line that isn't a result is not proof: answer claimed.
Answer with only a JSON array, one object per to-do: [{\"id\": 1, \"status\": \"done\", \"proof\": 7, \"why\": \"under 12 words\"}, {\"id\": 2, \"status\": \"claimed\", \"why\": \"under 12 words\"}]
";

const REVIEW_PROMPT: &str = "You check an AI coding agent's work for the person who asked for it. \
Below are the person's to-dos from one chat, what the agent did right after older to-dos were asked, then what happened lately (L<line> = line in the transcript). \
Current statuses were guessed by matching words and are often wrong. Decide each to-do again:
Your job is whether what the person asked for got done, not whether it shipped: never expect a PR, merge, deploy or cleanup the to-do doesn't ask for.
- done: a result below shows this exact to-do happened: the change that does it (a file written or edited for exactly this, with nothing later saying it broke), or a successful run when the to-do is to run, build, test or install something (or a PR or deploy, only when it asks for one). Cite that result's line.
- answered: the to-do asks for something the agent hands over in its reply (ideas, names, options, an answer, an explanation, a plan, or a message or draft written for the person to send or paste), and an agent line below gives it. Cite that line. A reply that only says the work is done is claimed, not answered.
- claimed: the agent said this exact to-do is done, but no result proves it. Cite the line where it said so.
- waiting: not done because the agent needs something only the person can give first (a choice, a key or token, a sign-in, a payment, their go), and an agent line below says so. Cite that line.
  A to-do shown [waiting] whose line is no longer shown stays waiting (answer waiting with no line) unless a line below shows the person gave what it needed or the agent went on with it.
- open: not done, or the agent said it did not happen. Cite the line that shows it, if one does. A to-do that isn't mentioned below may have been done in lines not shown: answer open with no line.
- not_a_todo: not something the person asked for: pasted text or output, a description, a question, or a vague push like 'keep going' with nothing to check.
Cite a line only if it is about that to-do, not just similar words, and only a line shown below. A guessed claim you can't find below is open. If a to-do is [done] from a line no longer shown and nothing contradicts it, answer done with no line.
For each to-do shown with the person's message, also give \"plain\": the to-do said so it makes sense on its own to someone who never saw the chat, in under 15 words. Name what words like 'them', 'those', 'it' or 'that' point to, using the message or the lines shown, and keep the person's own wording otherwise. If it already stands on its own, repeat it.
Answer with only a JSON array, one object per to-do: [{\"id\": 1, \"status\": \"done\", \"line\": 123, \"why\": \"under 12 words\", \"plain\": \"Keep the save toast open until the user closes it\"}]
";
