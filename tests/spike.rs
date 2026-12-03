use mimetic::{engine::Engine, extract::Extractor, ledger::Ledger, model::Harness, triage::Judge};

fn engine() -> Engine {
    Engine::new(Ledger::memory().unwrap(), Extractor::Heuristic, Judge::Heuristic)
}

fn fixture(name: &str) -> String {
    format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))
}

#[tokio::test]
async fn claude_thread_gets_todos_proof_and_a_nudge() {
    let mut e = engine();
    e.ingest_file(Harness::Claude, &fixture("claude.jsonl")).await.unwrap();
    let t = &e.ledger.threads().unwrap()[0];
    assert_eq!(t.id, "5f1c2b7e-claude-sample");
    let texts: Vec<&str> = t.todos.iter().map(|x| x.text.as_str()).collect();
    assert!(texts.contains(&"Tests for the webhook handler"), "{texts:?}");
    assert!(!texts.iter().any(|x| x.contains("/clear")), "injected command became a to-do");

    // a passing test run is proof; the agent's "All done!" alone is not
    let tests = t.todos.iter().find(|x| x.text == "Tests for the webhook handler").unwrap();
    assert_eq!(tests.status, "done");
    assert_eq!(tests.evidence[0].at.line, 6);
    let pr = t.todos.iter().find(|x| x.text == "Open a PR when green").unwrap();
    assert_ne!(pr.status, "done");

    let nudge = e.on_stop(&t.id).unwrap().expect("should want to nudge");
    assert!(nudge.draft.contains("open a PR when green"), "{}", nudge.draft);
    assert!(nudge.draft.starts_with("nice."));
}

#[tokio::test]
async fn codex_rollout_is_read_and_env_context_is_ignored() {
    let mut e = engine();
    e.ingest_file(Harness::Codex, &fixture("codex.jsonl")).await.unwrap();
    let t = &e.ledger.threads().unwrap()[0];
    assert_eq!(t.id, "019a-codex-sample");
    assert_eq!(t.cwd.as_deref(), Some("/Users/you/acme/api"));
    let texts: Vec<&str> = t.todos.iter().map(|x| x.text.as_str()).collect();
    assert_eq!(texts, vec!["Migrate the auth tests to vitest, keep coverage >= 85%", "Delete the jest config"]);
    assert_eq!(t.todos[0].status, "done");
    assert_eq!(t.todos[1].status, "open");
}

#[tokio::test]
async fn reingest_only_reads_new_lines() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("t.jsonl");
    let src = std::fs::read_to_string(fixture("claude.jsonl")).unwrap();
    let lines: Vec<&str> = src.lines().collect();
    std::fs::write(&p, lines[..3].join("\n") + "\n").unwrap();
    let mut e = engine();
    let path = p.to_string_lossy().to_string();
    e.ingest_file(Harness::Claude, &path).await.unwrap();
    let before = e.ledger.todos("5f1c2b7e-claude-sample").unwrap().len();
    // append the rest, plus a half-written line that must wait
    std::fs::write(&p, src.clone() + "{\"type\":\"user\",\"mess").unwrap();
    e.ingest_file(Harness::Claude, &path).await.unwrap();
    let todos = e.ledger.todos("5f1c2b7e-claude-sample").unwrap();
    assert_eq!(todos.len(), before, "the prompt must not be extracted twice");
    assert_eq!(todos.iter().filter(|t| t.status == "done").count(), 1);
    let (_, lines_read) = e.ledger.offset(&path).unwrap();
    assert_eq!(lines_read, 7);
}

#[tokio::test]
async fn stop_hook_payload_triggers_a_verdict() {
    let mut e = engine();
    let payload = serde_json::json!({
        "session_id": "5f1c2b7e-claude-sample",
        "hook_event_name": "Stop",
        "transcript_path": fixture("claude.jsonl"),
        "cwd": "/Users/you/acme/web",
        "stop_hook_active": false
    });
    let n = e.on_hook(Harness::Claude, &payload).await.unwrap();
    assert!(n.is_some());
    let t = &e.ledger.threads().unwrap()[0];
    assert_eq!(t.state, "would_nudge");
    assert_eq!(t.verdicts.last().unwrap().kind, "would_nudge");
}
