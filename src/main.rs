use anyhow::{Result, bail};
use axum::{
    Json, Router,
    extract::{Path, State},
    routing::{get, post},
};
use clap::{Parser, Subcommand};
use mimetic::{
    engine::Engine,
    extract::Extractor,
    hooks,
    ledger::{Ledger, Thread},
    model::Harness,
    transcript,
    triage::Judge,
};
use notify::{RecursiveMode, Watcher};
use serde_json::{Value, json};
use std::io::Read;
use std::sync::Arc;
use tokio::sync::Mutex;

#[derive(Parser)]
#[command(
    name = "mimetic",
    about = "An overwatcher for your AI coding threads (phase 1: read-only)"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the local daemon: receives hooks and tails Claude Code and Codex transcripts.
    Daemon {
        /// Only listen for hooks; don't watch ~/.claude/projects and ~/.codex/sessions.
        #[arg(long)]
        no_watch: bool,
    },
    /// Called by a harness hook. Forwards stdin to the daemon and never blocks the thread.
    Hook {
        #[arg(long)]
        harness: String,
    },
    /// Show every thread Mimetic is watching, with its to-dos and proof.
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Process one transcript file directly, without the daemon. Handy for trying it out.
    Ingest {
        path: String,
        /// claude or codex. Guessed from the path when left out.
        #[arg(long)]
        harness: Option<String>,
        /// Keep the results in memory instead of the real ledger.
        #[arg(long)]
        dry: bool,
        /// Act as if the agent stopped at the end, and show what Mimetic would say.
        #[arg(long)]
        stop: bool,
    },
    /// Add Mimetic's hook to Claude Code and Codex. Shows the change unless --apply is given.
    Hooks {
        #[arg(long)]
        apply: bool,
    },
    /// Open the Mimetic window, starting the daemon first if it isn't running.
    App,
    /// Delete the ledger so every thread is read again from scratch on the next start.
    Reset {
        #[arg(long)]
        yes: bool,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::Daemon { no_watch } => daemon(!no_watch).await,
        Cmd::Hook { harness } => {
            hook(&harness).await;
            Ok(())
        }
        Cmd::Status { json } => status(json),
        Cmd::Ingest {
            path,
            harness,
            dry,
            stop,
        } => ingest(&path, harness, dry, stop).await,
        Cmd::Hooks { apply } => install(apply),
        Cmd::App => app().await,
        Cmd::Reset { yes } => reset(yes),
    }
}

type Shared = Arc<Mutex<Engine>>;

async fn daemon(watch: bool) -> Result<()> {
    let ledger = Ledger::open(&mimetic::db_path())?;
    let engine = Engine::new(ledger, Extractor::from_env(), Judge::from_env());
    eprintln!(
        "mimetic: ledger {} · to-dos by {} · triage by {} · read-only",
        mimetic::db_path().display(),
        engine.extractor.name(),
        engine.judge.name()
    );
    let shared: Shared = Arc::new(Mutex::new(engine));
    if watch {
        spawn_watcher(shared.clone())?;
        tokio::spawn(backfill(shared.clone()));
        tokio::spawn(t3_titles(shared.clone()));
        if mimetic::judge_cli::judge_on().is_some() {
            let names: Vec<String> = mimetic::judge_cli::judges(&mimetic::providers::load())
                .into_iter()
                .map(|a| a.name)
                .collect();
            eprintln!(
                "mimetic: the judge asks {} (your own sign-ins)",
                names.join(", then ")
            );
        }
    }
    let app = Router::new()
        .route(
            "/",
            get(|| async { axum::response::Html(include_str!("../ui/index.html")) }),
        )
        .route(
            "/metal.js",
            get(|| async {
                (
                    [(
                        axum::http::header::CONTENT_TYPE,
                        "text/javascript; charset=utf-8",
                    )],
                    include_str!("../ui/metal.js"),
                )
            }),
        )
        .route(
            "/drop.html",
            get(|| async { axum::response::Html(include_str!("../ui/drop.html")) }),
        )
        .route("/api/state", get(api_state))
        .route("/api/match", post(api_match))
        .route("/api/watched", post(api_watched))
        .route("/api/send", post(api_send))
        .route("/api/decision", post(api_decision))
        .route(
            "/api/providers",
            get(|| async { Json(mimetic::judge_cli::status().await) }).post(api_save_providers),
        )
        .route("/api/providers/import-t3", post(api_import_t3))
        .route("/api/review", post(api_review))
        .route("/api/todo", post(api_todo))
        .route("/hook/{harness}", post(on_hook))
        .route("/threads", get(threads))
        .route("/health", get(|| async { "ok" }))
        .with_state(shared);
    let addr = ("127.0.0.1", mimetic::port());
    let listener = tokio::net::TcpListener::bind(addr).await?;
    eprintln!("mimetic: listening on http://127.0.0.1:{}", mimetic::port());
    axum::serve(listener, app).await?;
    Ok(())
}

async fn on_hook(
    State(s): State<Shared>,
    Path(h): Path<String>,
    Json(body): Json<Value>,
) -> Json<Value> {
    let Some(harness) = Harness::parse(&h) else {
        return Json(json!({"error": "unknown harness"}));
    };
    // at a stop in a watched chat, the judge checks it first (the only time it's asked), so the
    // nudge is decided on its answer
    let stop = body.get("hook_event_name").and_then(Value::as_str) == Some("Stop");
    let again = body
        .get("stop_hook_active")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let sid = body
        .get("session_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    // right after Mimetic spoke through T3 nothing can be sent, so the judge isn't waited for
    let again = again || s.lock().await.spoke_in_t3.contains(&sid);
    if stop && !again && !sid.is_empty() && mimetic::judge_cli::judge_on().is_some() {
        let due = {
            let mut e = s.lock().await;
            if let Err(err) = e.read_hook(harness, &body).await {
                eprintln!("mimetic: hook error: {err:#}");
            }
            e.due_for_review(&sid)
        };
        for id in due {
            let t = std::time::Duration::from_secs(JUDGE_AT_STOP);
            match tokio::time::timeout(t, review(&s, &id)).await {
                Ok(Ok(n)) => eprintln!(
                    "mimetic: the judge checked {} at a stop: {n} to-dos changed",
                    short(&id)
                ),
                Ok(Err(err)) => {
                    eprintln!("mimetic: the judge couldn't check {}: {err:#}", short(&id));
                    let mut e = s.lock().await;
                    // ask again at the next stop
                    e.reviewed.remove(&id);
                    let _ = e.ledger.verdict(&id, "unchecked", &format!("{err:#}"));
                }
                Err(_) => {
                    eprintln!("mimetic: the judge took too long on {}", short(&id));
                    let mut e = s.lock().await;
                    e.reviewed.remove(&id);
                    let _ = e
                        .ledger
                        .verdict(&id, "unchecked", "the judge took too long");
                }
            }
        }
    }
    let mut e = s.lock().await;
    match e.on_hook(harness, &body).await {
        Ok(Some(n)) => {
            let what = if n.send { "nudged" } else { "would nudge" };
            eprintln!("mimetic: {what} {}: {}", n.thread, n.draft);
            // a T3 Code chat gets it as a message, its next turn; the chat stops as it meant to.
            // If T3 can't take it, the Stop hook says it instead
            // (a chat you started, not a sub-agent's or an archived one)
            let t3 = n
                .send
                .then(|| {
                    e.t3.get(&n.thread)
                        .filter(|t| !t.subagent && !t.archived)
                        .map(|t| t.thread_id.clone())
                })
                .flatten();
            if let Some(tid) = t3 {
                drop(e);
                match mimetic::t3::send(&tid, &n.message()).await {
                    Ok(sent) => {
                        // no answer in time: T3 may have taken it, so the hook doesn't say it too
                        if sent == mimetic::t3::Sent::Unknown {
                            eprintln!("mimetic: T3 Code didn't confirm the send to {tid}");
                        }
                        let mut e = s.lock().await;
                        e.spoke_in_t3.insert(n.thread.clone());
                        let _ = e.ledger.verdict(&n.thread, "sent_in_t3", &tid);
                        return Json(json!({"would_nudge": n, "sent_in_t3": tid}));
                    }
                    Err(err) => eprintln!("mimetic: couldn't send through T3 Code: {err:#}"),
                }
            }
            Json(json!({"would_nudge": n, "reply": n.hook_reply()}))
        }
        Ok(None) => Json(json!({})),
        Err(err) => {
            eprintln!("mimetic: hook error: {err:#}");
            Json(json!({"error": err.to_string()}))
        }
    }
}

async fn threads(State(s): State<Shared>) -> Json<Value> {
    let e = s.lock().await;
    Json(
        json!({"threads": e.ledger.threads().unwrap_or_default(), "stats": e.stats, "attention": e.attention.len()}),
    )
}

#[derive(serde::Deserialize)]
struct StateQuery {
    days: Option<i64>,
    /// true / 1 / yes
    all: Option<String>,
    /// true / 1 / yes: each thread's name, state and where it runs, without its to-dos and events
    brief: Option<String>,
}

/// What the Mac app reads every few seconds: enough to follow new chats and count the ones
/// waiting on you, a small part of the full answer.
const BRIEF_KEYS: &[&str] = &[
    "id",
    "title",
    "app",
    "state",
    "parent",
    "started",
    "started_by",
    "t3_thread",
    "send",
    "last_event_at",
];

fn brief(mut v: Value) -> Value {
    if let Some(ts) = v.get_mut("threads").and_then(Value::as_array_mut) {
        for t in ts {
            if let Some(o) = t.as_object_mut() {
                o.retain(|k, _| BRIEF_KEYS.contains(&k.as_str()));
            }
        }
    }
    v
}

async fn api_state(
    State(s): State<Shared>,
    axum::extract::Query(q): axum::extract::Query<StateQuery>,
) -> Json<Value> {
    let mut e = s.lock().await;
    let days = q.days.unwrap_or(7);
    let yes = |a: &Option<String>| {
        a.as_deref()
            .is_some_and(|a| matches!(a, "true" | "1" | "yes"))
    };
    let all = yes(&q.all);
    let short = yes(&q.brief);
    // the app and the dashboard ask every few seconds; build the answer again only when
    // something changed (or once a minute, for the times in it)
    let key = e.state_key();
    if let Some((k, at, v)) = e.state_cache.get(&(days, all, short))
        && *k == key
        && at.elapsed() < std::time::Duration::from_secs(60)
    {
        return Json(v.clone());
    }
    match mimetic::view::state(&e, days, all) {
        Ok(v) => {
            let mut v = serde_json::to_value(v).unwrap_or_default();
            if short {
                v = brief(v);
            }
            e.state_cache.insert(
                (days, all, short),
                (key, std::time::Instant::now(), v.clone()),
            );
            Json(v)
        }
        Err(err) => Json(json!({"error": err.to_string()})),
    }
}

#[derive(serde::Deserialize)]
struct Watched {
    ids: Vec<String>,
}

async fn api_watched(State(s): State<Shared>, Json(w): Json<Watched>) -> Json<Value> {
    let e = s.lock().await;
    match e.ledger.set_watched(&w.ids) {
        Ok(()) => Json(json!({"watched": w.ids.len()})),
        Err(err) => Json(json!({"error": err.to_string()})),
    }
}

#[derive(serde::Deserialize)]
struct Send {
    id: String,
    on: bool,
}

/// Let Mimetic send its nudge into a chat you attached a drop to, or stop it.
async fn api_send(State(s): State<Shared>, Json(r): Json<Send>) -> Json<Value> {
    let e = s.lock().await;
    match e.ledger.set_sending(&r.id, r.on) {
        Ok(()) => Json(json!({"id": r.id, "send": r.on})),
        Err(err) => Json(json!({"error": err.to_string()})),
    }
}

#[derive(serde::Deserialize)]
struct Change {
    id: String,
    at: String,
    choice: usize,
}

/// Change an answer Mimetic gave for you; the change goes to the agent the next time it stops.
async fn api_decision(State(s): State<Shared>, Json(r): Json<Change>) -> Json<Value> {
    let mut e = s.lock().await;
    match e.change_decision(&r.id, &r.at, r.choice) {
        Ok(line) => Json(json!({"queued": line})),
        Err(err) => Json(json!({"error": err.to_string()})),
    }
}

async fn api_match(
    State(s): State<Shared>,
    Json(req): Json<mimetic::view::MatchRequest>,
) -> Json<Value> {
    let e = s.lock().await;
    match mimetic::view::match_chat(&e, &req) {
        Ok(c) => Json(json!({"candidates": c})),
        Err(err) => Json(json!({"error": err.to_string()})),
    }
}

/// Where chats are saved: the default folders plus each connected account's own, each folder
/// once even when one links to another.
fn roots() -> Vec<(std::path::PathBuf, Harness)> {
    let home = dirs::home_dir().unwrap_or_default();
    let mut all = vec![
        (home.join(".claude/projects"), Harness::Claude),
        (home.join(".codex/sessions"), Harness::Codex),
    ];
    for a in mimetic::providers::load() {
        let h = match a.driver {
            mimetic::judge_cli::Provider::Claude => Harness::Claude,
            mimetic::judge_cli::Provider::Codex => Harness::Codex,
        };
        all.push((a.transcripts(), h));
    }
    let mut seen = std::collections::HashSet::new();
    all.into_iter()
        .filter(|(p, _)| seen.insert(std::fs::canonicalize(p).unwrap_or(p.clone())))
        .collect()
}

/// On start, read transcripts touched in the last MIMETIC_BACKFILL_HOURS (default 48), oldest
/// first, so the app shows your recent threads right away instead of only new activity.
async fn backfill(shared: Shared) {
    let hours: u64 = std::env::var("MIMETIC_BACKFILL_HOURS")
        .ok()
        .and_then(|h| h.parse().ok())
        .unwrap_or(48);
    let cutoff = std::time::SystemTime::now() - std::time::Duration::from_secs(hours * 3600);
    let mut files = Vec::new();
    for (root, h) in roots() {
        walk(&root, &mut |p| {
            if p.extension().is_some_and(|x| x == "jsonl")
                && let Ok(m) = p.metadata().and_then(|m| m.modified())
                && m >= cutoff
            {
                files.push((m, h, p.to_string_lossy().to_string()));
            }
        });
    }
    files.sort_by_key(|f| f.0);
    eprintln!(
        "mimetic: reading {} transcripts from the last {hours} h",
        files.len()
    );
    for (_, h, p) in files {
        let mut e = shared.lock().await;
        if let Err(err) = e.ingest_file(h, &p).await {
            eprintln!("mimetic: {p}: {err:#}");
        }
    }
    eprintln!("mimetic: caught up");
}

/// Refresh T3 Code's thread titles every 30 s. The read happens off the lock; T3's database is
/// large and busy, so it's opened read-only and only the small title query runs.
#[derive(serde::Deserialize)]
struct TodoReq {
    id: i64,
    #[serde(default)]
    done: bool,
    /// "not_a_todo" takes it off the list
    #[serde(default)]
    status: Option<String>,
}

/// You mark a to-do done (or not done). Mimetic's only write is to its own ledger.
async fn api_todo(State(s): State<Shared>, Json(r): Json<TodoReq>) -> Json<Value> {
    let e = s.lock().await;
    let dropping = r.status.as_deref() == Some("not_a_todo");
    let res = if dropping {
        e.ledger.drop_by_you(r.id)
    } else {
        e.ledger.mark_by_you(r.id, r.done)
    };
    match res {
        Ok(thread) => {
            let what = if dropping {
                "not a to-do"
            } else if r.done {
                "done"
            } else {
                "not done"
            };
            let _ = e
                .ledger
                .verdict(&thread, "you_marked", &format!("to-do {} {what}", r.id));
            Json(json!({"ok": true}))
        }
        Err(err) => Json(json!({"error": err.to_string()})),
    }
}

#[derive(serde::Deserialize)]
struct ReviewReq {
    id: String,
}

/// Save your accounts (from Settings).
async fn api_save_providers(Json(list): Json<Vec<mimetic::providers::Account>>) -> Json<Value> {
    match mimetic::providers::save(&list) {
        Ok(()) => Json(mimetic::judge_cli::status().await),
        Err(err) => Json(json!({"error": err.to_string()})),
    }
}

/// Add the Claude Code and Codex accounts T3 Code has (its settings are only read).
async fn api_import_t3() -> Json<Value> {
    let t3 = std::fs::read_to_string(mimetic::providers::t3_settings())
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok());
    let Some(t3) = t3 else {
        return Json(json!({"error": "T3 Code's settings weren't found on this Mac."}));
    };
    let merged = mimetic::providers::merge(
        &mimetic::providers::load(),
        &mimetic::providers::from_t3(&t3),
    );
    match mimetic::providers::save(&merged) {
        Ok(()) => Json(mimetic::judge_cli::status().await),
        Err(err) => Json(json!({"error": err.to_string()})),
    }
}

/// Ask the judge about one thread now.
async fn api_review(State(s): State<Shared>, Json(r): Json<ReviewReq>) -> Json<Value> {
    if mimetic::judge_cli::judge_on().is_none() {
        return Json(
            json!({"error": "No judge: connect a Claude Code or Codex account in Mimetic's Settings and turn the judge on."}),
        );
    }
    match review(&s, &r.id).await {
        Ok(n) => Json(json!({"changed": n})),
        Err(err) => Json(json!({"error": format!("{err:#}")})),
    }
}

async fn review(s: &Shared, id: &str) -> Result<usize> {
    // read each time, so accounts you connect apply without a restart
    let accounts = mimetic::judge_cli::judges(&mimetic::providers::load());
    let mut changed = 0;
    // a sub-agent's brief is read by the judge once: only what it must deliver stays a to-do
    let brief = s.lock().await.brief_prompt(id)?;
    if let Some(prompt) = brief {
        let (answer, by) = mimetic::judge_cli::ask_any(&accounts, &prompt).await?;
        let _ = std::fs::write(
            mimetic::judge_cli::workdir().join(format!("last-brief-{}.txt", short(id))),
            format!("{prompt}\n\n--- ANSWER ---\n{answer}"),
        );
        changed += s.lock().await.apply_brief(id, &answer, by)?;
    }
    // build the question under the lock, ask without it (it takes a while), apply under it
    let Some((prompt, ids)) = s.lock().await.review_prompt(id)? else {
        return Ok(changed);
    };
    let (answer, by) = mimetic::judge_cli::ask_any(&accounts, &prompt).await?;
    // the last question and answer per chat, to see why the judge decided what it did
    let dir = mimetic::judge_cli::workdir();
    let _ = std::fs::write(
        dir.join(format!("last-review-{}.txt", short(id))),
        format!("{prompt}\n\n--- ANSWER ---\n{answer}"),
    );
    let changed = changed + s.lock().await.apply_review(id, &ids, &answer, by)?;
    // claims the judge saw no proof for: look where it may be, without holding up this answer
    tokio::spawn(prove(s.clone(), id.to_string(), accounts));
    Ok(changed)
}

/// The proof pass for a thread's claimed to-dos (see `Engine::proof_prompt`).
async fn prove(s: Shared, id: String, accounts: Vec<mimetic::providers::Account>) {
    // what to ask about, under the lock; the transcripts (some hundreds of MB) read without it
    let job = match s.lock().await.proof_job(&id) {
        Ok(Some(j)) => j,
        Ok(None) => return,
        Err(err) => {
            eprintln!("mimetic: couldn't plan the proof question for {id}: {err:#}");
            return;
        }
    };
    let built = match tokio::task::spawn_blocking(move || mimetic::engine::build_proof(&job)).await
    {
        Ok(b) => b,
        Err(err) => {
            s.lock().await.proof_failed(&id);
            eprintln!("mimetic: couldn't read the transcripts for proof in {id}: {err}");
            return;
        }
    };
    // the lock is let go before the result is looked at
    let started = s.lock().await.start_proof(&id, built);
    let prompt = match started {
        Ok(Some(p)) => p,
        Ok(None) => return,
        Err(err) => {
            s.lock().await.proof_failed(&id);
            eprintln!("mimetic: couldn't start the proof question for {id}: {err:#}");
            return;
        }
    };
    match mimetic::judge_cli::ask_any(&accounts, &prompt).await {
        Ok((answer, by)) => {
            let _ = std::fs::write(
                mimetic::judge_cli::workdir().join(format!("last-proof-{}.txt", short(&id))),
                format!("{prompt}\n\n--- ANSWER ---\n{answer}"),
            );
            match s.lock().await.apply_proof(&id, &answer, by) {
                Ok(n) if n > 0 => eprintln!("mimetic: found proof for {n} claimed to-dos in {id}"),
                Ok(_) => {}
                Err(err) => eprintln!("mimetic: couldn't apply the proof answer for {id}: {err:#}"),
            }
        }
        Err(err) => {
            s.lock().await.proof_failed(&id);
            eprintln!("mimetic: the judge couldn't look for proof in {id}: {err:#}");
        }
    }
}

async fn t3_titles(shared: Shared) {
    loop {
        let map = tokio::task::spawn_blocking(mimetic::t3::load)
            .await
            .unwrap_or_default();
        let mut e = shared.lock().await;
        if !map.is_empty() && map != e.t3 {
            e.t3 = map;
            e.t3_gen += 1;
        }
        // sub-agents of your chats whose brief was read before it counted
        if let Ok(n) = e.catch_up().await
            && n > 0
        {
            eprintln!("mimetic: read {n} sub-agents again for their briefs");
        }
        // nudges held while you were in the chat, now that you've stepped away
        let due: Vec<(String, mimetic::engine::Nudge)> = e
            .due_held()
            .unwrap_or_else(|err| {
                eprintln!("mimetic: couldn't check held nudges: {err:#}");
                Vec::new()
            })
            .into_iter()
            .filter_map(|n| Some((e.t3.get(&n.thread)?.thread_id.clone(), n)))
            .collect();
        drop(e);
        for (tid, n) in due {
            eprintln!(
                "mimetic: nudged {} (held while you were here): {}",
                n.thread, n.draft
            );
            let err = match mimetic::t3::send(&tid, &n.message()).await {
                Ok(_) => None,
                Err(err) => {
                    eprintln!("mimetic: couldn't send through T3 Code: {err:#}");
                    Some(format!("{err:#}"))
                }
            };
            let mut e = shared.lock().await;
            if let Err(err) = e.sent_held(&n, &tid, err) {
                eprintln!("mimetic: couldn't record the held nudge: {err:#}");
            }
        }
        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
    }
}

fn walk(dir: &std::path::Path, f: &mut dyn FnMut(&std::path::Path)) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_dir() {
            walk(&p, f);
        } else {
            f(&p);
        }
    }
}

async fn healthy(c: &reqwest::Client, base: &str) -> bool {
    c.get(format!("{base}/health"))
        .send()
        .await
        .map(|r| r.status().is_success())
        .unwrap_or(false)
}

async fn app() -> Result<()> {
    let base = format!("http://127.0.0.1:{}", mimetic::port());
    let c = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(2))
        .build()?;
    if !healthy(&c, &base).await {
        let log = dirs::home_dir()
            .map(|h| {
                if cfg!(target_os = "macos") {
                    h.join("Library/Logs/mimetic.log")
                } else {
                    h.join(".mimetic.log")
                }
            })
            .unwrap_or_else(|| std::env::temp_dir().join("mimetic.log"));
        if let Some(d) = log.parent() {
            std::fs::create_dir_all(d)?;
        }
        let out = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log)?;
        std::process::Command::new(std::env::current_exe()?)
            .arg("daemon")
            .stdin(std::process::Stdio::null())
            .stdout(out.try_clone()?)
            .stderr(out)
            .spawn()?;
        eprintln!("mimetic: started the daemon (log: {})", log.display());
        let mut up = false;
        for _ in 0..50 {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            if healthy(&c, &base).await {
                up = true;
                break;
            }
        }
        if !up {
            bail!("the daemon didn't start; see {}", log.display());
        }
    }
    open_window(&base);
    println!("Mimetic is at {base}");
    Ok(())
}

/// A chromeless window when Chrome, Edge, Brave or Arc is installed, else the default browser.
fn open_window(url: &str) {
    let app_arg = format!("--app={url}");
    if cfg!(target_os = "macos") {
        for b in [
            "Google Chrome",
            "Microsoft Edge",
            "Brave Browser",
            "Chromium",
        ] {
            let ok = std::process::Command::new("open")
                .args(["-na", b, "--args", &app_arg, "--window-size=1180,820"])
                .status()
                .is_ok_and(|s| s.success());
            if ok {
                return;
            }
        }
        let _ = std::process::Command::new("open").arg(url).status();
    } else {
        let _ = std::process::Command::new("xdg-open").arg(url).status();
    }
}

fn reset(yes: bool) -> Result<()> {
    let path = mimetic::db_path();
    if !yes {
        println!(
            "This deletes {} (to-dos, proof, verdicts). Run again with --yes to do it. Stop the daemon first.",
            path.display()
        );
        return Ok(());
    }
    for suffix in ["", "-wal", "-shm"] {
        let p = std::path::PathBuf::from(format!("{}{suffix}", path.display()));
        if p.exists() {
            std::fs::remove_file(&p)?;
        }
    }
    println!(
        "Deleted {}. The next daemon start reads your recent threads again.",
        path.display()
    );
    Ok(())
}

fn spawn_watcher(shared: Shared) -> Result<()> {
    let roots = roots();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(Harness, String)>();
    let mut watchers = Vec::new();
    for (root, harness) in roots {
        if !root.exists() {
            continue;
        }
        let tx = tx.clone();
        let mut w = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            if let Ok(ev) = res
                && matches!(
                    ev.kind,
                    notify::EventKind::Modify(_) | notify::EventKind::Create(_)
                )
            {
                for p in ev.paths {
                    if p.extension().is_some_and(|x| x == "jsonl") {
                        let _ = tx.send((harness, p.to_string_lossy().to_string()));
                    }
                }
            }
        })?;
        w.watch(&root, RecursiveMode::Recursive)?;
        eprintln!("mimetic: watching {}", root.display());
        watchers.push(w);
    }
    tokio::spawn(async move {
        let _keep = watchers;
        while let Some((h, p)) = rx.recv().await {
            let mut e = shared.lock().await;
            if let Err(err) = e.ingest_file(h, &p).await {
                eprintln!("mimetic: {p}: {err:#}");
            }
        }
    });
    Ok(())
}

/// How long a Stop hook waits for the daemon, in seconds: under the hook's own timeout.
const STOP_WAIT: u64 = 80;
const _: () = assert!(STOP_WAIT < mimetic::hooks::STOP_HOOK_TIMEOUT);
/// How long the judge may take at a stop before the agent is let go unchecked.
const JUDGE_AT_STOP: u64 = 70;
const _: () = assert!(JUDGE_AT_STOP + mimetic::t3::SEND_WAIT < STOP_WAIT);

/// Never fails: if the daemon is down, the hook is a no-op. It waits for the daemon only at a
/// Stop, where the answer can be a nudge you let Mimetic send into that chat.
async fn hook(harness: &str) {
    let mut input = String::new();
    let _ = std::io::stdin().read_to_string(&mut input);
    let mut reply = None;
    if let Ok(body) = serde_json::from_str::<Value>(&input) {
        let stop = body.get("hook_event_name").and_then(Value::as_str) == Some("Stop");
        let client = reqwest::Client::builder()
            .no_proxy()
            // Claude Code and Codex stop a hook after the 10 s Mimetic installs it with, so answer
            // within that or the nudge is lost
            .timeout(std::time::Duration::from_secs(if stop {
                STOP_WAIT
            } else {
                3
            }))
            .build();
        if let Ok(c) = client
            && let Ok(r) = c
                .post(format!(
                    "http://127.0.0.1:{}/hook/{harness}",
                    mimetic::port()
                ))
                .json(&body)
                .send()
                .await
            && let Ok(v) = r.json::<Value>().await
        {
            reply = v.get("reply").filter(|r| r.is_object()).cloned();
        }
    }
    // Claude Code and Codex both read {"decision":"block","reason":…} from a Stop hook as "keep
    // going with this". Codex expects JSON from a Stop hook that exits 0; {} means "carry on".
    match reply {
        Some(r) => println!("{r}"),
        None if harness == "codex" => println!("{{}}"),
        None => {}
    }
}

fn status(as_json: bool) -> Result<()> {
    let path = mimetic::db_path();
    if !path.exists() {
        bail!(
            "no ledger yet at {}. Start `mimetic daemon` and use Claude Code or Codex.",
            path.display()
        );
    }
    let threads = Ledger::open(&path)?.threads()?;
    if as_json {
        println!("{}", serde_json::to_string_pretty(&threads)?);
    } else {
        print_threads(&threads);
    }
    Ok(())
}

fn print_threads(threads: &[Thread]) {
    if threads.is_empty() {
        println!("No threads yet.");
    }
    for t in threads {
        let done = t.todos.iter().filter(|x| x.status == "done").count();
        println!(
            "\n● {} · {} · {} · {} of {} done",
            short(&t.id),
            t.harness,
            t.cwd.as_deref().unwrap_or("?"),
            done,
            t.todos.len()
        );
        println!("  state: {}", t.state);
        for x in &t.todos {
            let mark = match x.status.as_str() {
                "done" => "✓",
                "claimed" => "~",
                _ => " ",
            };
            println!("  [{mark}] {}", x.text);
            for e in &x.evidence {
                let (label, note) = match e.note.strip_prefix(mimetic::engine::WAITING_MARK) {
                    Some(n) => ("needs you", n),
                    None => (
                        "proof",
                        e.note.trim_start_matches(mimetic::engine::PROOF_MARK),
                    ),
                };
                println!(
                    "        {label}: {note}  ({}:{})",
                    file_name(&e.at.path),
                    e.at.line
                );
            }
        }
        if let Some(v) = t.verdicts.last() {
            println!("  last verdict: {} · {}", v.kind, v.detail);
        }
    }
}

async fn ingest(path: &str, harness: Option<String>, dry: bool, stop: bool) -> Result<()> {
    let harness = match harness {
        Some(h) => Harness::parse(&h)
            .ok_or_else(|| anyhow::anyhow!("--harness must be claude or codex"))?,
        None => transcript::detect(path)
            .ok_or_else(|| anyhow::anyhow!("can't tell the harness; pass --harness"))?,
    };
    let ledger = if dry {
        Ledger::memory()?
    } else {
        Ledger::open(&mimetic::db_path())?
    };
    let mut e = Engine::new(ledger, Extractor::from_env(), Judge::from_env());
    let n = e.ingest_file(harness, path).await?;
    eprintln!(
        "mimetic: {n} events · to-dos by {} · triage by {}",
        e.extractor.name(),
        e.judge.name()
    );
    eprintln!(
        "mimetic: forgot {} · held briefly {} · kept {}",
        e.stats.dropped, e.stats.attended, e.stats.kept
    );
    if stop {
        let ids: Vec<String> = e.ledger.thread_ids()?;
        for id in ids {
            match e.on_stop(&id)? {
                Some(n) => println!("\nWould say as you in {}: \"{}\"", short(&id), n.draft),
                None => println!(
                    "\n{}: nothing new to say (all done, no to-dos, or already said).",
                    short(&id)
                ),
            }
        }
    }
    print_threads(&e.ledger.threads()?);
    Ok(())
}

fn install(apply: bool) -> Result<()> {
    let home = dirs::home_dir().ok_or_else(|| anyhow::anyhow!("no home directory"))?;
    let exe = std::env::current_exe()?.to_string_lossy().to_string();
    for p in hooks::plan(&home, &exe)? {
        if p.before == p.after {
            println!("{}: already set up", p.path.display());
            continue;
        }
        if apply {
            hooks::apply(&p)?;
            println!("{}: updated (backup saved as .json.bak)", p.path.display());
        } else {
            println!(
                "Would write {}:\n{}\n",
                p.path.display(),
                serde_json::to_string_pretty(&p.after)?
            );
        }
    }
    if !apply {
        println!(
            "Dry run. Re-run with --apply to write these. Codex will ask you to trust the new hook in /hooks."
        );
    }
    Ok(())
}

fn short(id: &str) -> String {
    id.chars().take(8).collect()
}

fn file_name(p: &str) -> String {
    std::path::Path::new(p)
        .file_name()
        .map(|f| f.to_string_lossy().to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod brief_tests {
    use super::*;

    #[test]
    fn the_brief_answer_keeps_only_what_the_app_reads() {
        let v = json!({"mode": {}, "threads": [{
            "id": "a", "title": "Fix the login page", "app": "T3 Code", "state": "needs_you",
            "todos": [{"text": "fix it"}], "seen": [{"text": "a long event"}], "why": "it asked you"
        }]});
        let b = brief(v);
        let t = &b["threads"][0];
        assert_eq!(t["title"], "Fix the login page");
        assert_eq!(t["state"], "needs_you");
        assert!(t.get("todos").is_none() && t.get("seen").is_none() && t.get("why").is_none());
        assert!(b.get("mode").is_some());
    }
}
