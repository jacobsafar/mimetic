//! What the app shows: every thread with a state you can read at a glance, its to-dos and
//! proof, what Mimetic would say as you, and the recent events with what was decided about each.

use crate::engine::{Engine, Seen, draft_for};
use crate::ledger::{Thread, Todo, Verdict};
use chrono::{DateTime, Utc};
use serde::Serialize;

#[derive(Serialize)]
pub struct State {
    pub mode: Mode,
    pub stats: crate::engine::Stats,
    pub held: usize,
    pub threads: Vec<ThreadView>,
    /// kinds of transcript line Mimetic doesn't know yet (a harness changed its format)
    pub shapes: Vec<crate::ledger::ShapeRow>,
}

#[derive(Serialize)]
pub struct Mode {
    pub todos: &'static str,
    /// the AI judge: "on" (your own Claude Code or Codex accounts), or null for word matching
    pub judge: Option<&'static str>,
    pub triage: &'static str,
    pub read_only: bool,
}

#[derive(Serialize)]
pub struct ThreadView {
    pub id: String,
    pub title: String,
    pub origin: String,
    pub app: String,
    pub project: String,
    pub cwd: Option<String>,
    pub transcript: Option<String>,
    pub last_event_at: Option<String>,
    /// needs_you | failing | speaking | working | paused | done
    pub state: &'static str,
    pub why: String,
    pub events: u64,
    pub todos: Vec<Todo>,
    pub done: usize,
    pub draft: Option<String>,
    /// what Mimetic said as you at the agent's last stop, when it did. It reaches the agent as
    /// Stop hook feedback, which T3 Code and Claude Code don't show as a message from you.
    pub spoke: Option<Verdict>,
    /// it went into the chat as a T3 Code message, not as Stop hook feedback
    pub spoke_in_t3: bool,
    pub verdicts: Vec<Verdict>,
    pub seen: Vec<Seen>,
    /// the thread that started this one, when it's a sub-agent
    pub parent: Option<String>,
    /// when it was started in T3 Code, and by whom ("user", "agent", "system"), for auto-attaching
    /// the threads you start after turning it on
    pub started: Option<String>,
    pub started_by: Option<String>,
    /// T3 Code's own id for the chat; it outlives the session id when T3 hands the chat to
    /// another account
    pub t3_thread: Option<String>,
    /// sub-agents this thread started
    pub subagents: Vec<String>,
    /// you let Mimetic send its nudge into this chat
    pub send: bool,
    /// "Decided for you": answers Mimetic gave (or would give) when the agent stopped to ask,
    /// newest first; each can be changed
    pub decisions: Vec<crate::decide::Decision>,
}

/// Threads quiet for longer than `days` are left out. With `all` false, only the threads you
/// attached a drop to are listed (you choose what Mimetic watches); matching uses every thread.
pub fn state(e: &Engine, days: i64, all: bool) -> anyhow::Result<State> {
    let now = Utc::now();
    // a chat you attached brings its sub-agents along
    let watched = e.watched_all();
    let sending = e.ledger.sending()?;
    let mut threads = Vec::new();
    for t in e.ledger.threads()? {
        if !all && !watched.contains(&t.id) {
            continue;
        }
        let last = t
            .last_event_at
            .as_deref()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|d| d.with_timezone(&Utc));
        if all && last.is_some_and(|l| (now - l).num_days() > days) {
            continue;
        }
        let tid = t.id.clone();
        let seen: Vec<Seen> = e
            .seen
            .get(&t.id)
            .map(|q| q.iter().rev().take(150).cloned().collect())
            .unwrap_or_default();
        let mut v = view(t, seen, &e.counts, e.t3.get(&tid), last, now);
        v.parent = e.parent_of(&tid);
        v.subagents = e.children(&tid);
        v.send = sending.contains(&tid) && watched.contains(&tid);
        threads.push(v);
    }
    Ok(State {
        mode: Mode {
            todos: e.extractor.name(),
            judge: crate::judge_cli::judge_on().map(|_| "on"),
            triage: e.judge.name(),
            // read-only until you let Mimetic send a nudge into a chat
            read_only: !threads.iter().any(|t: &ThreadView| t.send),
        },
        stats: e.stats.clone(),
        held: e.attention.len(),
        threads,
        // what the current rules still don't know, seen in the last 30 days
        shapes: e
            .ledger
            .shapes()?
            .into_iter()
            .filter(|s| {
                !crate::transcript::known_now(&s.key)
                    && DateTime::parse_from_rfc3339(&s.last_at)
                        .is_ok_and(|l| (now - l.with_timezone(&Utc)).num_days() <= 30)
            })
            .collect(),
    })
}

fn view(
    t: Thread,
    seen: Vec<Seen>,
    counts: &std::collections::HashMap<String, u64>,
    t3: Option<&crate::t3::T3Thread>,
    last: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> ThreadView {
    let open: Vec<Todo> = t
        .todos
        .iter()
        .filter(|x| x.status != "done" && x.status != "dropped")
        .cloned()
        .collect();
    let done = t.todos.iter().filter(|x| x.status == "done").count();
    let idle = last.map(|l| (now - l).num_seconds()).unwrap_or(i64::MAX);
    let last_failed = seen
        .iter()
        .find(|s| s.kind == "tool_result")
        .is_some_and(|s| s.verdict == "failed");
    // the last time Mimetic spoke as you, unless a later stop only drafted, you wrote since
    // ("working" until the agent's next stop) or the agent now waits on you
    let spoke = t
        .verdicts
        .iter()
        .rev()
        .find(|v| v.kind == "nudged" || v.kind == "would_nudge")
        .filter(|v| v.kind == "nudged")
        .filter(|_| t.state != "working" && t.state != "needs_you")
        .cloned();
    // T3 took it: recorded right after it was said
    let spoke_in_t3 = spoke.is_some()
        && t.verdicts
            .iter()
            .rev()
            .take_while(|v| v.kind != "nudged")
            .any(|v| v.kind == "sent_in_t3");
    // held at the last stop because you were in the chat, and not yet let go (you wrote since,
    // which makes it "working", or it's an hour old)
    let held = t
        .verdicts
        .iter()
        .rev()
        .find(|v| v.kind == "nudged" || v.kind == "held")
        .filter(|v| v.kind == "held")
        .and_then(|v| chrono::DateTime::parse_from_rfc3339(&v.at).ok())
        .is_some_and(|at| (now - at.with_timezone(&chrono::Utc)).num_minutes() < 60);
    let (state, why) = if t.state == "needs_you" {
        (
            "needs_you",
            format!(
                "The agent stopped to ask you something; Mimetic leaves questions to you: {}",
                t.verdicts
                    .iter()
                    .rev()
                    .find(|v| v.kind == "needs_you")
                    .map(|v| v.detail.as_str())
                    .unwrap_or("")
            ),
        )
    } else if t.state == "done"
        // you wrote again after it was done ("working" until the agent's next stop): it's open
        || (t.todos.iter().any(|x| x.status != "dropped")
            && open.is_empty()
            && t.state != "working")
    {
        ("done", "Every to-do has proof.".to_string())
    } else if last_failed && idle > 60 {
        (
            "failing",
            "The last command failed and nothing has run since.".to_string(),
        )
    } else if t.state == "would_nudge" {
        (
            "speaking",
            format!(
                "The agent stopped with {} to-do{} open. {}",
                open.len(),
                if open.len() == 1 { "" } else { "s" },
                if spoke_in_t3 {
                    "Mimetic spoke up as you, as a message in the chat (T3 Code marks it as sent through its tools, not typed by you)."
                } else if spoke.is_some() {
                    "Mimetic spoke up as you, and the agent got it as Stop hook feedback (your chat shows it as a hook note, not as your message)."
                } else if held {
                    "You're in the chat, so Mimetic is holding its nudge; it goes if you step away for 15 minutes."
                } else {
                    "Mimetic would speak up."
                }
            ),
        )
    } else if idle <= 600 {
        ("working", "Active in the last 10 minutes.".to_string())
    } else {
        ("paused", format!("Quiet for {}.", ago(idle)))
    };
    let cwd = t.cwd.clone().unwrap_or_default();
    let app = if t3.is_some() || cwd.contains("/.t3/") {
        "T3 Code"
    } else if t.harness == "codex" {
        "Codex"
    } else {
        "Claude Code"
    };
    let base = std::path::Path::new(&cwd)
        .file_name()
        .map(|f| f.to_string_lossy().to_string())
        .unwrap_or_default();
    let project = match t3.and_then(|x| x.project.clone()) {
        Some(p) => p,
        None if cwd.contains("/.t3/scratch") => "T3 scratch".to_string(),
        None => base,
    };
    // T3's own title is what you see in its sidebar, so it wins over the first message
    let title = t3
        .map(|x| x.title.clone())
        .filter(|s| !s.trim().is_empty())
        .or_else(|| t.title.clone())
        .unwrap_or_else(|| {
            if project.is_empty() {
                short(&t.id)
            } else {
                project.clone()
            }
        });
    // T3 knows which of its chats are sub-agents; a chat it lists as its own is yours, even one
    // that starts with T3's "Context handoff" after it moved the chat to another account
    let origin = match t3 {
        Some(x) if x.subagent => "agent".to_string(),
        Some(_) => "you".to_string(),
        None => t.origin.clone(),
    };
    ThreadView {
        // answering for you is off, so an answer from before isn't shown to be changed and resent
        decisions: Vec::new(),
        events: counts.get(&t.id).copied().unwrap_or(0),
        // once the agent is answered for you, the to-do nudge waits for its next stop
        // not when it's what was just said as you, give or take what Mimetic sees now
        draft: if open.is_empty() || t.state == "decided" {
            None
        } else {
            Some(draft_for(&open)).filter(|d| {
                !spoke.as_ref().is_some_and(|s| {
                    crate::engine::asks_in(&s.detail).ends_with(&crate::engine::asks_in(d))
                })
            })
        },
        spoke,
        spoke_in_t3,
        verdicts: t.verdicts.iter().rev().take(5).cloned().collect(),
        id: t.id,
        title,
        origin,
        app: app.to_string(),
        project,
        cwd: t.cwd,
        transcript: t.transcript,
        last_event_at: t.last_event_at,
        state,
        why,
        done,
        // a to-do the judge said you never asked for isn't shown
        todos: t
            .todos
            .into_iter()
            .filter(|x| x.status != "dropped")
            .collect(),
        seen,
        parent: None,
        started: t3.and_then(|x| x.created.clone()),
        started_by: t3.and_then(|x| x.created_by.clone()),
        t3_thread: t3.map(|x| x.thread_id.clone()),
        subagents: vec![],
        send: false,
    }
}

fn ago(secs: i64) -> String {
    match secs {
        s if s < 3600 => format!("{} min", s / 60),
        s if s < 86400 => format!("{} h", s / 3600),
        s if s == i64::MAX => "a while".into(),
        s => format!("{} days", s / 86400),
    }
}

fn short(id: &str) -> String {
    id.chars().take(8).collect()
}

#[derive(serde::Deserialize)]
pub struct MatchRequest {
    /// Text read from the chat a drop landed on: the window title, then what's on screen.
    pub texts: Vec<String>,
    #[serde(default)]
    pub window_title: String,
    /// the app that owns the window ("T3 Code", "Terminal", ...)
    #[serde(default)]
    pub app: String,
}

#[derive(Serialize)]
pub struct Candidate {
    pub id: String,
    pub title: String,
    pub app: String,
    pub state: &'static str,
    pub score: f64,
}

/// Which thread is this chat? Scores each recent thread by how many of its own words (title and
/// your messages) appear in the text on screen. The overlay attaches on a clear winner and
/// otherwise shows these as a pick list.
pub fn match_chat(e: &Engine, req: &MatchRequest) -> anyhow::Result<Vec<Candidate>> {
    let screen = format!("{} {}", req.window_title, req.texts.join(" "));
    let sw: std::collections::HashSet<String> = crate::triage::words(&screen).into_iter().collect();
    let wt = req.window_title.to_lowercase();
    let st = state(e, 7, true)?;
    // a T3 chat moved to another account is one chat in two sessions: offer the newest
    let newest: std::collections::HashSet<String> = {
        let mut by_chat: std::collections::HashMap<&str, (&str, &str)> = Default::default();
        for t in &st.threads {
            if let Some(x) = e.t3.get(&t.id) {
                let at = t.last_event_at.as_deref().unwrap_or_default();
                let n = by_chat.entry(x.thread_id.as_str()).or_insert((&t.id, at));
                if at > n.1 {
                    *n = (&t.id, at);
                }
            }
        }
        by_chat.values().map(|(id, _)| id.to_string()).collect()
    };
    let mut out = Vec::new();
    for t in st.threads {
        // sub-agent sessions aren't chats you'd drop onto
        if t.origin == "agent" {
            continue;
        }
        if e.t3.contains_key(&t.id) && !newest.contains(&t.id) {
            continue;
        }
        // a drop on T3 Code is a T3 thread; a drop anywhere else isn't
        let on_t3 = req.app.to_lowercase().contains("t3");
        if !req.app.is_empty() && on_t3 != (t.app == "T3 Code") {
            continue;
        }
        let visited =
            e.t3.get(&t.id)
                .and_then(|x| x.last_visited.clone())
                .or_else(|| t.last_event_at.clone())
                .unwrap_or_default();
        let prompts = e.ledger.prompts(&t.id)?;
        let corpus = format!("{} {}", t.title, prompts.join(" "));
        let mut tw: Vec<String> = crate::triage::words(&corpus);
        tw.sort();
        tw.dedup();
        tw.truncate(400);
        let score = if tw.is_empty() {
            0.0
        } else {
            let hits = tw.iter().filter(|w| sw.contains(*w)).count() as f64;
            let mut s = hits / (tw.len() as f64).clamp(12.0, 60.0);
            let title = t.title.trim_end_matches('…').to_lowercase();
            // the drop landed on a row or header showing exactly this title (T3's sidebar)
            if title.len() >= 4
                && req.texts.iter().take(6).any(|x| {
                    // the row may be cut short to fit the sidebar ("Identify Attached Ima…")
                    let row = x.trim().to_lowercase();
                    let cut = row.trim_end_matches('…').trim_end_matches("...").trim_end();
                    row == title || (cut.chars().count() >= 12 && title.starts_with(cut))
                })
            {
                s += 2.0;
            } else if title.len() >= 6
                && (wt.contains(&title) || screen.to_lowercase().contains(&title))
            {
                s += 0.5;
            }
            s.min(3.0)
        };
        out.push((
            visited,
            Candidate {
                id: t.id,
                title: t.title,
                app: t.app,
                state: t.state,
                score,
            },
        ));
    }
    // best match first; ties (and no text at all) go to the thread you opened most recently
    out.sort_by(|a, b| b.1.score.total_cmp(&a.1.score).then_with(|| b.0.cmp(&a.0)));
    let mut out: Vec<Candidate> = out.into_iter().map(|x| x.1).collect();
    out.truncate(8);
    Ok(out)
}
