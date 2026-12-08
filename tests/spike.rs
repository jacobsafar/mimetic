use mimetic::{engine::Engine, extract::Extractor, ledger::Ledger, model::Harness, triage::Judge};

fn engine() -> Engine {
    Engine::new(
        Ledger::memory().unwrap(),
        Extractor::Heuristic,
        Judge::Heuristic,
    )
}

fn fixture(name: &str) -> String {
    format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))
}

#[tokio::test]
async fn claude_thread_gets_todos_proof_and_a_nudge() {
    let mut e = engine();
    e.ingest_file(Harness::Claude, &fixture("claude.jsonl"))
        .await
        .unwrap();
    let t = &e.ledger.threads().unwrap()[0];
    assert_eq!(t.id, "5f1c2b7e-claude-sample");
    let texts: Vec<&str> = t.todos.iter().map(|x| x.text.as_str()).collect();
    assert!(
        texts.contains(&"Tests for the webhook handler"),
        "{texts:?}"
    );
    assert!(
        !texts.iter().any(|x| x.contains("/clear")),
        "injected command became a to-do"
    );

    // a passing test run is proof; the agent's "All done!" alone is not
    let tests = t
        .todos
        .iter()
        .find(|x| x.text == "Tests for the webhook handler")
        .unwrap();
    assert_eq!(tests.status, "done");
    assert_eq!(tests.evidence[0].at.line, 6);
    let pr = t
        .todos
        .iter()
        .find(|x| x.text == "Open a PR when green")
        .unwrap();
    assert_ne!(pr.status, "done");

    let nudge = e.on_stop(&t.id).unwrap().expect("should want to nudge");
    assert!(
        nudge.remaining.iter().any(|r| r == "Open a PR when green"),
        "{:?}",
        nudge.remaining
    );
    // every open to-do is named, none left to "and 2 more"
    for r in &nudge.remaining {
        let first = r.chars().next().unwrap().to_lowercase().to_string();
        let rest: String = r.chars().skip(1).collect();
        assert!(
            nudge.draft.contains(&format!("- {first}{rest}")),
            "{r}: {}",
            nudge.draft
        );
    }
    assert!(
        !nudge.draft.contains("more from my messages"),
        "{}",
        nudge.draft
    );
    // a question, not a verdict: Mimetic may have missed the proof
    assert!(
        nudge.draft.starts_with("did these get done?\n- "),
        "{}",
        nudge.draft
    );
}

#[tokio::test]
async fn codex_rollout_is_read_and_env_context_is_ignored() {
    let mut e = engine();
    e.ingest_file(Harness::Codex, &fixture("codex.jsonl"))
        .await
        .unwrap();
    let t = &e.ledger.threads().unwrap()[0];
    assert_eq!(t.id, "019a-codex-sample");
    assert_eq!(t.cwd.as_deref(), Some("/Users/you/acme/swing-api"));
    let texts: Vec<&str> = t.todos.iter().map(|x| x.text.as_str()).collect();
    assert_eq!(
        texts,
        vec![
            "Migrate the auth tests to vitest, keep coverage >= 85%",
            "Delete the jest config"
        ]
    );
    assert_eq!(t.todos[0].status, "done");
    assert_eq!(t.todos[1].status, "open");
}

#[tokio::test]
async fn reingest_only_reads_new_lines() {
    let dir = tempfile::tempdir().unwrap();
    // the ledger keeps a file's real path; macOS's temp folder is a link (/var -> /private/var)
    let p = std::fs::canonicalize(dir.path()).unwrap().join("t.jsonl");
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
    assert_eq!(
        todos.len(),
        before,
        "the prompt must not be extracted twice"
    );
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

#[tokio::test]
async fn an_agents_brief_gives_that_thread_its_todos_not_you() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("sub.jsonl");
    let brief = "[T3 Code: the agent in T3 thread Sprout Game sent this message, not the user.] Draw the sprout tiles. Do NOT commit. Stash your work, then reset.";
    let line = serde_json::json!({"type":"user","sessionId":"sub-1","cwd":"/Users/you/.t3/scratch/x","timestamp":"2026-12-02T10:00:00Z","message":{"role":"user","content":brief}});
    std::fs::write(&p, line.to_string() + "\n").unwrap();
    let mut e = engine();
    e.ingest_file(Harness::Claude, &p.to_string_lossy())
        .await
        .unwrap();
    let t = &e.ledger.threads().unwrap()[0];
    // what the agent asked for is the sub-agent's to-do list; the thread is marked as the agent's
    let texts: Vec<&str> = t.todos.iter().map(|x| x.text.as_str()).collect();
    assert_eq!(texts, vec!["Draw the sprout tiles"], "{texts:?}");
    assert_eq!(t.origin, "agent");
    assert_eq!(t.title.as_deref(), Some("Draw the sprout tiles"));
    assert_eq!(e.seen["sub-1"][0].verdict, "to-dos");
    // and it never shows up when you pick a chat to drop on
    let req = mimetic::view::MatchRequest {
        texts: vec!["Draw the sprout tiles".into()],
        window_title: String::new(),
        app: String::new(),
    };
    assert!(mimetic::view::match_chat(&e, &req).unwrap().is_empty());
}

#[tokio::test]
async fn edits_are_not_proof_of_unrelated_todos() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("t.jsonl");
    let lines = [
        serde_json::json!({"type":"user","sessionId":"s2","timestamp":"2026-12-02T10:00:00Z","message":{"role":"user","content":"Add a settings screen. Fix the login crash."}}),
        serde_json::json!({"type":"assistant","sessionId":"s2","message":{"role":"assistant","content":[{"type":"tool_use","id":"a","name":"Bash","input":{"command":"sed -i s/foo/bar/ settings.ts"}}]}}),
        serde_json::json!({"type":"user","sessionId":"s2","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"a","content":"settings screen 3 passed"}]}}),
    ];
    std::fs::write(
        &p,
        lines
            .iter()
            .map(|l| l.to_string())
            .collect::<Vec<_>>()
            .join("\n")
            + "\n",
    )
    .unwrap();
    let mut e = engine();
    e.ingest_file(Harness::Claude, &p.to_string_lossy())
        .await
        .unwrap();
    let todos = e.ledger.todos("s2").unwrap();
    assert_eq!(todos.len(), 2);
    assert!(
        todos.iter().all(|t| t.status != "done"),
        "a sed edit is not a check: {todos:?}"
    );
}

#[tokio::test]
async fn codex_reads_message_items_and_legacy_rollouts() {
    let dir = tempfile::tempdir().unwrap();
    // current shape, with the user's words only as a response_item message (and duplicated)
    let p = dir
        .path()
        .join("rollout-2026-11-03T10-00-00-0199aaaa-bbbb-cccc-dddd-eeeeffff0000.jsonl");
    let msg = serde_json::json!({"type":"message","role":"user","content":[{"type":"input_text","text":"fix the flaky login test"}]});
    let lines = [
        serde_json::json!({"timestamp":"t","type":"response_item","payload":msg}),
        serde_json::json!({"timestamp":"t","type":"event_msg","payload":{"type":"user_message","message":"fix the flaky login test"}}),
        serde_json::json!({"timestamp":"t","type":"response_item","payload":{"type":"function_call_output","call_id":"c","output":"Exit code: 1\nOutput:\nboom"}}),
    ];
    std::fs::write(
        &p,
        lines
            .iter()
            .map(|l| l.to_string())
            .collect::<Vec<_>>()
            .join("\n")
            + "\n",
    )
    .unwrap();
    let mut e = engine();
    let n = e
        .ingest_file(Harness::Codex, &p.to_string_lossy())
        .await
        .unwrap();
    assert_eq!(n, 2, "one prompt (deduplicated) and one result");
    let t = &e.ledger.threads().unwrap()[0];
    assert_eq!(t.id, "0199aaaa-bbbb-cccc-dddd-eeeeffff0000");
    assert_eq!(t.todos.len(), 1);
    assert_eq!(e.seen[&t.id][1].verdict, "failed");

    // legacy: header line then bare items
    let p = dir.path().join("rollout-old.jsonl");
    let lines = [
        serde_json::json!({"id":"legacy-1","timestamp":"t","instructions":""}),
        serde_json::json!({"type":"message","role":"user","content":[{"type":"input_text","text":"add dark mode"}]}),
    ];
    std::fs::write(
        &p,
        lines
            .iter()
            .map(|l| l.to_string())
            .collect::<Vec<_>>()
            .join("\n")
            + "\n",
    )
    .unwrap();
    let mut e = engine();
    e.ingest_file(Harness::Codex, &p.to_string_lossy())
        .await
        .unwrap();
    assert_eq!(e.ledger.todos("legacy-1").unwrap().len(), 1);
}

#[test]
fn reads_t3_titles_and_subagents() {
    let db = rusqlite::Connection::open_in_memory().unwrap();
    db.execute_batch(r#"
        CREATE TABLE orchestration_v2_projection_threads(thread_id TEXT, project_id TEXT, title TEXT, archived_at TEXT, deleted_at TEXT, payload_json TEXT, updated_at TEXT, created_at TEXT);
        CREATE TABLE orchestration_v2_projection_provider_threads(provider_thread_id TEXT, thread_id TEXT, payload_json TEXT);
        CREATE TABLE projection_projects(project_id TEXT, title TEXT);
        INSERT INTO projection_projects VALUES('p1','No project');
        INSERT INTO orchestration_v2_projection_threads VALUES('t1','p1','New Personal Project Kickoff',NULL,NULL,'{"lineage":{},"lastVisitedAt":"2026-12-04T00:03:00Z","createdBy":"user"}','2026-12-04','2026-12-03T23:00:00.000Z');
        INSERT INTO orchestration_v2_projection_threads VALUES('t4','p1','Launched by an agent',NULL,NULL,'{"lineage":{},"createdBy":"agent","creationSource":"mcp"}','2026-12-04','2026-12-04T01:00:00.000Z');
        INSERT INTO orchestration_v2_projection_provider_threads VALUES('e','t4','{"nativeThreadRef":{"driver":"claudeAgent","nativeId":"sess-4"}}');
        INSERT INTO orchestration_v2_projection_threads VALUES('t2','p1','Art: glass + cloth',NULL,NULL,'{"lineage":{"relationshipToParent":"subagent","parentThreadId":"t1"}}','2026-12-03','2026-12-03T23:30:00.000Z');
        INSERT INTO orchestration_v2_projection_threads VALUES('t3','p1','Gone',NULL,'2026-01-01',NULL,NULL,NULL);
        INSERT INTO orchestration_v2_projection_provider_threads VALUES('a','t1','{"nativeThreadRef":{"driver":"claudeAgent","nativeId":"sess-1"}}');
        INSERT INTO orchestration_v2_projection_provider_threads VALUES('b','t1','{"nativeThreadRef":{"driver":"antigravity","nativeId":"other"}}');
        INSERT INTO orchestration_v2_projection_provider_threads VALUES('c','t2','{"nativeThreadRef":{"driver":"claudeAgent","nativeId":"sess-2"}}');
        INSERT INTO orchestration_v2_projection_provider_threads VALUES('d','t3','{"nativeThreadRef":{"driver":"claudeAgent","nativeId":"sess-3"}}');
    "#).unwrap();
    let m = mimetic::t3::read_from(&db).unwrap();
    assert_eq!(m.len(), 3);
    assert_eq!(m["sess-1"].title, "New Personal Project Kickoff");
    assert!(!m["sess-1"].subagent);
    assert!(m["sess-2"].subagent);
    assert_eq!(m["sess-2"].parent.as_deref(), Some("t1"));
    assert_eq!(
        m["sess-1"].last_visited.as_deref(),
        Some("2026-12-04T00:03:00Z")
    );
    assert_eq!(m["sess-2"].last_visited.as_deref(), Some("2026-12-03"));
    assert_eq!(
        m["sess-1"].created.as_deref(),
        Some("2026-12-03T23:00:00.000Z")
    );
    assert_eq!(m["sess-1"].created_by.as_deref(), Some("user"));
    // a thread an agent launched through T3's tools has no lineage, but isn't yours
    assert_eq!(m["sess-4"].created_by.as_deref(), Some("agent"));
    assert!(!m["sess-4"].subagent);
}

#[tokio::test]
async fn t3_title_wins_and_exact_sidebar_text_matches() {
    let mut e = engine();
    e.ingest_file(Harness::Claude, &fixture("claude.jsonl"))
        .await
        .unwrap();
    e.t3.insert(
        "5f1c2b7e-claude-sample".into(),
        mimetic::t3::T3Thread {
            thread_id: "t1".into(),
            title: "Billing kickoff".into(),
            project: Some("web".into()),
            subagent: false,
            parent: None,
            archived: false,
            settled: false,
            last_visited: None,
            created: None,
            created_by: None,
        },
    );
    let st = mimetic::view::state(&e, 9999, true).unwrap();
    assert_eq!(st.threads[0].title, "Billing kickoff");
    assert_eq!(st.threads[0].app, "T3 Code");
    let req = mimetic::view::MatchRequest {
        texts: vec!["Billing kickoff".into()],
        window_title: "T3 Code".into(),
        app: "T3 Code".into(),
    };
    let c = mimetic::view::match_chat(&e, &req).unwrap();
    assert!(c[0].score >= 2.0, "{}", c[0].score);
    // a sidebar too narrow for the whole title cuts it short
    e.t3.get_mut("5f1c2b7e-claude-sample").unwrap().title =
        "Billing kickoff for the web app".into();
    for row in [
        "Billing kickoff for th…",
        "Billing kickoff for th...",
        "Billing kickoff for th",
    ] {
        let req = mimetic::view::MatchRequest {
            texts: vec![row.into()],
            window_title: "T3 Code".into(),
            app: "T3 Code".into(),
        };
        let c = mimetic::view::match_chat(&e, &req).unwrap();
        assert!(c[0].score >= 2.0, "{row}: {}", c[0].score);
    }
}

#[tokio::test]
async fn a_drop_on_t3_lists_only_t3_threads_most_recently_opened_first() {
    let mut e = engine();
    e.ingest_file(Harness::Claude, &fixture("claude.jsonl"))
        .await
        .unwrap();
    e.ingest_file(Harness::Codex, &fixture("codex.jsonl"))
        .await
        .unwrap();
    let t = |title: &str, at: &str| mimetic::t3::T3Thread {
        thread_id: title.into(),
        title: title.into(),
        project: None,
        subagent: false,
        parent: None,
        archived: false,
        settled: false,
        last_visited: Some(at.into()),
        created: None,
        created_by: None,
    };
    e.t3.insert(
        "5f1c2b7e-claude-sample".into(),
        t("Older", "2026-12-01T00:00:00Z"),
    );
    e.t3.insert(
        "019a-codex-sample".into(),
        t("Open now", "2026-12-04T00:00:00Z"),
    );
    let req = mimetic::view::MatchRequest {
        texts: vec![],
        window_title: String::new(),
        app: "T3 Code".into(),
    };
    let c = mimetic::view::match_chat(&e, &req).unwrap();
    assert_eq!(
        c.iter().map(|x| x.title.as_str()).collect::<Vec<_>>(),
        vec!["Open now", "Older"]
    );
}

#[test]
fn coordinator_notes_are_relayed_not_yours() {
    assert!(mimetic::transcript::is_relayed(
        "The note below was written by the coordinator session, not typed by a person. Fix the export."
    ));
    assert!(mimetic::transcript::is_relayed(
        "<coordinator-relay><note>Do it</note></coordinator-relay>"
    ));
    assert!(!mimetic::transcript::is_relayed("Fix the export button"));
}

#[test]
fn harness_notes_in_your_seat_are_never_your_asks() {
    use mimetic::model::EventKind;
    use mimetic::transcript::user_kind;
    // not yours at all
    for t in [
        "Update on pull request #12 (https://github.com/you/acme/pull/12), which T3 Code is watching for you:\n- Checks failed\n\nLook into each item and act on it as your task requires.",
        "Pull request #12 (https://github.com/you/acme/pull/12) was merged into main by you as 1a2b3c4, so T3 Code stopped watching it.",
        "Continue where you left off. The other Claude account hit its usage limit, so this session was moved to this account; pick up the last task.",
        "<scheduled-task name=\"daily\" file=\"/Users/you/.claude/scheduled-tasks/daily/SKILL.md\">\nAdd a summary of yesterday.\n</scheduled-task>",
        "<ci-monitor-event>A check failed on PR #3. Fix the lint error.</ci-monitor-event>",
        "<artifact-content-authored-by-others/>\nUpdate the page.",
        // a task T3 Code delegated, reporting back
        "Delegated task node:delegated-task:command%3Amcp%3Aabc\n\nAdd a dark mode toggle.",
        "[Image: original 1320x2868, displayed at 921x2000. Multiply coordinates by 1.43 to map to original image.]",
        "[Image #1]\n[Image #2]",
        // a skill run with nothing typed after the command
        "Base directory for this skill: /Users/you/acme/.claude/skills/verify\n\n# Verify\nRun the tests and fix what fails.",
    ] {
        assert!(user_kind(t).is_none(), "taken as yours: {t}");
    }
    // another agent's words: kept as relayed, never your to-dos
    for t in [
        "Another Claude session sent a message:\n<cross-session-message from=\"uds:/tmp/x.sock\">Add tests for the parser</cross-session-message>",
        "<relay from=\"coordinator\" session=\"s1\">Add the export button.</relay>",
    ] {
        assert!(
            matches!(user_kind(t), Some(EventKind::Relayed { .. })),
            "taken as yours: {t}"
        );
    }
    // a pasted image doesn't hide what you wrote with it, on its line or the next; nor does a
    // skill's instructions hide what you typed after the command
    for (t, yours) in [
        (
            "[Image #1]\nmake the header sticky",
            "make the header sticky",
        ),
        (
            "[Image #1] the header overlaps, fix it",
            "the header overlaps, fix it",
        ),
        (
            "[Image #1]\n[Image #2] make these match",
            "make these match",
        ),
        (
            "<system-reminder>x</system-reminder>[Image #1] fix the padding",
            "fix the padding",
        ),
        (
            "Base directory for this skill: /Users/you/acme/.claude/skills/ship\n\n# Ship\nOpen a PR and merge it.\n\nARGUMENTS: add the export button",
            "add the export button",
        ),
        // the harness's arguments line comes last; one in the skill's own text isn't it
        (
            "Base directory for this skill: /x\n\nUsage:\nARGUMENTS: the ticket id\nDo it.\n\nARGUMENTS: add export",
            "add export",
        ),
    ] {
        match user_kind(t) {
            Some(EventKind::UserPrompt { text }) => assert_eq!(text, yours),
            other => panic!("{t}: {other:?}"),
        }
    }
    // another agent's message, without its wrapping
    assert_eq!(
        mimetic::engine::strip_relay_tag(
            "Another Claude session sent a message:\n<cross-session-message from=\"uds:/tmp/x.sock\">Add tests for the parser</cross-session-message>"
        ),
        "Add tests for the parser"
    );
    assert_eq!(
        mimetic::engine::strip_relay_tag(
            "<relay from=\"coordinator\">Add the export button.</relay>"
        ),
        "Add the export button."
    );
    for (t, under) in [
        (
            "Another Claude session sent a message: add tests for the parser",
            "add tests for the parser",
        ),
        (
            "<agent-message from=\"a->b\">Add tests</agent-message>",
            "Add tests",
        ),
        ("<relayed-x>hi", "<relayed-x>hi"),
        (
            "Another Claude session sent a message: add tests\nand docs",
            "add tests\nand docs",
        ),
    ] {
        assert_eq!(mimetic::engine::strip_relay_tag(t), under);
    }
    assert!(matches!(
        user_kind("Fix the export button"),
        Some(EventKind::UserPrompt { .. })
    ));
}

#[tokio::test]
async fn an_old_ledger_is_rechecked_and_the_feed_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ledger.db");
    let at = mimetic::model::Pointer {
        path: "x.jsonl".into(),
        line: 1,
    };
    {
        let l = Ledger::open(&db).unwrap();
        let pid = l
            .add_prompt(
                "t",
                "create mode 100644 firebase.json\nbuild to my phone",
                &at,
            )
            .unwrap();
        l.add_todo("t", pid, "Create mode 100644 firebase.json")
            .unwrap();
        let keep = l.add_todo("t", pid, "Build to my phone").unwrap();
        l.mark(
            keep,
            "claimed",
            Some(mimetic::ledger::Evidence {
                note: "claimed: plants are just money".into(),
                at: at.clone(),
            }),
        )
        .unwrap();
        l.add_seen(
            "t",
            None,
            1,
            "user_prompt",
            "build to my phone",
            "to-dos",
            None,
            200,
        )
        .unwrap();
    }
    let e = Engine::new(
        Ledger::open(&db).unwrap(),
        Extractor::Heuristic,
        Judge::Heuristic,
    );
    let todos = e.ledger.todos("t").unwrap();
    assert_eq!(todos.len(), 1, "{todos:?}");
    assert_eq!(
        (todos[0].text.as_str(), todos[0].status.as_str()),
        ("Build to my phone", "open")
    );
    assert_eq!(e.seen["t"][0].verdict, "to-dos");
}

#[tokio::test]
async fn the_judges_answer_replaces_the_guesswork() {
    let mut e = engine();
    e.ingest_file(Harness::Claude, &fixture("claude.jsonl"))
        .await
        .unwrap();
    let id = e.ledger.threads().unwrap()[0].id.clone();
    let (prompt, ids) = e.review_prompt(&id).unwrap().expect("something to judge");
    assert!(
        prompt.contains("TO-DOS") && prompt.contains("L6 result"),
        "{prompt}"
    );
    let n = ids.len();
    // 1: done on the passing test run (line 6); 2: "done" citing a line it never saw;
    // last: not a to-do at all
    let answer = format!(
        "Sure:\n```json\n[{{\"id\":1,\"status\":\"done\",\"line\":6,\"why\":\"tests passed\"}},{{\"id\":2,\"status\":\"done\",\"line\":999}},{{\"id\":{n},\"status\":\"not_a_todo\"}}]\n```"
    );
    let before = e.ledger.todos(&id).unwrap();
    e.apply_review(&id, &ids, &answer, "claude").unwrap();
    let after = e.ledger.todos(&id).unwrap();
    assert_eq!(after[0].status, "done");
    assert!(
        after[0].evidence[0]
            .note
            .starts_with("claude: tests passed"),
        "{:?}",
        after[0].evidence
    );
    // a claim the judge cites from a line it was never shown is not kept
    assert_eq!(
        (before[1].status.as_str(), after[1].status.as_str()),
        ("claimed", "open")
    );
    assert_eq!(after[n - 1].status, "dropped");
    let v = mimetic::view::state(&e, 7, true).unwrap();
    let shown = serde_json::to_value(&v).unwrap()["threads"][0]["todos"]
        .as_array()
        .unwrap()
        .len();
    assert_eq!(shown, n - 1);
}

#[tokio::test]
async fn what_you_mark_by_hand_stays() {
    let mut e = engine();
    e.ingest_file(Harness::Claude, &fixture("claude.jsonl"))
        .await
        .unwrap();
    let id = e.ledger.threads().unwrap()[0].id.clone();
    let todos = e.ledger.todos(&id).unwrap();
    let open = todos.iter().find(|t| t.status == "open").unwrap().id;
    let done = todos.iter().find(|t| t.status == "done").unwrap().id;
    e.ledger.mark_by_you(open, true).unwrap();
    e.ledger.mark_by_you(done, false).unwrap();
    // the judge says otherwise; your marks win
    let (_, ids) = e.review_prompt(&id).unwrap().unwrap();
    let n = |x: i64| ids.iter().position(|i| *i == x).unwrap() + 1;
    let answer = format!(
        "[{{\"id\":{},\"status\":\"open\"}},{{\"id\":{},\"status\":\"done\",\"line\":6}}]",
        n(open),
        n(done)
    );
    e.apply_review(&id, &ids, &answer, "claude").unwrap();
    let after = e.ledger.todos(&id).unwrap();
    let st = |x: i64| after.iter().find(|t| t.id == x).unwrap().status.clone();
    assert_eq!(
        (st(open), st(done)),
        ("done".to_string(), "open".to_string())
    );
    assert!(after.iter().find(|t| t.id == open).unwrap().by_you());
}

#[tokio::test]
async fn a_watched_chats_sub_agents_are_watched_too() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path().join("p-1.jsonl");
    let sub_dir = dir.path().join("p-1").join("subagents");
    std::fs::create_dir_all(&sub_dir).unwrap();
    let sub = sub_dir.join("agent-a1.jsonl");
    let mk = |v: serde_json::Value| v.to_string() + "\n";
    std::fs::write(&parent, mk(serde_json::json!({"type":"user","sessionId":"p-1","cwd":"/Users/you/acme","timestamp":"2026-12-02T10:00:00Z","message":{"role":"user","content":"Build the settings page and add dark mode"}}))).unwrap();
    std::fs::write(
        &sub,
        mk(serde_json::json!({"type":"user","sessionId":"p-1","isSidechain":true,"cwd":"/Users/you/acme","timestamp":"2026-12-02T10:01:00Z","message":{"role":"user","content":"Add the dark mode toggle to the settings page. Write a test for it."}}))
            + &mk(serde_json::json!({"type":"assistant","sessionId":"p-1","isSidechain":true,"timestamp":"2026-12-02T10:02:00Z","message":{"role":"assistant","content":[{"type":"text","text":"Working on the toggle."}]}})),
    )
    .unwrap();
    let mut e = engine();
    e.ingest_file(Harness::Claude, &parent.to_string_lossy())
        .await
        .unwrap();
    e.ingest_file(Harness::Claude, &sub.to_string_lossy())
        .await
        .unwrap();
    let kid = "p-1/agent-a1".to_string();
    // the brief is the sub-agent's to-dos; the parent keeps only yours
    let parent_todos: Vec<String> = e
        .ledger
        .todos("p-1")
        .unwrap()
        .into_iter()
        .map(|t| t.text)
        .collect();
    let kid_todos: Vec<String> = e
        .ledger
        .todos(&kid)
        .unwrap()
        .into_iter()
        .map(|t| t.text)
        .collect();
    assert!(
        parent_todos.iter().all(|t| !t.contains("toggle")),
        "{parent_todos:?}"
    );
    assert!(
        kid_todos.iter().any(|t| t.contains("dark mode toggle")),
        "{kid_todos:?}"
    );
    // drop on the parent: the sub-agent comes along, nested under it
    e.ledger.set_watched(&["p-1".to_string()]).unwrap();
    assert_eq!(e.children("p-1"), vec![kid.clone()]);
    assert!(e.watched_all().contains(&kid));
    let v = serde_json::to_value(mimetic::view::state(&e, 7, false).unwrap()).unwrap();
    let ts = v["threads"].as_array().unwrap();
    let k = ts
        .iter()
        .find(|t| t["id"] == kid.as_str())
        .expect("sub-agent listed");
    assert_eq!(k["parent"], "p-1");
    let p = ts.iter().find(|t| t["id"] == "p-1").unwrap();
    assert_eq!(p["subagents"][0], kid.as_str());
}

#[tokio::test]
async fn a_sub_agent_read_before_briefs_counted_is_read_again_once() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ledger.db");
    let parent = dir.path().join("p-2.jsonl");
    let sub_dir = dir.path().join("p-2").join("subagents");
    std::fs::create_dir_all(&sub_dir).unwrap();
    let sub = sub_dir.join("agent-b2.jsonl");
    let mk = |v: serde_json::Value| v.to_string() + "\n";
    std::fs::write(&parent, mk(serde_json::json!({"type":"user","sessionId":"p-2","cwd":"/Users/you/acme","timestamp":"2026-12-02T10:00:00Z","message":{"role":"user","content":"Ship the billing page"}}))).unwrap();
    std::fs::write(
        &sub,
        mk(serde_json::json!({"type":"user","sessionId":"p-2","isSidechain":true,"cwd":"/Users/you/acme","timestamp":"2026-12-02T10:01:00Z","message":{"role":"user","content":"Add the invoice table to the billing page."}}))
            + &mk(serde_json::json!({"type":"assistant","sessionId":"p-2","isSidechain":true,"timestamp":"2026-12-02T10:02:00Z","message":{"role":"assistant","content":[{"type":"text","text":"Working on the table."}]}})),
    )
    .unwrap();
    let kid = "p-2/agent-b2";
    {
        let mut e = Engine::new(
            Ledger::open(&db).unwrap(),
            Extractor::Heuristic,
            Judge::Heuristic,
        );
        e.ingest_file(Harness::Claude, &parent.to_string_lossy())
            .await
            .unwrap();
        e.ingest_file(Harness::Claude, &sub.to_string_lossy())
            .await
            .unwrap();
    }
    // an older Mimetic read the brief and kept nothing from it
    {
        let c = rusqlite::Connection::open(&db).unwrap();
        c.execute("DELETE FROM todos WHERE thread_id=?1", [kid])
            .unwrap();
        c.execute("DELETE FROM prompts WHERE thread_id=?1", [kid])
            .unwrap();
    }
    let mut e = Engine::new(
        Ledger::open(&db).unwrap(),
        Extractor::Heuristic,
        Judge::Heuristic,
    );
    e.ledger.set_watched(&["p-2".to_string()]).unwrap();
    assert!(e.ledger.todos(kid).unwrap().is_empty());
    assert_eq!(e.catch_up().await.unwrap(), 1);
    let todos: Vec<String> = e
        .ledger
        .todos(kid)
        .unwrap()
        .into_iter()
        .map(|t| t.text)
        .collect();
    assert!(
        todos.iter().any(|t| t.contains("invoice table")),
        "{todos:?}"
    );
    // what it saw isn't doubled, and it's read again only once
    let seen = e.seen.get(kid).map(|q| q.len()).unwrap_or(0);
    assert!(seen <= 2, "{seen}");
    assert_eq!(e.catch_up().await.unwrap(), 0);
    // the parent you dropped on is never read again this way
    assert_eq!(e.ledger.todos("p-2").unwrap().len(), 1);
}

#[tokio::test]
async fn working_rules_already_in_the_ledger_are_cleared_once() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ledger.db");
    {
        let l = Ledger::open(&db).unwrap();
        l.add_todo("p/agent-1", None, "Use your OWN build folder")
            .unwrap();
        l.add_todo("p/agent-1", None, "Draw the iron tiles")
            .unwrap();
        l.add_todo("p/agent-1", None, "Monthly and annual plans")
            .unwrap();
        let mine = l
            .add_todo("p/agent-1", None, "Keep the old header")
            .unwrap();
        l.mark_by_you(mine, true).unwrap();
    }
    // a ledger from before version 5
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute_batch("PRAGMA user_version=4")
        .unwrap();
    let e = engine_at(&db);
    let left: Vec<String> = e
        .ledger
        .todos("p/agent-1")
        .unwrap()
        .into_iter()
        .map(|t| t.text)
        .collect();
    assert_eq!(
        left,
        vec![
            "Draw the iron tiles",
            "Monthly and annual plans",
            "Keep the old header"
        ]
    );
}

#[tokio::test]
async fn asks_once_taken_from_harness_notes_are_forgotten_once() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ledger.db");
    let at = |line| mimetic::model::Pointer {
        path: "x.jsonl".into(),
        line,
    };
    {
        let l = Ledger::open(&db).unwrap();
        let note = l
            .add_prompt(
                "t",
                "Update on pull request #7 (https://github.com/you/acme/pull/7), which T3 Code is watching for you:\n- Checks failed\n\nLook into each item and act on it as your task requires.",
                &at(1),
            )
            .unwrap();
        l.add_todo("t", note, "look into each item and act on it")
            .unwrap();
        let kept = l
            .add_todo("t", note, "act on it as your task requires")
            .unwrap();
        l.mark_by_you(kept, false).unwrap();
        // a whole skill message saved before only its arguments were
        let skill = l
            .add_prompt(
                "t",
                "Base directory for this skill: /x\n\nOpen a PR and merge it.\n\nARGUMENTS: add export",
                &at(3),
            )
            .unwrap();
        l.add_todo("t", skill, "open a PR and merge it").unwrap();
        let mine = l.add_prompt("t", "add a dark mode toggle", &at(2)).unwrap();
        l.add_todo("t", mine, "add a dark mode toggle").unwrap();
    }
    // a ledger from before version 6
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute_batch("PRAGMA user_version=5")
        .unwrap();
    let e = engine_at(&db);
    let left: Vec<String> = e
        .ledger
        .todos("t")
        .unwrap()
        .into_iter()
        .map(|t| t.text)
        .collect();
    // one you marked yourself stays; nothing else from T3's note does
    assert_eq!(
        left,
        vec!["act on it as your task requires", "add a dark mode toggle"]
    );
    // the note stays only as the context of the to-do you kept
    assert_eq!(e.ledger.prompts("t").unwrap().len(), 2);
}

fn engine_at(db: &std::path::Path) -> Engine {
    Engine::new(
        Ledger::open(db).unwrap(),
        Extractor::Heuristic,
        Judge::Heuristic,
    )
}

#[tokio::test]
async fn the_judge_keeps_only_what_a_sub_agent_must_deliver() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path().join("p-3.jsonl");
    let sub_dir = dir.path().join("p-3").join("subagents");
    std::fs::create_dir_all(&sub_dir).unwrap();
    let sub = sub_dir.join("agent-c3.jsonl");
    let mk = |v: serde_json::Value| v.to_string() + "\n";
    std::fs::write(&parent, mk(serde_json::json!({"type":"user","sessionId":"p-3","cwd":"/Users/you/acme","timestamp":"2026-12-02T10:00:00Z","message":{"role":"user","content":"Make the garden art"}}))).unwrap();
    std::fs::write(
        &sub,
        mk(serde_json::json!({"type":"user","sessionId":"p-3","isSidechain":true,"cwd":"/Users/you/acme","timestamp":"2026-12-02T10:01:00Z","message":{"role":"user","content":"Draw the iron hook.\nUse the line recipe colours so it fits the palette.\nNever skip ahead.\nThe garden has three mini games; build them on the green."}})),
    )
    .unwrap();
    let mut e = engine();
    e.ingest_file(Harness::Claude, &parent.to_string_lossy())
        .await
        .unwrap();
    e.ingest_file(Harness::Claude, &sub.to_string_lossy())
        .await
        .unwrap();
    let kid = "p-3/agent-c3";
    let hook = e
        .ledger
        .todos(kid)
        .unwrap()
        .into_iter()
        .find(|t| t.text == "Draw the iron hook")
        .unwrap();
    e.ledger.set_todo(hook.id, "claimed", &[]).unwrap();
    // the parent you typed in has no brief to read
    assert!(e.brief_prompt("p-3").unwrap().is_none());
    let q = e
        .brief_prompt(kid)
        .unwrap()
        .expect("a sub-agent's brief is read");
    assert!(q.contains("Never skip ahead"), "{q}");
    let answer = r#"["Draw the iron hook", "Build three mini games on the green"]"#;
    e.apply_brief(kid, answer, "claude").unwrap();
    let left: Vec<(String, String)> = e
        .ledger
        .todos(kid)
        .unwrap()
        .into_iter()
        .filter(|t| t.status != "dropped")
        .map(|t| (t.text, t.status))
        .collect();
    assert_eq!(
        left,
        vec![
            ("Draw the iron hook".to_string(), "claimed".to_string()),
            (
                "Build three mini games on the green".to_string(),
                "open".to_string()
            ),
        ]
    );
    // read once
    assert!(e.brief_prompt(kid).unwrap().is_none());
}

#[tokio::test]
async fn a_claim_older_than_what_the_judge_saw_stays_a_claim() {
    use mimetic::engine::Seen;
    use mimetic::ledger::Evidence;
    use mimetic::model::Pointer;
    let mut e = engine();
    let old = e
        .ledger
        .add_todo("t", None, "Add the welcome line on the launch screen")
        .unwrap();
    let recent = e.ledger.add_todo("t", None, "Add dark mode").unwrap();
    let claim = |line| Evidence {
        note: "claimed: added it".into(),
        at: Pointer {
            path: "x.jsonl".into(),
            line,
        },
    };
    e.ledger.set_todo(old, "claimed", &[claim(40)]).unwrap();
    e.ledger
        .set_todo(recent, "claimed", &[claim(6010)])
        .unwrap();
    // the judge is shown only lines 6000 and on
    let q = e.seen.entry("t".into()).or_default();
    for line in 6000..6020 {
        q.push_back(Seen {
            at: None,
            line,
            kind: "assistant",
            text: "working".into(),
            verdict: "kept",
            todo: None,
        });
    }
    let (_, ids) = e.review_prompt("t").unwrap().unwrap();
    let answer = r#"[{"id":1,"status":"open"},{"id":2,"status":"open"}]"#;
    e.apply_review("t", &ids, answer, "claude").unwrap();
    let st: Vec<String> = e
        .ledger
        .todos("t")
        .unwrap()
        .into_iter()
        .map(|t| t.status)
        .collect();
    // the old claim it couldn't see stays; the one in view that it says isn't done reopens
    assert_eq!(st, vec!["claimed", "open"]);
}

#[test]
fn you_can_say_something_is_not_a_todo() {
    let e = engine();
    let id = e
        .ledger
        .add_todo("t", None, "Start working on a personal project")
        .unwrap();
    e.ledger.drop_by_you(id).unwrap();
    let t = &e.ledger.todos("t").unwrap()[0];
    assert_eq!(t.status, "dropped");
    assert!(t.by_you());
}

#[tokio::test]
async fn the_judge_is_told_not_to_expect_shipping() {
    let mut e = engine();
    e.ledger
        .add_todo("t", None, "Add the welcome line on the launch screen")
        .unwrap();
    e.seen
        .entry("t".into())
        .or_default()
        .push_back(mimetic::engine::Seen {
            at: None,
            line: 1,
            kind: "assistant",
            text: "working".into(),
            verdict: "kept",
            todo: None,
        });
    let (prompt, _) = e.review_prompt("t").unwrap().unwrap();
    assert!(prompt.contains("not whether it shipped"), "{prompt}");
}

#[tokio::test]
async fn the_change_that_does_the_ask_counts_as_done() {
    use mimetic::engine::Seen;
    let mut e = engine();
    e.ledger
        .add_todo("t", None, "Add the welcome line on the launch screen")
        .unwrap();
    e.seen.entry("t".into()).or_default().push_back(Seen {
        at: None,
        line: 120,
        kind: "tool_result",
        text: "The file LaunchView.swift has been updated: Text(\"Welcome back\")".into(),
        verdict: "kept",
        todo: None,
    });
    let (prompt, ids) = e.review_prompt("t").unwrap().unwrap();
    assert!(prompt.contains("the change that does it"), "{prompt}");
    let answer = r#"[{"id":1,"status":"done","line":120,"why":"launch screen edited to say it"}]"#;
    e.apply_review("t", &ids, answer, "claude").unwrap();
    assert_eq!(e.ledger.todos("t").unwrap()[0].status, "done");
}

#[test]
fn each_item_in_the_draft_carries_what_you_said_around_it() {
    let at = mimetic::model::Pointer {
        path: "x.jsonl".into(),
        line: 1,
    };
    let e = engine();
    let p = e
        .ledger
        .add_prompt(
            "t",
            "the splash looks great.\nadd the welcome line on the launch screen as well, under the logo in the cursive font\nDraw these:\n- Iron Hook",
            &at,
        )
        .unwrap();
    e.ledger
        .add_todo("t", p, "Add the welcome line on the launch screen as well")
        .unwrap();
    e.ledger.add_todo("t", p, "Iron Hook").unwrap();
    let todos = e.ledger.todos("t").unwrap();
    assert_eq!(
        todos[0].context.as_deref(),
        Some(
            "add the welcome line on the launch screen as well, under the logo in the cursive font"
        )
    );
    assert_eq!(todos[1].context.as_deref(), Some("Draw these: - Iron Hook"));
    let d = mimetic::engine::draft_for(&todos);
    assert!(d.starts_with("did these get done?\n"), "{d}");
    assert!(d.contains("\n  I said: \"add the welcome line"), "{d}");
    assert!(d.ends_with("if not, can you finish them?"), "{d}");
}

#[tokio::test]
async fn ideas_given_long_ago_count_as_done() {
    // you asked for name ideas early on; the agent gave them, then worked on for hundreds of lines
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("long.jsonl");
    let user = |t: &str| {
        format!(
            r#"{{"type":"user","sessionId":"long","cwd":"/Users/you/acme/cafe","message":{{"role":"user","content":"{t}"}}}}"#
        )
    };
    let agent = |t: &str| {
        format!(
            r#"{{"type":"assistant","sessionId":"long","message":{{"role":"assistant","content":[{{"type":"text","text":"{t}"}}]}}}}"#
        )
    };
    let mut lines = vec![
        user("Give me name ideas for the cafe app"),
        agent("Here are some names: Bean There, Brew Haven, Cup Club."),
    ];
    for i in 0..400 {
        lines.push(agent(&format!("Working on the menu screen, step {i}.")));
    }
    std::fs::write(&p, lines.join("\n") + "\n").unwrap();
    let path = p.to_string_lossy().to_string();
    let mut e = engine();
    e.ingest_file(Harness::Claude, &path).await.unwrap();
    let todos = e.ledger.todos("long").unwrap();
    let ideas = todos
        .iter()
        .find(|t| t.text.contains("name ideas"))
        .unwrap_or_else(|| panic!("{todos:?}"))
        .id;
    assert!(
        e.seen["long"].iter().all(|s| s.line > 2),
        "the reply fell out of the window"
    );

    let (prompt, ids) = e.review_prompt("long").unwrap().unwrap();
    assert!(
        prompt.contains("L2 agent said: Here are some names: Bean There"),
        "{prompt}"
    );
    let n = ids.iter().position(|i| *i == ideas).unwrap() + 1;
    let answer =
        format!("[{{\"id\":{n},\"status\":\"answered\",\"line\":2,\"why\":\"gave three names\"}}]");
    e.apply_review("long", &ids, &answer, "claude").unwrap();
    let t = e
        .ledger
        .todos("long")
        .unwrap()
        .into_iter()
        .find(|t| t.id == ideas)
        .unwrap();
    assert_eq!(t.status, "done", "{:?}", t.evidence);
    assert!(
        t.evidence[0].note.starts_with("answered: claude"),
        "{:?}",
        t.evidence
    );
}

#[tokio::test]
async fn a_todo_that_leans_on_what_came_before_is_said_plainly() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("plain.jsonl");
    std::fs::write(
        &p,
        r#"{"type":"user","sessionId":"plain","cwd":"/Users/you/acme/notes","message":{"role":"user","content":"The save toast closes too fast. Make it stay until the user closes it."}}
{"type":"assistant","sessionId":"plain","message":{"role":"assistant","content":[{"type":"text","text":"On it."}]}}
"#,
    )
    .unwrap();
    let mut e = engine();
    e.ingest_file(Harness::Claude, &p.to_string_lossy())
        .await
        .unwrap();
    let todos = e.ledger.todos("plain").unwrap();
    let them = todos
        .iter()
        .find(|t| t.text.starts_with("Make it stay"))
        .unwrap_or_else(|| panic!("{todos:?}"))
        .clone();
    let (prompt, ids) = e.review_prompt("plain").unwrap().unwrap();
    assert!(
        prompt.contains("the person's message: \"The save toast closes too fast."),
        "{prompt}"
    );
    let n = ids.iter().position(|i| *i == them.id).unwrap() + 1;
    let answer = format!(
        "[{{\"id\":{n},\"status\":\"open\",\"plain\":\"Keep the save toast open until the user closes it\"}}]"
    );
    e.apply_review("plain", &ids, &answer, "claude").unwrap();
    let t = e
        .ledger
        .todos("plain")
        .unwrap()
        .into_iter()
        .find(|t| t.id == them.id)
        .unwrap();
    // your words stay; the plain version sits beside them
    assert_eq!(t.text, them.text);
    assert_eq!(
        t.plain.as_deref(),
        Some("Keep the save toast open until the user closes it")
    );
    let draft = mimetic::engine::draft_for(std::slice::from_ref(&t));
    assert!(
        draft.contains("keep the save toast open until the user closes it\nI said:"),
        "{draft}"
    );
    // asked once: the message isn't sent again for a to-do already said plainly
    let (prompt, _) = e.review_prompt("plain").unwrap().unwrap();
    assert!(!prompt.contains("(the person's message:"), "{prompt}");
}

/// A stand-in for TypeSafe's endpoint: every event is about to-do 1, and it's the reply that
/// gives what was asked for. Returns the URL and how many questions it was asked.
async fn fake_jev() -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let asked = std::sync::Arc::new(AtomicUsize::new(0));
    let n = asked.clone();
    let app = axum::Router::new().route(
        "/v1/systemone",
        axum::routing::post(move |body: axum::Json<serde_json::Value>| {
            let n = n.clone();
            async move {
                n.fetch_add(1, Ordering::SeqCst);
                let todo = body["questions"]["relevant"]["criteria"]
                    .as_object()
                    .and_then(|c| c.keys().find(|k| k.starts_with("todo_")).cloned())
                    .unwrap_or_else(|| "none".into());
                let reply = body["state"]["event_kind"] == "assistant_message";
                axum::Json(serde_json::json!({
                    "model": "jev-test",
                    "answers": {
                        "relevant": {"type": "choice", "choice": todo, "confidence": 0.9},
                        "proof": {"type": "noul", "noul": 0.1},
                        "answer": {"type": "noul", "noul": if reply { 0.95 } else { 0.05 }},
                        "keep": {"type": "choice", "choice": "evidence", "confidence": 0.9},
                        "pick": {"type": "choice", "choice": "option_1", "confidence": 0.8}
                    },
                    "usage": {"input_tokens": 100, "output_tokens": 0}
                }))
            }
        }),
    );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1/systemone", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (url, asked)
}

#[tokio::test]
async fn jev_reads_a_watched_chat_from_the_start_and_counts_the_answer() {
    use std::sync::atomic::Ordering;
    let (url, asked) = fake_jev().await;
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("jev.jsonl");
    let user = r#"{"type":"user","sessionId":"jev","cwd":"/Users/you/acme/cafe","message":{"role":"user","content":"Give me name ideas for the cafe app"}}"#;
    let agent = r#"{"type":"assistant","sessionId":"jev","message":{"role":"assistant","content":[{"type":"text","text":"Some names: Bean There, Brew Haven, Cup Club."}]}}"#;
    std::fs::write(&p, format!("{user}\n{agent}\n")).unwrap();
    let path = p.to_string_lossy().to_string();
    let mut e = Engine::new(
        Ledger::memory().unwrap(),
        Extractor::Heuristic,
        Judge::jev("test-key", &url),
    );
    // a chat you haven't attached a drop to never leaves the Mac
    e.ingest_file(Harness::Claude, &path).await.unwrap();
    assert_eq!(asked.load(Ordering::SeqCst), 0);
    assert_eq!(e.ledger.todos("jev").unwrap()[0].status, "open");

    // attach it: Jev reads it once from the start, and the reply with the names is the answer
    e.ledger.set_watched(&["jev".to_string()]).unwrap();
    e.catch_up().await.unwrap();
    assert!(asked.load(Ordering::SeqCst) >= 1);
    let t = &e.ledger.todos("jev").unwrap()[0];
    assert_eq!(t.status, "done", "{:?}", t.evidence);
    assert!(
        t.evidence[0].note.starts_with("answered: Some names"),
        "{:?}",
        t.evidence
    );
    // only once
    let before = asked.load(Ordering::SeqCst);
    e.catch_up().await.unwrap();
    assert_eq!(asked.load(Ordering::SeqCst), before);
}

#[tokio::test]
async fn a_chat_reached_through_a_symlinked_folder_is_one_chat() {
    let dir = tempfile::tempdir().unwrap();
    let real_dir = dir.path().join("claude/projects");
    std::fs::create_dir_all(&real_dir).unwrap();
    let link_dir = dir.path().join("claude-other");
    std::fs::create_dir_all(&link_dir).unwrap();
    std::os::unix::fs::symlink(&real_dir, link_dir.join("projects")).unwrap();
    let file = real_dir.join("chat.jsonl");
    std::fs::copy(fixture("claude.jsonl"), &file).unwrap();
    let real = std::fs::canonicalize(&file)
        .unwrap()
        .to_string_lossy()
        .to_string();
    let link = link_dir
        .join("projects/chat.jsonl")
        .to_string_lossy()
        .to_string();
    let db = dir.path().join("ledger.db");
    {
        // what an older Mimetic left behind: the same lines under both paths
        let mut e = Engine::new(
            Ledger::open(&db).unwrap(),
            Extractor::Heuristic,
            Judge::Heuristic,
        );
        e.ingest_file(Harness::Claude, &real).await.unwrap();
        let c = rusqlite::Connection::open(&db).unwrap();
        c.execute_batch(&format!(
            "INSERT INTO prompts(thread_id, text, path, line) SELECT thread_id, text, '{link}', line FROM prompts;
             INSERT INTO offsets(path, bytes, lines) VALUES('{link}', 10, 1);
             UPDATE threads SET transcript='{link}';"
        ))
        .unwrap();
    }
    let e = Engine::new(
        Ledger::open(&db).unwrap(),
        Extractor::Heuristic,
        Judge::Heuristic,
    );
    let c = rusqlite::Connection::open(&db).unwrap();
    let count = |sql: &str| -> i64 { c.query_row(sql, [], |r| r.get(0)).unwrap() };
    assert_eq!(
        count(&format!("SELECT count(*) FROM prompts WHERE path='{link}'")),
        0
    );
    assert_eq!(
        count(&format!("SELECT count(*) FROM offsets WHERE path='{link}'")),
        0
    );
    let t = &e.ledger.threads().unwrap()[0];
    assert_eq!(t.transcript.as_deref(), Some(real.as_str()));
    // a hook naming the link still records the real file
    e.ledger
        .upsert_thread(&t.id, "claude", None, Some(&link), None)
        .unwrap();
    assert_eq!(
        e.ledger.threads().unwrap()[0].transcript.as_deref(),
        Some(real.as_str())
    );
}

#[test]
fn each_threads_todos_are_found_without_reading_every_row() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ledger.db");
    Ledger::open(&db).unwrap();
    let c = rusqlite::Connection::open(&db).unwrap();
    for sql in [
        "SELECT * FROM todos WHERE thread_id='t' ORDER BY id",
        "SELECT * FROM prompts WHERE thread_id='t' ORDER BY id",
        "SELECT * FROM verdicts WHERE thread_id='t' ORDER BY id",
    ] {
        let plan: String = c
            .query_row(&format!("EXPLAIN QUERY PLAN {sql}"), [], |r| r.get(3))
            .unwrap();
        assert!(plan.contains("USING INDEX"), "{sql}: {plan}");
    }
}

#[tokio::test]
async fn the_dashboard_state_is_rebuilt_only_when_something_changed() {
    let mut e = engine();
    e.ingest_file(Harness::Claude, &fixture("claude.jsonl"))
        .await
        .unwrap();
    let k = e.state_key();
    // looking doesn't change anything
    mimetic::view::state(&e, 30, true).unwrap();
    assert_eq!(e.state_key(), k);
    // marking a to-do does
    let id = e.ledger.threads().unwrap()[0].todos[0].id;
    e.ledger.mark_by_you(id, true).unwrap();
    assert_ne!(e.state_key(), k);
}

#[tokio::test]
async fn a_nudge_is_sent_only_into_a_chat_you_switched_sending_on_for() {
    let stop = |again: bool| {
        serde_json::json!({
            "session_id": "5f1c2b7e-claude-sample",
            "hook_event_name": "Stop",
            "transcript_path": fixture("claude.jsonl"),
            "cwd": "/Users/you/acme/web",
            "stop_hook_active": again
        })
    };
    // read-only by default: drafted, not sent
    let mut e = engine();
    let n = e
        .on_hook(Harness::Claude, &stop(false))
        .await
        .unwrap()
        .unwrap();
    assert!(!n.send, "nothing is sent unless you turn it on");

    // on for this chat: the Stop hook hands the draft to the agent as your next message
    let mut e = engine();
    e.ledger
        .set_watched(&["5f1c2b7e-claude-sample".to_string()])
        .unwrap();
    e.ledger
        .set_sending("5f1c2b7e-claude-sample", true)
        .unwrap();
    let n = e
        .on_hook(Harness::Claude, &stop(false))
        .await
        .unwrap()
        .unwrap();
    assert!(n.send);
    let reply = n.hook_reply().unwrap();
    assert_eq!(reply["decision"], "block");
    // it says it's from Mimetic: the chat shows it as a hook note, not as your message
    assert_eq!(
        reply["reason"],
        format!("{}\n{}", mimetic::engine::SENT_MARK, n.draft)
    );
    let kinds: Vec<String> = e.ledger.threads().unwrap()[0]
        .verdicts
        .iter()
        .map(|v| v.kind.clone())
        .collect();
    assert!(kinds.contains(&"nudged".to_string()), "{kinds:?}");
    // the dashboard says it spoke, and what it said, not that it only would
    let st = mimetic::view::state(&e, 9999, true).unwrap();
    let t = &st.threads[0];
    assert_eq!(t.spoke.as_ref().unwrap().detail, n.draft);
    assert!(t.why.contains("spoke up as you"), "{}", t.why);

    // never twice in a row: when the agent stops again right after a nudge, it's left alone
    let mut e = engine();
    e.ledger
        .set_watched(&["5f1c2b7e-claude-sample".to_string()])
        .unwrap();
    e.ledger
        .set_sending("5f1c2b7e-claude-sample", true)
        .unwrap();
    let n = e.on_hook(Harness::Claude, &stop(true)).await.unwrap();
    assert!(n.is_none_or(|n| !n.send));

    // a chat you detached stops getting nudges, even with sending left on
    let mut e = engine();
    e.ledger
        .set_sending("5f1c2b7e-claude-sample", true)
        .unwrap();
    let n = e
        .on_hook(Harness::Claude, &stop(false))
        .await
        .unwrap()
        .unwrap();
    assert!(!n.send);
}

fn asking_chat(dir: &std::path::Path, reply: &str) -> String {
    let p = dir.join("ask.jsonl");
    let user = serde_json::json!({"type":"user","sessionId":"ask","cwd":"/Users/you/acme/cafe","timestamp":"2026-12-02T10:00:00Z","message":{"role":"user","content":"Add a cache for the menu so it loads fast"}});
    let agent = serde_json::json!({"type":"assistant","sessionId":"ask","timestamp":"2026-12-02T10:05:00Z","message":{"role":"assistant","content":[{"type":"text","text":reply}]}});
    std::fs::write(&p, format!("{user}\n{agent}\n")).unwrap();
    p.to_string_lossy().into_owned()
}

fn stop_in(path: &str) -> serde_json::Value {
    serde_json::json!({"session_id":"ask","hook_event_name":"Stop","transcript_path":path,"cwd":"/Users/you/acme/cafe","stop_hook_active":false})
}

#[tokio::test]
async fn when_the_agent_stops_to_ask_the_question_waits_for_you() {
    // even an easy choice the agent recommends one side of: Mimetic doesn't answer for you
    for reply in [
        "Two ways to cache the menu:\n\n1. Keep it in memory\n2. Put it in SQLite so it survives restarts\n\nWhich would you like? I'd go with 2.",
        "Two ways to cache the menu:\n\n- Keep it in memory\n- Put it in SQLite\n\nWhich one should I use?",
        // new scope, with your asks still open: still yours
        "The toast stays open now.\n\nShould I also add a test for it?",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = asking_chat(dir.path(), reply);
        let mut e = engine();
        e.ledger.set_watched(&["ask".to_string()]).unwrap();
        e.ledger.set_sending("ask", true).unwrap();
        let n = e.on_hook(Harness::Claude, &stop_in(&path)).await.unwrap();
        assert!(n.is_none(), "nothing is said for you");
        let s = mimetic::view::state(&e, 9999, false).unwrap();
        assert_eq!(s.threads[0].state, "needs_you");
        assert!(s.threads[0].decisions.is_empty());
    }
}

#[tokio::test]
async fn a_step_that_cant_be_undone_waits_for_you() {
    let dir = tempfile::tempdir().unwrap();
    let path = asking_chat(
        dir.path(),
        "The cache works and tests pass.\n\nShould I deploy it to production now?",
    );
    let mut e = engine();
    e.ledger.set_watched(&["ask".to_string()]).unwrap();
    e.ledger.set_sending("ask", true).unwrap();
    let n = e.on_hook(Harness::Claude, &stop_in(&path)).await.unwrap();
    assert!(n.is_none(), "nothing is said for you");
    let s = mimetic::view::state(&e, 9999, false).unwrap();
    assert_eq!(s.threads[0].state, "needs_you");
    assert!(s.threads[0].why.contains("deploy it to production"));
}

#[test]
fn the_dashboard_answers_quickly_with_hundreds_of_chats() {
    // hundreds of chats with to-dos used to take minutes: each chat's sub-agents were found by
    // loading every chat's to-dos again
    let e = engine();
    let now = chrono::Utc::now().to_rfc3339();
    for i in 0..700 {
        let id = format!("chat-{i}");
        e.ledger
            .upsert_thread(&id, "claude", Some("/Users/you/acme/web"), None, Some(&now))
            .unwrap();
        let at = mimetic::model::Pointer {
            path: format!("/Users/you/.claude/projects/acme/{id}.jsonl"),
            line: 1,
        };
        let p = e
            .ledger
            .add_prompt(
                &id,
                "Add dark mode to the settings page and a test for it",
                &at,
            )
            .unwrap();
        for k in 0..6 {
            e.ledger
                .add_todo(&id, p, &format!("Add dark mode part {k}"))
                .unwrap();
        }
    }
    let t0 = std::time::Instant::now();
    let s = mimetic::view::state(&e, 30, true).unwrap();
    assert_eq!(s.threads.len(), 700);
    assert!(
        t0.elapsed() < std::time::Duration::from_secs(5),
        "took {:?}",
        t0.elapsed()
    );
}

#[tokio::test]
async fn the_judge_is_asked_only_at_a_stop_with_something_new() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("judge.jsonl");
    let src = std::fs::read_to_string(fixture("claude.jsonl")).unwrap();
    std::fs::write(&p, &src).unwrap();
    let path = p.to_string_lossy().into_owned();
    let mut e = engine();
    e.ingest_file(Harness::Claude, &path).await.unwrap();
    let id = "5f1c2b7e-claude-sample";
    // not watched: never
    assert!(e.due_for_review(id).is_empty());
    e.ledger.set_watched(&[id.to_string()]).unwrap();
    assert_eq!(e.due_for_review(id), [id]);
    // once asked, not again until something happens
    let (first, _) = e.review_prompt(id).unwrap().unwrap();
    assert!(first.contains("I'll start with the plans."), "{first}");
    assert!(e.due_for_review(id).is_empty());
    let more = r#"{"type": "assistant", "sessionId": "5f1c2b7e-claude-sample", "timestamp": "2026-12-02T09:50:00Z", "message": {"role": "assistant", "content": [{"type": "text", "text": "Opening the pull request now."}]}}"#;
    std::fs::write(&p, format!("{src}{more}\n")).unwrap();
    e.ingest_file(Harness::Claude, &path).await.unwrap();
    assert_eq!(e.due_for_review(id), [id]);
    let (next, _) = e.review_prompt(id).unwrap().unwrap();
    assert!(next.contains("Opening the pull request now."));
    // a long stretch later, only the new part (and a little before it) is sent again
    let line = |i: usize| {
        format!(
            r#"{{"type": "assistant", "sessionId": "5f1c2b7e-claude-sample", "timestamp": "2026-12-02T10:{:02}:00Z", "message": {{"role": "assistant", "content": [{{"type": "text", "text": "Step {i} of the review fixes."}}]}}}}"#,
            i % 60
        )
    };
    let lots: String = (0..30).map(|i| line(i) + "\n").collect();
    std::fs::write(&p, format!("{src}{more}\n{lots}")).unwrap();
    e.ingest_file(Harness::Claude, &path).await.unwrap();
    e.review_prompt(id).unwrap().unwrap();
    std::fs::write(&p, format!("{src}{more}\n{lots}{}\n", line(30))).unwrap();
    e.ingest_file(Harness::Claude, &path).await.unwrap();
    let (later, _) = e.review_prompt(id).unwrap().unwrap();
    assert!(later.contains("Step 30 of the review fixes."));
    assert!(!later.contains("I'll start with the plans."), "{later}");
}

#[tokio::test]
async fn a_t3_chat_moved_to_another_account_is_still_your_chat() {
    let mut e = engine();
    e.ingest_file(Harness::Claude, &fixture("claude.jsonl"))
        .await
        .unwrap();
    // T3 moved the chat to another account: a new session that opens with its context handoff
    let dir = tempfile::tempdir().unwrap();
    let moved = dir.path().join("handoff-sample.jsonl");
    let text = std::fs::read_to_string(fixture("claude.jsonl"))
        .unwrap()
        .replace("5f1c2b7e-claude-sample", "handoff-sample")
        .replace("2026-12-02", "2026-12-03")
        .replace(
            "\"content\": \"Add Stripe billing",
            "\"content\": \"Context handoff (full_thread_summary): Add Stripe billing",
        );
    std::fs::write(&moved, text).unwrap();
    e.ingest_file(Harness::Claude, moved.to_str().unwrap())
        .await
        .unwrap();
    let chat = mimetic::t3::T3Thread {
        thread_id: "t1".into(),
        title: "Billing kickoff".into(),
        project: None,
        subagent: false,
        parent: None,
        archived: false,
        settled: false,
        last_visited: None,
        created: None,
        created_by: None,
    };
    e.t3.insert("5f1c2b7e-claude-sample".into(), chat.clone());
    e.t3.insert("handoff-sample".into(), chat);
    let st = mimetic::view::state(&e, 9999, true).unwrap();
    assert!(st.threads.iter().all(|t| t.origin == "you"));
    let req = mimetic::view::MatchRequest {
        texts: vec![],
        window_title: String::new(),
        app: "T3 Code".into(),
    };
    let c = mimetic::view::match_chat(&e, &req).unwrap();
    // offered once, as the session the chat lives in now
    assert_eq!(
        c.iter().map(|x| x.id.as_str()).collect::<Vec<_>>(),
        vec!["handoff-sample"]
    );
}

#[tokio::test]
async fn a_new_message_after_done_reopens_the_chat_until_the_next_stop() {
    let mut e = engine();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("5f1c2b7e-claude-sample.jsonl");
    let text = std::fs::read_to_string(fixture("claude.jsonl")).unwrap();
    std::fs::write(&path, &text).unwrap();
    let path = path.to_str().unwrap().to_string();
    let id = "5f1c2b7e-claude-sample";
    e.ingest_file(Harness::Claude, &path).await.unwrap();
    for t in e.ledger.todos(id).unwrap() {
        e.ledger.mark(t.id, "done", None).unwrap();
    }
    e.on_stop(id).unwrap();
    let state = |e: &Engine| mimetic::view::state(e, 9999, true).unwrap().threads[0].state;
    assert_eq!(state(&e), "done");
    // you write again, with no new ask in it: the chat is open again
    let more = r#"{"type": "user", "sessionId": "5f1c2b7e-claude-sample", "timestamp": "2026-12-02T11:00:00Z", "message": {"role": "user", "content": "Looks good. Anything else you'd change before we call it?"}}"#;
    std::fs::write(&path, format!("{text}{more}\n")).unwrap();
    e.ingest_file(Harness::Claude, &path).await.unwrap();
    assert_ne!(state(&e), "done");
    // and the agent's next stop checks it again
    e.on_stop(id).unwrap();
    assert_eq!(state(&e), "done");
}

#[tokio::test]
async fn mimetics_own_nudge_coming_back_is_not_your_words() {
    let mut e = engine();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("5f1c2b7e-claude-sample.jsonl");
    let text = std::fs::read_to_string(fixture("claude.jsonl")).unwrap();
    let echo = serde_json::json!({"type":"user","sessionId":"5f1c2b7e-claude-sample","timestamp":"2026-12-02T11:00:00Z","message":{"role":"user","content":"Stop hook feedback:\ndid these get done?\n- add a dark mode toggle to settings (I said: \"add a dark mode toggle to settings\")\nif not, can you finish them?"}});
    std::fs::write(&path, format!("{text}{echo}\n")).unwrap();
    e.ingest_file(Harness::Claude, path.to_str().unwrap())
        .await
        .unwrap();
    let id = "5f1c2b7e-claude-sample";
    assert!(
        e.ledger
            .todos(id)
            .unwrap()
            .iter()
            .all(|t| !t.text.to_lowercase().contains("dark mode")),
        "the nudge became a to-do"
    );
    assert!(
        e.ledger
            .prompts(id)
            .unwrap()
            .iter()
            .all(|p| !p.contains("Stop hook"))
    );
}

#[tokio::test]
async fn mimetics_own_nudge_with_its_mark_is_not_your_words() {
    // a harness that hands the Stop hook's reply back without "Stop hook feedback:" in front
    let mut e = engine();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("5f1c2b7e-claude-sample.jsonl");
    let text = std::fs::read_to_string(fixture("claude.jsonl")).unwrap();
    let body = format!(
        "{}\nplease also add a dark mode toggle to settings",
        mimetic::engine::SENT_MARK
    );
    let echo = serde_json::json!({"type":"user","sessionId":"5f1c2b7e-claude-sample","timestamp":"2026-12-02T11:00:00Z","message":{"role":"user","content":body}});
    std::fs::write(&path, format!("{text}{echo}\n")).unwrap();
    e.ingest_file(Harness::Claude, path.to_str().unwrap())
        .await
        .unwrap();
    let id = "5f1c2b7e-claude-sample";
    assert!(
        e.ledger
            .prompts(id)
            .unwrap()
            .iter()
            .all(|p| !p.contains(mimetic::engine::SENT_MARK)),
        "Mimetic's own message was read as yours"
    );
}

#[tokio::test]
async fn want_me_to_carry_on_with_your_asks_open_gets_the_nudge_not_a_yes() {
    let dir = tempfile::tempdir().unwrap();
    let path = asking_chat(
        dir.path(),
        "I set up the cache module.\n\nWant me to continue with the rest?",
    );
    let mut e = engine();
    e.ledger.set_watched(&["ask".to_string()]).unwrap();
    e.ledger.set_sending("ask", true).unwrap();
    let n = e
        .on_hook(Harness::Claude, &stop_in(&path))
        .await
        .unwrap()
        .unwrap();
    assert!(n.send);
    assert!(n.draft.starts_with("did this get done?"), "{}", n.draft);
    assert!(!n.draft.contains("Yes"), "{}", n.draft);
    // said once: at the next such stop the question is yours
    let n = e.on_hook(Harness::Claude, &stop_in(&path)).await.unwrap();
    assert!(n.is_none());
    let s = mimetic::view::state(&e, 9999, false).unwrap();
    assert_eq!(s.threads[0].state, "needs_you");
}

#[tokio::test]
async fn want_me_to_carry_on_with_sending_off_turns_the_drop_gold() {
    let dir = tempfile::tempdir().unwrap();
    let path = asking_chat(
        dir.path(),
        "I set up the cache module.\n\nWant me to continue with the rest?",
    );
    let mut e = engine();
    e.ledger.set_watched(&["ask".to_string()]).unwrap();
    let n = e.on_hook(Harness::Claude, &stop_in(&path)).await.unwrap();
    assert!(n.is_none());
    let s = mimetic::view::state(&e, 9999, false).unwrap();
    assert_eq!(s.threads[0].state, "needs_you");
}

#[tokio::test]
async fn want_me_to_carry_on_with_nothing_of_yours_open_waits_for_you() {
    let dir = tempfile::tempdir().unwrap();
    let path = asking_chat(
        dir.path(),
        "I set up the cache module.\n\nWant me to continue with the rest?",
    );
    let mut e = engine();
    e.ingest_file(Harness::Claude, &path).await.unwrap();
    for t in e.ledger.todos("ask").unwrap() {
        e.ledger.mark(t.id, "done", None).unwrap();
    }
    e.ledger.set_watched(&["ask".to_string()]).unwrap();
    e.ledger.set_sending("ask", true).unwrap();
    let n = e.on_hook(Harness::Claude, &stop_in(&path)).await.unwrap();
    assert!(n.is_none(), "nothing is said for you");
    let s = mimetic::view::state(&e, 9999, false).unwrap();
    assert_eq!(s.threads[0].state, "needs_you");
}

#[test]
fn a_nudge_says_each_ask_in_full_and_what_mimetic_saw_of_it() {
    use mimetic::ledger::Evidence;
    let at = mimetic::model::Pointer {
        path: "x.jsonl".into(),
        line: 1,
    };
    let e = engine();
    let long = format!(
        "make the settings screen scroll smoothly {}and keep the header pinned at the very end",
        "while the list of accounts loads in the background ".repeat(5)
    );
    assert!(long.chars().count() > 240);
    let p = e
        .ledger
        .add_prompt(
            "t",
            &format!("thanks.\n{long}\nadd a dark mode toggle"),
            &at,
        )
        .unwrap();
    let scroll = e
        .ledger
        .add_todo("t", p, "make the settings screen scroll smoothly")
        .unwrap();
    let dark = e.ledger.add_todo("t", p, "add a dark mode toggle").unwrap();
    // the judge's reason, and the agent's own word with no proof behind it
    e.ledger
        .mark(
            scroll,
            "claimed",
            Some(Evidence {
                note: "claimed: claude: fix written, nobody scrolled it on a device yet (L9: The fix is in.)".into(),
                at: at.clone(),
            }),
        )
        .unwrap();
    e.ledger
        .mark(
            dark,
            "claimed",
            Some(Evidence {
                note: "claimed: Dark mode is done.".into(),
                at: at.clone(),
            }),
        )
        .unwrap();
    let d = mimetic::engine::draft_for(&e.ledger.todos("t").unwrap());
    // what you said, whole: not cut at 240 characters
    assert!(d.contains(&format!("I said: \"{long}\"")), "{d}");
    assert!(
        d.contains("what I see: fix written, nobody scrolled it on a device yet\n"),
        "{d}"
    );
    assert!(
        d.contains(
            "what I see: you said it's done (\"Dark mode is done.\"), but I don't see proof yet"
        ),
        "{d}"
    );
}

#[test]
fn what_mimetic_sees_is_read_right_and_rewording_it_is_not_a_new_nudge() {
    use mimetic::ledger::Evidence;
    let at = mimetic::model::Pointer {
        path: "x.jsonl".into(),
        line: 1,
    };
    let mut e = engine();
    let p = e
        .ledger
        .add_prompt(
            "t",
            "add a dark mode toggle\nfix the scrolling on the feed\nrename the export button",
            &at,
        )
        .unwrap();
    let claim = |e: &Engine, id: i64, note: &str| {
        e.ledger
            .mark(
                id,
                "claimed",
                Some(Evidence {
                    note: note.into(),
                    at: at.clone(),
                }),
            )
            .unwrap()
    };
    let dark = e.ledger.add_todo("t", p, "add a dark mode toggle").unwrap();
    let scroll = e
        .ledger
        .add_todo("t", p, "fix the scrolling on the feed")
        .unwrap();
    let rename = e
        .ledger
        .add_todo("t", p, "rename the export button")
        .unwrap();
    // the agent's words, even shaped like a judge's note, stay its claim
    claim(
        &e,
        dark,
        "claimed: Done: added the toggle (Linux build untested)",
    );
    // the judge's cited line has parentheses of its own
    claim(
        &e,
        scroll,
        "claimed: claude: said done, nothing ran (L12: Fixed scrolling (Linux too))",
    );
    claim(
        &e,
        rename,
        "claimed: codex: renamed in one place only (L4: Renamed it.)",
    );
    let d = mimetic::engine::draft_for(&e.ledger.todos("t").unwrap());
    assert!(
        d.contains("what I see: you said it's done (\"Done: added the toggle (Linux build untested)\"), but I don't see proof yet"),
        "{d}"
    );
    assert!(d.contains("what I see: said done, nothing ran\n"), "{d}");
    assert!(d.contains("what I see: renamed in one place only\n"), "{d}");

    // said once; the judge saying the same thing in other words doesn't say it again
    assert!(e.on_stop("t").unwrap().is_some());
    claim(
        &e,
        scroll,
        "claimed: claude: claimed done, no test run yet (L13: Scrolling is fixed.)",
    );
    assert!(e.on_stop("t").unwrap().is_none());
}

#[test]
fn a_shared_lead_in_is_quoted_once_and_a_long_nudge_stays_readable() {
    let at = mimetic::model::Pointer {
        path: "x.jsonl".into(),
        line: 1,
    };
    let e = engine();
    let lead = format!(
        "for the launch {}",
        "with everything we discussed today ".repeat(20)
    );
    let bullets: Vec<String> = (0..30)
        .map(|i| format!("- ship piece number {i} of the launch"))
        .collect();
    let p = e
        .ledger
        .add_prompt("t", &format!("{lead}\n{}", bullets.join("\n")), &at)
        .unwrap();
    for i in 0..30 {
        e.ledger
            .add_todo("t", p, &format!("ship piece number {i} of the launch"))
            .unwrap();
    }
    let d = mimetic::engine::draft_for(&e.ledger.todos("t").unwrap());
    // every ask is still named
    for i in 0..30 {
        assert!(
            d.contains(&format!("ship piece number {i} of the launch")),
            "{i}"
        );
    }
    assert!(d.len() < 12_000, "{} bytes", d.len());
}

#[test]
fn near_the_size_limit_a_longer_judge_reason_still_isnt_a_new_nudge() {
    use mimetic::ledger::Evidence;
    let at = mimetic::model::Pointer {
        path: "x.jsonl".into(),
        line: 1,
    };
    let mut e = engine();
    let words = [
        "alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf", "hotel", "india",
        "juliet", "kilo", "lima",
    ];
    let lines: Vec<String> = words
        .iter()
        .map(|w| {
            format!(
                "{w} screen polish {}",
                "with the spacing we talked about ".repeat(20)
            )
        })
        .collect();
    let p = e.ledger.add_prompt("t", &lines.join("\n"), &at).unwrap();
    let ids: Vec<i64> = words
        .iter()
        .map(|w| {
            e.ledger
                .add_todo("t", p, &format!("{w} screen polish"))
                .unwrap()
        })
        .collect();
    let claim = |e: &Engine, why: &str| {
        e.ledger
            .mark(
                ids[0],
                "claimed",
                Some(Evidence {
                    note: format!("claimed: claude: {why} (L1: done)"),
                    at: at.clone(),
                }),
            )
            .unwrap()
    };
    claim(&e, "short");
    assert!(e.on_stop("t").unwrap().is_some());
    claim(
        &e,
        &"a much longer reason the judge gave this time ".repeat(10),
    );
    assert!(
        e.on_stop("t").unwrap().is_none(),
        "the same asks went out again"
    );
}

#[tokio::test]
async fn while_its_helpers_are_still_working_a_stop_isnt_nudged() {
    let dir = tempfile::tempdir().unwrap();
    let path = asking_chat(
        dir.path(),
        "I started a helper on the cache; I'll check its work when it reports back.",
    );
    let mut e = engine();
    let helper = dir.path().join("agent-x.jsonl");
    let call = serde_json::json!({"type":"assistant","message":{"role":"assistant","stop_reason":"tool_use","content":[{"type":"tool_use","id":"1","name":"Bash","input":{"command":"cargo test"}}]}});
    let result = serde_json::json!({"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"1","content":"ok"}]}});
    let done = serde_json::json!({"type":"assistant","message":{"role":"assistant","stop_reason":"end_turn","content":[{"type":"text","text":"The cache is in."}]}});
    std::fs::write(&helper, format!("{call}\n{result}\n")).unwrap();
    let now = chrono::Utc::now().to_rfc3339();
    e.ledger
        .upsert_thread(
            "ask/agent-x",
            "claude",
            None,
            Some(&helper.to_string_lossy()),
            Some(&now),
        )
        .unwrap();
    assert_eq!(
        mimetic::transcript::claude::mid_turn(&helper.to_string_lossy()),
        Some(true)
    );
    assert!(e.helpers_busy("ask"));
    assert!(
        e.on_hook(Harness::Claude, &stop_in(&path))
            .await
            .unwrap()
            .is_none(),
        "nudged while its helper was mid-task"
    );
    // the helper finished: the next stop is checked as usual
    std::fs::write(&helper, format!("{call}\n{result}\n{done}\n")).unwrap();
    assert!(!e.helpers_busy("ask"));
    assert!(
        e.on_hook(Harness::Claude, &stop_in(&path))
            .await
            .unwrap()
            .is_some()
    );
    // a helper quiet for half an hour is gone, whatever its transcript says
    std::fs::write(&helper, format!("{call}\n")).unwrap();
    let old = (chrono::Utc::now() - chrono::Duration::minutes(40)).to_rfc3339();
    e.ledger
        .upsert_thread("ask/agent-x", "claude", None, None, Some(&old))
        .unwrap();
    assert!(!e.helpers_busy("ask"));
}

#[test]
fn each_ask_is_said_once_even_after_you_speak() {
    let at = |line| mimetic::model::Pointer {
        path: "x.jsonl".into(),
        line,
    };
    let mut e = engine();
    let p = e
        .ledger
        .add_prompt(
            "t",
            "add a dark mode toggle and fix the scroll jump",
            &at(1),
        )
        .unwrap()
        .unwrap();
    e.ledger
        .set_prompt_at(p, &chrono::Utc::now().to_rfc3339())
        .unwrap();
    let dark = e
        .ledger
        .add_todo("t", Some(p), "add a dark mode toggle")
        .unwrap();
    e.ledger
        .add_todo("t", Some(p), "fix the scroll jump")
        .unwrap();
    assert!(e.on_stop("t").unwrap().is_some());
    // the agent answered; asking again only makes it repeat itself
    assert!(e.on_stop("t").unwrap().is_none());
    e.ledger.mark(dark, "done", None).unwrap();
    assert!(e.on_stop("t").unwrap().is_none());
    // an ask it didn't name, minutes later, waits
    e.ledger
        .add_todo("t", Some(p), "rename the settings tab")
        .unwrap();
    assert!(e.on_stop("t").unwrap().is_none());
    // you spoke since (about something else): the new ask is said, the old one isn't
    let q = e
        .ledger
        .add_prompt("t", "also keep the old icon", &at(2))
        .unwrap()
        .unwrap();
    let later = (chrono::Utc::now() + chrono::Duration::seconds(1)).to_rfc3339();
    e.ledger.set_prompt_at(q, &later).unwrap();
    let n = e.on_stop("t").unwrap().expect("the new ask");
    assert_eq!(n.remaining, vec!["rename the settings tab"]);
    assert!(!n.draft.contains("scroll jump"), "{}", n.draft);
    assert!(e.on_stop("t").unwrap().is_none());
    // the judge giving an asked to-do plainer words later doesn't make it new
    let scroll = e
        .ledger
        .todos("t")
        .unwrap()
        .into_iter()
        .find(|t| t.text == "fix the scroll jump")
        .unwrap();
    e.ledger
        .set_plain(scroll.id, "fix the scroll jump in the sidebar")
        .unwrap();
    let r = e.ledger.add_prompt("t", "thanks", &at(3)).unwrap().unwrap();
    let later = (chrono::Utc::now() + chrono::Duration::seconds(2)).to_rfc3339();
    e.ledger.set_prompt_at(r, &later).unwrap();
    assert!(e.on_stop("t").unwrap().is_none());
}

#[tokio::test]
async fn while_you_are_in_the_chat_the_nudge_is_held_and_goes_once_you_step_away() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ledger.db");
    let p = dir.path().join("here.jsonl");
    let now = chrono::Utc::now();
    let user = serde_json::json!({"type":"user","sessionId":"here","cwd":"/Users/you/acme","timestamp":(now - chrono::Duration::minutes(2)).to_rfc3339(),"message":{"role":"user","content":"Add a cache for the menu"}});
    let agent = serde_json::json!({"type":"assistant","sessionId":"here","timestamp":now.to_rfc3339(),"message":{"role":"assistant","stop_reason":"end_turn","content":[{"type":"text","text":"I looked at the menu code."}]}});
    std::fs::write(&p, format!("{user}\n{agent}\n")).unwrap();
    let path = p.to_string_lossy().to_string();
    let mut e = engine_at(&db);
    e.ledger.set_watched(&["here".to_string()]).unwrap();
    e.ledger.set_sending("here", true).unwrap();
    e.t3.insert(
        "here".into(),
        mimetic::t3::T3Thread {
            thread_id: "t3-here".into(),
            title: "Menu cache".into(),
            project: None,
            subagent: false,
            parent: None,
            archived: false,
            settled: false,
            last_visited: None,
            created: None,
            created_by: Some("user".into()),
        },
    );
    let stop = serde_json::json!({"session_id":"here","hook_event_name":"Stop","transcript_path":path,"cwd":"/Users/you/acme","stop_hook_active":false});
    let n = e.on_hook(Harness::Claude, &stop).await.unwrap().unwrap();
    assert!(!n.send, "spoke for you while you were in the chat");
    let kinds: Vec<String> = e
        .ledger
        .verdicts("here")
        .unwrap()
        .into_iter()
        .map(|v| v.kind)
        .collect();
    assert!(kinds.contains(&"held".to_string()), "{kinds:?}");
    // still here: nothing goes
    assert!(e.due_held().unwrap().is_empty());
    // you stepped away 20 minutes ago and the agent is still where it stopped: it goes, once
    let away = (now - chrono::Duration::minutes(20)).to_rfc3339();
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute("UPDATE prompts SET at=?1", [&away])
        .unwrap();
    let due = e.due_held().unwrap();
    assert_eq!(due.len(), 1);
    assert!(due[0].send);
    assert!(due[0].draft.contains("cache"));
    assert!(e.due_held().unwrap().is_empty());
    // T3 refused it: it isn't counted as said, so the next stop asks
    e.sent_held(&due[0], "t3-here", Some("t3 exited 1".into()))
        .unwrap();
    assert!(e.on_stop_sending("here", true).unwrap().is_some());
}

#[tokio::test]
async fn a_helper_that_was_killed_or_finished_elsewhere_isnt_working() {
    let dir = tempfile::tempdir().unwrap();
    let path = asking_chat(dir.path(), "The cache is in.");
    let e = engine();
    e.ledger
        .upsert_thread("ask", "claude", None, Some(&path), None)
        .unwrap();
    let now = chrono::Utc::now();
    let helper = |id: &str, harness: &str, body: String| {
        let p = dir.path().join(format!("{id}.jsonl"));
        std::fs::write(&p, body).unwrap();
        e.ledger
            .upsert_thread(
                &format!("ask/{id}"),
                harness,
                None,
                Some(&p.to_string_lossy()),
                Some(&now.to_rfc3339()),
            )
            .unwrap();
        p
    };
    // killed while a command ran: its transcript stops on the tool result
    let result = serde_json::json!({"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"1","content":"ok"}]}});
    helper("agent-k1", "claude", format!("{result}\n"));
    assert!(e.helpers_busy("ask"));
    let report = serde_json::json!({"type":"user","timestamp":(now + chrono::Duration::seconds(2)).to_rfc3339(),"message":{"role":"user","content":"<task-notification>\n<task-id>k1</task-id>\n<status>killed</status>\n<summary>Agent \"Cache\" was stopped</summary>\n</task-notification>"}});
    let mut parent = std::fs::read_to_string(&path).unwrap();
    parent.push_str(&format!("{report}\n"));
    std::fs::write(&path, parent).unwrap();
    assert!(!e.helpers_busy("ask"), "a killed helper still counted");
    // resumed after an earlier report: a request log repeating that report later isn't news
    let earlier = serde_json::json!({"type":"user","timestamp":(now - chrono::Duration::minutes(5)).to_rfc3339(),"message":{"role":"user","content":"<task-notification>\n<task-id>r1</task-id>\n<status>completed</status>\n</task-notification>"}});
    let replay = serde_json::json!({"type":"api-request-blob","timestamp":(now + chrono::Duration::seconds(3)).to_rfc3339(),"message":{"role":"user","content":"<task-notification>\n<task-id>r1</task-id>\n<status>completed</status>\n</task-notification>"}});
    let mut parent = std::fs::read_to_string(&path).unwrap();
    parent.push_str(&format!("{earlier}\n{replay}\n"));
    std::fs::write(&path, parent).unwrap();
    let call = serde_json::json!({"type":"assistant","message":{"role":"assistant","stop_reason":null,"content":[{"type":"tool_use","id":"2","name":"Bash","input":{"command":"cargo build"}}]}});
    let r = helper("agent-r1", "claude", format!("{call}\n"));
    assert!(e.helpers_busy("ask"), "a resumed helper counted as done");
    std::fs::remove_file(r).unwrap();
    // a reply that hit a limit or failed isn't a tool call: it's over
    let failed = serde_json::json!({"type":"assistant","message":{"role":"assistant","stop_reason":"stop_sequence","model":"<synthetic>","content":[{"type":"text","text":"API Error"}]}});
    let p = helper("agent-f1", "claude", format!("{failed}\n"));
    assert_eq!(
        mimetic::transcript::claude::mid_turn(&p.to_string_lossy()),
        Some(false)
    );
    assert!(!e.helpers_busy("ask"));
    // a Codex helper works from its task start to its task end
    let ev = |t: &str| serde_json::json!({"type":"event_msg","payload":{"type":t}});
    let c = helper("codex-1", "codex", format!("{}\n", ev("task_started")));
    assert!(e.helpers_busy("ask"));
    std::fs::write(
        &c,
        format!("{}\n{}\n", ev("task_started"), ev("task_complete")),
    )
    .unwrap();
    assert!(!e.helpers_busy("ask"));
}

#[tokio::test]
async fn a_new_ask_is_said_once_the_last_nudge_is_15_minutes_old() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ledger.db");
    let at = |line| mimetic::model::Pointer {
        path: "x.jsonl".into(),
        line,
    };
    let mut e = engine_at(&db);
    let p = e
        .ledger
        .add_prompt("t", "fix the scroll jump", &at(1))
        .unwrap()
        .unwrap();
    e.ledger
        .add_todo("t", Some(p), "fix the scroll jump")
        .unwrap();
    assert!(e.on_stop("t").unwrap().is_some());
    e.ledger
        .add_todo("t", Some(p), "rename the settings tab")
        .unwrap();
    assert!(e.on_stop("t").unwrap().is_none());
    let old = (chrono::Utc::now() - chrono::Duration::minutes(20)).to_rfc3339();
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute("UPDATE verdicts SET at=?1", [old])
        .unwrap();
    assert!(e.on_stop("t").unwrap().is_some());
}

#[test]
fn a_draft_from_before_you_turned_sending_on_doesnt_count_as_said() {
    let at = mimetic::model::Pointer {
        path: "x.jsonl".into(),
        line: 1,
    };
    let mut e = engine();
    let p = e
        .ledger
        .add_prompt("t", "fix the scroll jump", &at)
        .unwrap()
        .unwrap();
    e.ledger
        .add_todo("t", Some(p), "fix the scroll jump")
        .unwrap();
    // drafted while sending was off
    assert!(e.on_stop("t").unwrap().is_some());
    assert!(e.on_stop("t").unwrap().is_none());
    // sending on: nothing was sent yet, so it goes
    assert!(e.on_stop_sending("t", true).unwrap().is_some());
}

#[test]
fn mimetics_own_message_sent_through_t3_is_never_your_ask_or_a_brief() {
    use mimetic::model::EventKind;
    use mimetic::transcript::user_kind;
    let m = "[T3 Code: this message came through T3 Code's tools, not from the user typing in this chat.]\n\n[Mimetic, speaking for you]\ndid this get done? add a dark mode toggle\nif not, can you finish it?";
    assert_eq!(user_kind(m), None);
    // another agent's message through T3 is still a brief
    assert!(matches!(
        user_kind(
            "[T3 Code: the agent in T3 thread x sent this message, not the user.] Add the export button."
        ),
        Some(EventKind::Relayed { .. })
    ));
}

#[tokio::test]
async fn a_message_goes_into_a_t3_thread_through_t3s_own_tool() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("sent.txt");
    let cli = dir.path().join("t3");
    std::fs::write(
        &cli,
        format!(
            "#!/bin/sh\necho \"$@\" > '{0}'\ncat >> '{0}'\n",
            log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&cli, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    // SAFETY: no other test reads this variable
    unsafe { std::env::set_var("MIMETIC_T3_CLI", &cli) };
    // another test's process can briefly hold a just-written script open ("text file busy")
    let mut sent = None;
    for _ in 0..20 {
        if let Ok(x) = mimetic::t3::send(
            "thread-7",
            "[Mimetic, speaking for you]\ndid this get done?",
        )
        .await
        {
            sent = Some(x);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(sent, Some(mimetic::t3::Sent::Yes));
    assert_eq!(
        std::fs::read_to_string(&log).unwrap(),
        "thread send thread-7 -\n[Mimetic, speaking for you]\ndid this get done?"
    );
    // a failing tool is an error, so the Stop hook says it instead
    std::fs::write(&cli, "#!/bin/sh\necho 'no such thread' >&2\nexit 1\n").unwrap();
    let mut err = String::new();
    for _ in 0..20 {
        err = mimetic::t3::send("thread-7", "x")
            .await
            .unwrap_err()
            .to_string();
        if err.contains("no such thread") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(err.contains("no such thread"), "{err}");
    unsafe { std::env::remove_var("MIMETIC_T3_CLI") };
}

#[tokio::test]
async fn the_stop_after_mimetic_spoke_through_t3_is_the_agents_answer() {
    let dir = tempfile::tempdir().unwrap();
    let path = asking_chat(dir.path(), "The cache is in.");
    let mut e = engine();
    e.ledger.set_watched(&["ask".to_string()]).unwrap();
    e.ledger.set_sending("ask", true).unwrap();
    // your message was read long before Mimetic spoke
    e.ingest_file(Harness::Claude, &path).await.unwrap();
    e.spoke_in_t3.insert("ask".to_string());
    // drafted at most, never sent
    let n = e.on_hook(Harness::Claude, &stop_in(&path)).await.unwrap();
    assert!(n.is_none_or(|n| !n.send));
    // only that one stop
    assert!(e.spoke_in_t3.is_empty());
    // and you writing clears it, so your next stop isn't taken for the agent's answer
    e.spoke_in_t3.insert("ask".to_string());
    let more = serde_json::json!({"type":"user","sessionId":"ask","cwd":"/Users/you/acme/cafe","timestamp":"2026-12-02T10:10:00Z","message":{"role":"user","content":"Also add a test for the cache"}});
    let mut t = std::fs::read_to_string(&path).unwrap();
    t.push_str(&format!("{more}\n"));
    std::fs::write(&path, t).unwrap();
    e.ingest_file(Harness::Claude, &path).await.unwrap();
    assert!(e.spoke_in_t3.is_empty());
    // a fresh chat: what goes out says it's from Mimetic
    let mut f = engine();
    f.ledger.set_watched(&["ask".to_string()]).unwrap();
    f.ledger.set_sending("ask", true).unwrap();
    let n = f
        .on_hook(Harness::Claude, &stop_in(&path))
        .await
        .unwrap()
        .unwrap();
    assert!(n.send);
    assert!(n.message().starts_with("[Mimetic, speaking for you]\n"));
}

#[test]
fn what_to_leave_be_and_the_agents_own_pick_are_not_to_dos() {
    use mimetic::extract::heuristic;
    for p in [
        "Leave weather out.",
        "leave out the weather tab",
        "Leave the footer alone",
        "Sounds good. Do your pick.",
        "Go with your recommendation",
        "Do what you suggested",
    ] {
        assert!(heuristic(p, &[]).is_empty(), "{p}: {:?}", heuristic(p, &[]));
    }
    // real asks that only share words with those stay
    for p in [
        "Leave a comment on the PR explaining the change",
        "Leave a note in the README about opting out of analytics",
        "Retry your call to the API when it returns 401",
        "Fix the crash in your callback handler",
        "Use your pick of icon and add it to the toolbar",
        "Implement what you suggested for the cache",
        "Add a 'your choice' badge to the pricing card",
        "Leave a comment explaining why the flag is left out",
        "Leave a way to opt out",
        "Leave a button to log out",
    ] {
        assert_eq!(heuristic(p, &[]), vec![p.to_string()], "{p}");
    }
}

#[test]
fn a_helper_reporting_back_is_not_your_ask_or_a_brief() {
    use mimetic::transcript::user_kind;
    let report = "<task-notification>\n<task-id>a1</task-id>\n<status>completed</status>\n<summary>Agent \"Customer test\" finished</summary>\n<result>Works. Fix: drop the old names from the descriptions.</result>\n</task-notification>";
    assert_eq!(user_kind(report), None);
}

#[test]
fn a_delegated_task_reporting_back_is_not_your_ask_or_a_brief() {
    use mimetic::transcript::user_kind;
    let report = "Delegated task node:delegated-task:command%3Amcp%3Aa1%3Adelegate-task%3Ab2 (Review the cache PR) in child thread thread:delegated-task:command%3Amcp%3Aa1 [completed]:\n## Review: request changes\n\nFix: drop the old names from the descriptions.\n- Add contract tests that use the doc's examples verbatim";
    assert_eq!(user_kind(report), None);
}

#[test]
fn a_quoted_earlier_reply_is_cut_from_your_message() {
    use mimetic::model::EventKind;
    use mimetic::transcript::user_kind;
    let msg = "[assistant-quote-1] ran it\n\n<assistant_citations>\nThe following excerpts were selected from earlier assistant responses.\n[{\"id\": \"assistant-quote-1\", \"citation\": {\"start\": 1120, \"text\": \"cargo login\"}}]\n</assistant_citations>";
    assert_eq!(
        user_kind(msg),
        Some(EventKind::UserPrompt {
            text: "ran it".into()
        })
    );
}

#[tokio::test]
async fn another_agent_speaking_in_a_chat_you_started_asks_nothing_of_it() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("mine.jsonl");
    let mk = |v: serde_json::Value| v.to_string() + "\n";
    let you = mk(
        serde_json::json!({"type":"user","sessionId":"mine","cwd":"/Users/you/acme","timestamp":"2026-12-02T10:00:00Z","message":{"role":"user","content":"Add a cache for the menu"}}),
    );
    let other = mk(
        serde_json::json!({"type":"user","sessionId":"mine","cwd":"/Users/you/acme","timestamp":"2026-12-02T10:05:00Z","message":{"role":"user","content":"Another Claude session sent a message:\n<cross-session-message from=\"uds:/tmp/x.sock\" from-name=\"Fix the map\">\nStatus: merged. Next, rebuild the tiles and refresh the course file.\n</cross-session-message>"}}),
    );
    std::fs::write(&p, format!("{you}{other}")).unwrap();
    let mut e = engine();
    e.ingest_file(Harness::Claude, &p.to_string_lossy())
        .await
        .unwrap();
    let texts: Vec<String> = e
        .ledger
        .todos("mine")
        .unwrap()
        .into_iter()
        .map(|t| t.text)
        .collect();
    assert_eq!(texts, vec!["Add a cache for the menu"]);
}

#[tokio::test]
async fn reports_saved_as_asks_in_your_chat_are_forgotten_once() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ledger.db");
    let p = dir.path().join("mine.jsonl");
    let mk = |v: serde_json::Value| v.to_string() + "\n";
    let you = mk(
        serde_json::json!({"type":"user","sessionId":"mine","timestamp":"2026-12-02T10:00:00Z","message":{"role":"user","content":"Add a cache for the menu"}}),
    );
    let report = mk(
        serde_json::json!({"type":"user","sessionId":"mine","timestamp":"2026-12-02T10:05:00Z","message":{"role":"user","content":"Delegated task node:delegated-task:x (Review) in child thread thread:delegated-task:x [completed]:\nAdd contract tests in `menu.test.ts`"}}),
    );
    let again = mk(
        serde_json::json!({"type":"user","sessionId":"mine","timestamp":"2026-12-02T10:06:00Z","message":{"role":"user","content":"Delegated task node:delegated-task:y (Build) in child thread thread:delegated-task:y [completed]:\nKeep the old icon"}}),
    );
    // saved before messages had a time: yours all the same
    let older = mk(
        serde_json::json!({"type":"user","sessionId":"mine","timestamp":"2026-12-02T10:07:00Z","message":{"role":"user","content":"Fix the scroll jump"}}),
    );
    std::fs::write(&p, format!("{you}{report}{again}{older}")).unwrap();
    let sub = dir.path().join("sub.jsonl");
    let brief = mk(
        serde_json::json!({"type":"user","sessionId":"sub","timestamp":"2026-12-02T10:01:00Z","message":{"role":"user","content":"Another Claude session sent a message: Draw the map tiles"}}),
    );
    std::fs::write(&sub, brief).unwrap();
    let path = p.to_string_lossy().to_string();
    let sub_path = sub.to_string_lossy().to_string();
    let at = |path: &str, line| mimetic::model::Pointer {
        path: path.to_string(),
        line,
    };
    {
        let l = Ledger::open(&db).unwrap();
        l.upsert_thread("mine", "claude", None, Some(&path), None)
            .unwrap();
        l.set_title("mine", "Add a cache for the menu", "you")
            .unwrap();
        let mine = l
            .add_prompt("mine", "Add a cache for the menu", &at(&path, 1))
            .unwrap()
            .unwrap();
        l.set_prompt_at(mine, "2026-12-02T10:00:00Z").unwrap();
        l.add_todo("mine", Some(mine), "Add a cache for the menu")
            .unwrap();
        // saved the old way: header cut, no time
        let r = l
            .add_prompt(
                "mine",
                "Add contract tests in `menu.test.ts`",
                &at(&path, 2),
            )
            .unwrap();
        l.add_todo("mine", r, "Add contract tests in `menu.test.ts`")
            .unwrap();
        // one you marked yourself stays, with its message
        let r2 = l
            .add_prompt("mine", "Keep the old icon", &at(&path, 3))
            .unwrap();
        let kept = l.add_todo("mine", r2, "Keep the old icon").unwrap();
        l.mark_by_you(kept, false).unwrap();
        let old = l
            .add_prompt("mine", "Fix the scroll jump", &at(&path, 4))
            .unwrap();
        l.add_todo("mine", old, "Fix the scroll jump").unwrap();
        // a sub-agent's brief gives its own thread its to-dos
        l.upsert_thread("sub", "claude", None, Some(&sub_path), None)
            .unwrap();
        l.set_title("sub", "Draw the map tiles", "agent").unwrap();
        let b = l
            .add_prompt("sub", "Draw the map tiles", &at(&sub_path, 1))
            .unwrap();
        l.add_todo("sub", b, "Draw the map tiles").unwrap();
    }
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute_batch("PRAGMA user_version=7")
        .unwrap();
    let e = engine_at(&db);
    let left = |id: &str| -> Vec<String> {
        e.ledger
            .todos(id)
            .unwrap()
            .into_iter()
            .map(|t| t.text)
            .collect()
    };
    assert_eq!(
        left("mine"),
        vec![
            "Add a cache for the menu",
            "Keep the old icon",
            "Fix the scroll jump"
        ]
    );
    assert_eq!(e.ledger.prompts("mine").unwrap().len(), 3);
    assert_eq!(left("sub"), vec!["Draw the map tiles"]);
}

#[tokio::test]
async fn outside_t3_code_a_stop_still_speaks_while_you_are_here() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("cli.jsonl");
    let now = chrono::Utc::now();
    let user = serde_json::json!({"type":"user","sessionId":"cli","timestamp":(now - chrono::Duration::minutes(2)).to_rfc3339(),"message":{"role":"user","content":"Add a cache for the menu"}});
    let agent = serde_json::json!({"type":"assistant","sessionId":"cli","timestamp":now.to_rfc3339(),"message":{"role":"assistant","stop_reason":"end_turn","content":[{"type":"text","text":"I looked at the menu code."}]}});
    std::fs::write(&p, format!("{user}\n{agent}\n")).unwrap();
    let mut e = engine();
    e.ledger.set_watched(&["cli".to_string()]).unwrap();
    e.ledger.set_sending("cli", true).unwrap();
    let stop = serde_json::json!({"session_id":"cli","hook_event_name":"Stop","transcript_path":p.to_string_lossy(),"stop_hook_active":false});
    let n = e.on_hook(Harness::Claude, &stop).await.unwrap().unwrap();
    assert!(n.send, "only a stop can say it here, so it isn't held");
}

#[test]
fn a_held_nudge_t3_took_counts_as_said() {
    let at = mimetic::model::Pointer {
        path: "x.jsonl".into(),
        line: 1,
    };
    let mut e = engine();
    let p = e
        .ledger
        .add_prompt("t", "fix the scroll jump", &at)
        .unwrap()
        .unwrap();
    e.ledger
        .add_todo("t", Some(p), "fix the scroll jump")
        .unwrap();
    let n = e.on_stop_sending("t", true).unwrap().unwrap();
    e.sent_held(&n, "t3-t", None).unwrap();
    let kinds: Vec<String> = e
        .ledger
        .verdicts("t")
        .unwrap()
        .into_iter()
        .map(|v| v.kind)
        .collect();
    assert!(kinds.ends_with(&["nudged".to_string(), "sent_in_t3".to_string()]));
    assert!(e.on_stop_sending("t", true).unwrap().is_none());
}

#[tokio::test]
async fn when_the_next_step_is_yours_the_drop_waits_for_you() {
    let dir = tempfile::tempdir().unwrap();
    let path = asking_chat(
        dir.path(),
        "I couldn't grant the access: your saved login expired.\n\nRun `cloud auth login` in your terminal, then tell me, and I'll do the rest.",
    );
    let mut e = engine();
    e.ledger.set_watched(&["ask".to_string()]).unwrap();
    e.ledger.set_sending("ask", true).unwrap();
    let n = e.on_hook(Harness::Claude, &stop_in(&path)).await.unwrap();
    assert!(n.is_none(), "nudged while the agent waited on you");
    let v = e.ledger.verdicts("ask").unwrap();
    assert_eq!(v.last().unwrap().kind, "needs_you");
}

#[tokio::test]
async fn a_delegated_task_whose_report_is_on_its_way_still_counts_as_working() {
    let dir = tempfile::tempdir().unwrap();
    let path = asking_chat(dir.path(), "The review is running.");
    let mut e = engine();
    e.ledger
        .upsert_thread("ask", "claude", None, Some(&path), None)
        .unwrap();
    let t3 = |id: &str, subagent: bool, parent: Option<&str>| mimetic::t3::T3Thread {
        thread_id: id.into(),
        title: id.into(),
        project: None,
        subagent,
        parent: parent.map(str::to_string),
        archived: false,
        settled: false,
        last_visited: None,
        created: None,
        created_by: None,
    };
    e.t3.insert("ask".into(), t3("t3-ask", false, None));
    e.t3.insert(
        "child".into(),
        t3("thread:delegated-task:r1", true, Some("t3-ask")),
    );
    let now = chrono::Utc::now();
    let child = dir.path().join("child.jsonl");
    let done = serde_json::json!({"type":"assistant","timestamp":now.to_rfc3339(),"message":{"role":"assistant","stop_reason":"end_turn","content":[{"type":"text","text":"Approve."}]}});
    std::fs::write(&child, format!("{done}\n")).unwrap();
    e.ledger
        .upsert_thread(
            "child",
            "claude",
            None,
            Some(&child.to_string_lossy()),
            Some(&now.to_rfc3339()),
        )
        .unwrap();
    // finished, but T3 hasn't handed its report to the chat yet
    assert!(e.helpers_busy("ask"));
    // it came while the parent was busy: queued as an attachment, not a user line
    let report = serde_json::json!({"type":"attachment","timestamp":(now + chrono::Duration::seconds(40)).to_rfc3339(),"attachment":{"type":"queued_command","prompt":"Delegated task node:delegated-task:r1 (Review) in child thread thread:delegated-task:r1 [completed]:\nApprove."}});
    let mut parent = std::fs::read_to_string(&path).unwrap();
    parent.push_str(&format!("{report}\n"));
    std::fs::write(&path, parent).unwrap();
    assert!(!e.helpers_busy("ask"));
}

#[tokio::test]
async fn what_you_type_while_the_agent_works_is_yours() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("busy.jsonl");
    let mk = |v: serde_json::Value| v.to_string() + "\n";
    let first = mk(
        serde_json::json!({"type":"user","sessionId":"busy","timestamp":"2026-12-02T10:00:00Z","message":{"role":"user","content":"Add a cache for the menu"}}),
    );
    let enqueue = mk(
        serde_json::json!({"type":"queue-operation","operation":"enqueue","sessionId":"busy","timestamp":"2026-12-02T10:01:00Z","content":"Also add a dark mode toggle"}),
    );
    let queued = mk(
        serde_json::json!({"type":"attachment","sessionId":"busy","timestamp":"2026-12-02T10:01:00Z","attachment":{"type":"queued_command","prompt":"Also add a dark mode toggle","commandMode":"prompt"}}),
    );
    // a helper's report queued the same way is still not yours
    let report = mk(
        serde_json::json!({"type":"attachment","sessionId":"busy","timestamp":"2026-12-02T10:02:00Z","attachment":{"type":"queued_command","prompt":"<task-notification>\n<task-id>a1</task-id>\n<status>completed</status>\n<result>Fix: rename the flag.</result>\n</task-notification>","commandMode":"prompt"}}),
    );
    std::fs::write(&p, format!("{first}{enqueue}{queued}{report}")).unwrap();
    let mut e = engine();
    e.ingest_file(Harness::Claude, &p.to_string_lossy())
        .await
        .unwrap();
    let texts: Vec<String> = e
        .ledger
        .todos("busy")
        .unwrap()
        .into_iter()
        .map(|t| t.text)
        .collect();
    assert_eq!(
        texts,
        vec!["Add a cache for the menu", "Add a dark mode toggle"]
    );
    // and it counts as you speaking
    assert!(
        e.ledger
            .you_spoke_since("busy", "2026-12-02T10:00:30Z")
            .unwrap()
    );
}

#[tokio::test]
async fn only_what_you_queued_yourself_is_yours() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("q.jsonl");
    let mk = |v: serde_json::Value| v.to_string() + "\n";
    let lines = [
        serde_json::json!({"type":"user","sessionId":"q","timestamp":"2026-12-02T10:00:00Z","message":{"role":"user","content":"Add a cache for the menu"}}),
        // a helper's report, in the mode it really comes in
        serde_json::json!({"type":"attachment","sessionId":"q","timestamp":"2026-12-02T10:01:00Z","attachment":{"type":"queued_command","commandMode":"task-notification","prompt":"Fix the flag name"}}),
        // written by the harness
        serde_json::json!({"type":"attachment","sessionId":"q","timestamp":"2026-12-02T10:02:00Z","attachment":{"type":"queued_command","commandMode":"prompt","isMeta":true,"rowSource":"harness","prompt":"Rename the settings tab"}}),
        // another session's message
        serde_json::json!({"type":"attachment","sessionId":"q","timestamp":"2026-12-02T10:03:00Z","attachment":{"type":"queued_command","commandMode":"prompt","origin":{"kind":"peer"},"prompt":"Delete the old icons"}}),
        // yours, with a screenshot
        serde_json::json!({"type":"attachment","sessionId":"q","timestamp":"2026-12-02T10:04:00Z","attachment":{"type":"queued_command","commandMode":"prompt","origin":{"kind":"human"},"prompt":[{"type":"image","source":{}},{"type":"text","text":"Make the header sticky"}]}}),
        // only a screenshot: nothing to do
        serde_json::json!({"type":"attachment","sessionId":"q","timestamp":"2026-12-02T10:05:00Z","attachment":{"type":"queued_command","commandMode":"prompt","prompt":[{"type":"image","source":{}}]}}),
    ];
    std::fs::write(&p, lines.iter().map(|v| mk(v.clone())).collect::<String>()).unwrap();
    assert_eq!(
        mimetic::transcript::claude::mid_turn(&p.to_string_lossy()),
        Some(true),
        "a queued message at the end means it's about to work"
    );
    let mut e = engine();
    e.ingest_file(Harness::Claude, &p.to_string_lossy())
        .await
        .unwrap();
    let texts: Vec<String> = e
        .ledger
        .todos("q")
        .unwrap()
        .into_iter()
        .map(|t| t.text)
        .collect();
    assert_eq!(
        texts,
        vec!["Add a cache for the menu", "Make the header sticky"]
    );
}

#[tokio::test]
async fn a_follow_up_queued_for_a_sub_agent_is_its_brief() {
    let dir = tempfile::tempdir().unwrap();
    let sub_dir = dir.path().join("p").join("subagents");
    std::fs::create_dir_all(&sub_dir).unwrap();
    let p = sub_dir.join("agent-s1.jsonl");
    let mk = |v: serde_json::Value| v.to_string() + "\n";
    let first = mk(
        serde_json::json!({"type":"user","sessionId":"p","isSidechain":true,"timestamp":"2026-12-02T10:00:00Z","message":{"role":"user","content":"Draw the map tiles"}}),
    );
    let follow = mk(
        serde_json::json!({"type":"attachment","sessionId":"p","isSidechain":true,"timestamp":"2026-12-02T10:01:00Z","attachment":{"type":"queued_command","isMeta":true,"origin":{"kind":"coordinator"},"prompt":"Also draw the bunker tiles"}}),
    );
    std::fs::write(&p, format!("{first}{follow}")).unwrap();
    let mut e = engine();
    e.ingest_file(Harness::Claude, &p.to_string_lossy())
        .await
        .unwrap();
    let texts: Vec<String> = e
        .ledger
        .todos("p/agent-s1")
        .unwrap()
        .into_iter()
        .map(|t| t.text)
        .collect();
    assert!(texts.iter().any(|t| t.contains("bunker")), "{texts:?}");
    assert!(e.ledger.todos("p").unwrap().is_empty(), "not yours");
}

#[tokio::test]
async fn a_queued_message_doesnt_cut_off_the_proof_for_the_ask_before_it() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("w.jsonl");
    let mk = |v: serde_json::Value| v.to_string() + "\n";
    let lines = [
        serde_json::json!({"type":"user","sessionId":"w","timestamp":"2026-12-02T10:00:00Z","message":{"role":"user","content":"Add a cache for the menu"}}),
        serde_json::json!({"type":"attachment","sessionId":"w","timestamp":"2026-12-02T10:01:00Z","attachment":{"type":"queued_command","commandMode":"prompt","prompt":"Also add a dark mode toggle"}}),
        serde_json::json!({"type":"assistant","sessionId":"w","timestamp":"2026-12-02T10:02:00Z","message":{"role":"assistant","stop_reason":"tool_use","content":[{"type":"tool_use","id":"1","name":"Bash","input":{"command":"cargo test menu_cache"}}]}}),
        serde_json::json!({"type":"user","sessionId":"w","timestamp":"2026-12-02T10:03:00Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"1","content":"test menu_cache_hits ... ok"}]}}),
    ];
    std::fs::write(&p, lines.iter().map(|v| mk(v.clone())).collect::<String>()).unwrap();
    let mut e = engine();
    e.ingest_file(Harness::Claude, &p.to_string_lossy())
        .await
        .unwrap();
    // the judge looked once; then a long stretch of other work pushes the first ask out of
    // "lately", so the work right after it is what shows it
    e.review_prompt("w").unwrap();
    let more: String = (0..mimetic::engine::SEEN_CAP + 10)
        .map(|i| {
            mk(serde_json::json!({"type":"assistant","sessionId":"w","timestamp":"2026-12-02T10:10:00Z","message":{"role":"assistant","stop_reason":"end_turn","content":[{"type":"text","text":format!("Working on the toggle, step {i}.")}]}}))
        })
        .collect();
    let mut text = std::fs::read_to_string(&p).unwrap();
    text.push_str(&more);
    std::fs::write(&p, text).unwrap();
    e.ingest_file(Harness::Claude, &p.to_string_lossy())
        .await
        .unwrap();
    let (prompt, _) = e.review_prompt("w").unwrap().unwrap();
    let first = prompt
        .find("after to-do 1:")
        .expect("work after the first ask");
    let end = prompt[first..]
        .find("after to-do 2:")
        .or_else(|| prompt[first..].find("WHAT HAPPENED LATELY"))
        .map_or(prompt.len(), |i| first + i);
    assert!(
        prompt[first..end].contains("menu_cache_hits"),
        "the work after the first ask was cut off at the queued message:\n{prompt}"
    );
}

#[tokio::test]
async fn transcript_lines_mimetic_doesnt_know_are_noted_once_and_counted() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("shapes.jsonl");
    let mk = |v: serde_json::Value| v.to_string() + "\n";
    let lines = [
        // known, read or bookkeeping: nothing noted
        mk(
            serde_json::json!({"type":"user","sessionId":"shapes","timestamp":"2026-12-07T10:00:00Z","message":{"role":"user","content":"Add a search box to the menu"}}),
        ),
        mk(
            serde_json::json!({"type":"queue-operation","operation":"enqueue","sessionId":"shapes","content":"x"}),
        ),
        mk(
            serde_json::json!({"type":"attachment","sessionId":"shapes","attachment":{"type":"date","content":"today"}}),
        ),
        mk(
            serde_json::json!({"type":"user","sessionId":"shapes","message":{"role":"user","content":"<system-reminder>be brief</system-reminder>Make the box wider"}}),
        ),
        mk(
            serde_json::json!({"type":"user","sessionId":"shapes","message":{"role":"user","content":"<pasted_content id=\"a1\">Rename the menu</pasted_content>"}}),
        ),
        // new: an attachment twice, a top-level type, and a note in the user's seat
        mk(
            serde_json::json!({"type":"attachment","sessionId":"shapes","attachment":{"type":"brand_new_note","content":"x"}}),
        ),
        mk(
            serde_json::json!({"type":"attachment","sessionId":"shapes","attachment":{"type":"brand_new_note","content":"y"}}),
        ),
        mk(serde_json::json!({"type":"mystery-record","sessionId":"shapes"})),
        mk(
            serde_json::json!({"type":"user","sessionId":"shapes","message":{"role":"user","content":"<harness-ping kind=\"tick\">wake up</harness-ping>"}}),
        ),
    ];
    std::fs::write(&p, lines.concat()).unwrap();
    let mut e = engine();
    e.ingest_file(Harness::Claude, &p.to_string_lossy())
        .await
        .unwrap();
    let shapes = e.ledger.shapes().unwrap();
    let keys: Vec<(&str, u64)> = shapes.iter().map(|s| (s.key.as_str(), s.count)).collect();
    assert_eq!(
        keys,
        vec![
            ("claude:attachment:brand_new_note", 2),
            ("claude:type:mystery-record", 1),
            ("claude:user_tag:harness-ping", 1),
        ],
        "each line of a new shape counted, known ones never"
    );
    let first = &shapes[0];
    assert_eq!(first.first_line, 6);
    assert!(first.first_path.ends_with("shapes.jsonl"));

    // a later pass over new lines adds to it; where it first came stays
    let more = mk(
        serde_json::json!({"type":"attachment","sessionId":"shapes","attachment":{"type":"brand_new_note","content":"z"}}),
    );
    std::fs::write(&p, lines.concat() + &more).unwrap();
    e.ingest_file(Harness::Claude, &p.to_string_lossy())
        .await
        .unwrap();
    let again = e.ledger.shapes().unwrap();
    let note = again
        .iter()
        .find(|s| s.key == "claude:attachment:brand_new_note")
        .unwrap();
    assert_eq!((note.count, note.first_line), (3, 6));
    // and the state the dashboard reads carries them
    let st = mimetic::view::state(&e, 7, false).unwrap();
    assert_eq!(st.shapes.len(), 3);
}

#[test]
fn notes_riding_along_and_new_harness_tags_are_not_your_words() {
    use mimetic::model::EventKind;
    use mimetic::transcript::{unknown_tag, user_kind};
    // what you were looking at rides along with what you wrote: only your words stay
    let k = user_kind(
        "<preview-annotation-context>The attached image is a screenshot.</preview-annotation-context>\n\nthe back button is broken",
    );
    assert!(
        matches!(k, Some(EventKind::UserPrompt { ref text }) if text == "the back button is broken"),
        "{k:?}"
    );
    let k = user_kind(
        "<artifact-view-context artifact=\"x\">{\"mode\":\"canvas\"}</artifact-view-context>\nmake the dot red",
    );
    assert!(
        matches!(k, Some(EventKind::UserPrompt { ref text }) if text == "make the dot red"),
        "{k:?}"
    );
    // a slash command's instructions aren't yours; a fork's directive is the agent's brief
    assert!(
        user_kind("<create-pr-command>\n## Overview\nCreate a pull request\n</create-pr-command>")
            .is_none()
    );
    assert!(matches!(
        user_kind(
            "<fork-boilerplate>\nYou are a worker fork. Execute ONE directive.\n</fork-boilerplate>\nRun the tests"
        ),
        Some(EventKind::Relayed { .. })
    ));
    // tags rules know are not new; plain words and pasted text aren't either
    for known in [
        "<task-notification><status>completed</status></task-notification>",
        "<system-reminder>x</system-reminder>Fix the build",
        "<pasted_content id=\"b2\">Add tests</pasted_content>",
        "Fix the <div> in the header",
        "<3 thanks, now add the footer",
    ] {
        assert_eq!(unknown_tag(known), None, "{known}");
    }
    // Claude Code's note about its other sessions, behind reminders, isn't yours
    assert!(user_kind("<system-reminder>x</system-reminder>\n<side-sessions-event kind=\"done\">a side session finished</side-sessions-event>").is_none());
    // ordinary text that happens to start with "<" isn't a tag
    for words in [
        "<div class=\"a\">hi</div> why is this off",
        "<div> is misaligned on the settings page",
        "<https://example.com> is broken",
        "<Button onClick> fails, fix it",
        "<T> should be generic",
    ] {
        assert_eq!(unknown_tag(words), None, "{words}");
    }
    assert_eq!(
        unknown_tag("<harness-ping kind=\"tick\">wake up</harness-ping>").as_deref(),
        Some("harness-ping")
    );
    // a new note right behind a known one is still found
    assert_eq!(
        unknown_tag("<ide_opened_file>a.rs</ide_opened_file>\n<brand-new>x</brand-new>").as_deref(),
        Some("brand-new")
    );
    // a shape a later version learned stops showing
    use mimetic::transcript::known_now;
    assert!(known_now("claude:attachment:queued_command"));
    assert!(known_now("claude:user_tag:create-pr-command"));
    assert!(known_now("codex:event_msg:token_count"));
    assert!(!known_now("claude:attachment:brand_new_note"));
    assert!(!known_now("claude:user_tag:harness-ping"));
}

#[test]
fn harness_notes_saved_as_yours_are_forgotten_once() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ledger.db");
    let at = |line: u64| mimetic::model::Pointer {
        path: "chat.jsonl".into(),
        line,
    };
    {
        let l = Ledger::open(&db).unwrap();
        l.upsert_thread("chat", "claude", None, Some("chat.jsonl"), None)
            .unwrap();
        // another session's event, saved as yours before the rule knew it
        let ev = l
            .add_prompt(
                "chat",
                "<side-sessions-event kind=\"done\">the side session finished the export</side-sessions-event>",
                &at(1),
            )
            .unwrap();
        l.add_todo("chat", ev, "Finish the export").unwrap();
        // one you marked yourself keeps its message
        let marked = l
            .add_prompt(
                "chat",
                "<side-sessions-event kind=\"done\">rename the menu</side-sessions-event>",
                &at(2),
            )
            .unwrap();
        let kept = l.add_todo("chat", marked, "Rename the menu").unwrap();
        l.mark_by_you(kept, false).unwrap();
        // your own words that start with "<" stay
        let mine = l
            .add_prompt("chat", "<div> overlaps the footer, fix it", &at(3))
            .unwrap();
        l.add_todo("chat", mine, "Fix the div overlapping the footer")
            .unwrap();
    }
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute_batch("PRAGMA user_version=8")
        .unwrap();
    let e = engine_at(&db);
    let left: Vec<String> = e
        .ledger
        .todos("chat")
        .unwrap()
        .into_iter()
        .map(|t| t.text)
        .collect();
    assert_eq!(
        left,
        vec!["Rename the menu", "Fix the div overlapping the footer"]
    );
    assert_eq!(e.ledger.prompts("chat").unwrap().len(), 2);
}

fn claude_user(sid: &str, t: &str) -> String {
    serde_json::json!({"type":"user","sessionId":sid,"cwd":"/Users/you/acme/cafe","message":{"role":"user","content":t}}).to_string()
}
fn claude_agent(sid: &str, t: &str) -> String {
    serde_json::json!({"type":"assistant","sessionId":sid,"message":{"role":"assistant","content":[{"type":"text","text":t}]}}).to_string()
}
fn claude_tool(sid: &str, name: &str, input: serde_json::Value) -> String {
    serde_json::json!({"type":"assistant","sessionId":sid,"message":{"role":"assistant","stop_reason":"tool_use","content":[{"type":"tool_use","id":"tu","name":name,"input":input}]}}).to_string()
}
fn claude_result(sid: &str, out: &str, err: bool) -> String {
    serde_json::json!({"type":"user","sessionId":sid,"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu","content":out,"is_error":err}]}}).to_string()
}

/// Mark a to-do claimed at `line`, the way a review that saw only the agent's word leaves it.
fn claim(e: &Engine, thread: &str, path: &str, line: u64) -> i64 {
    let t = e.ledger.todos(thread).unwrap().into_iter().next().unwrap();
    e.ledger
        .set_todo(
            t.id,
            "claimed",
            &[mimetic::ledger::Evidence {
                note: format!("claimed: claude: the agent said so (L{line}: done)"),
                at: mimetic::model::Pointer {
                    path: path.to_string(),
                    line,
                },
            }],
        )
        .unwrap();
    t.id
}

/// The P number of the first proof line in `prompt` that contains `text`.
fn proof_number(prompt: &str, text: &str) -> u64 {
    prompt
        .lines()
        .find(|l| l.starts_with('P') && l.contains(text))
        .and_then(|l| l[1..].split_whitespace().next()?.parse().ok())
        .unwrap_or_else(|| panic!("no proof line with {text:?} in:\n{prompt}"))
}

#[tokio::test]
async fn a_claim_whose_proof_came_earlier_in_the_chat_settles() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("menu.jsonl");
    let s = "menu";
    let lines = [
        claude_user(s, "Translate the menu into German"),
        claude_tool(s, "Bash", serde_json::json!({"command":"./l10n apply de"})),
        claude_result(s, "applied 40 units to de.json; check passed", false),
        claude_agent(s, "All 40 menu units are in German and the check passed."),
    ];
    std::fs::write(&p, lines.join("\n") + "\n").unwrap();
    let path = p.to_string_lossy().to_string();
    let mut e = engine();
    e.ingest_file(Harness::Claude, &path).await.unwrap();
    let id = claim(&e, s, &path, 4);

    let prompt = e.proof_prompt(s).unwrap().expect("a claim to check");
    assert!(
        prompt.contains("TO-DO 1: Translate the menu into German"),
        "{prompt}"
    );
    let k = proof_number(&prompt, "check passed");
    let answer = format!(
        "[{{\"id\":1,\"status\":\"done\",\"proof\":{k},\"why\":\"the apply check passed\"}}]"
    );
    assert_eq!(e.apply_proof(s, &answer, "claude").unwrap(), 1);
    let t = e
        .ledger
        .todos(s)
        .unwrap()
        .into_iter()
        .find(|t| t.id == id)
        .unwrap();
    assert_eq!(t.status, "done");
    assert_eq!(
        t.evidence[0].at.line, 3,
        "the result is the proof: {:?}",
        t.evidence
    );
    assert!(
        t.evidence[0]
            .note
            .starts_with("proof: claude: the apply check passed"),
        "{:?}",
        t.evidence
    );

    // a later review that sees only the claim line doesn't undo the proof it wasn't shown
    let (_, ids) = e.review_prompt(s).unwrap().unwrap();
    let n = ids.iter().position(|i| *i == id).unwrap() + 1;
    let answer =
        format!("[{{\"id\":{n},\"status\":\"claimed\",\"line\":4,\"why\":\"only said so\"}}]");
    e.apply_review(s, &ids, &answer, "claude").unwrap();
    let t = e
        .ledger
        .todos(s)
        .unwrap()
        .into_iter()
        .find(|t| t.id == id)
        .unwrap();
    assert_eq!(t.status, "done", "{:?}", t.evidence);
    assert_eq!(t.evidence[0].at.line, 3);
}

#[tokio::test]
async fn a_claim_whose_work_a_helper_did_settles_from_the_helpers_transcript() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path().join("par.jsonl");
    let sub_dir = dir.path().join("par").join("subagents");
    std::fs::create_dir_all(&sub_dir).unwrap();
    let child = sub_dir.join("agent-abc123def.jsonl");
    let s = "par";
    std::fs::write(
        &parent,
        [
            claude_user(s, "Build the export button"),
            claude_tool(s, "Agent", serde_json::json!({"description":"export button","prompt":"Build the export button"})),
            claude_result(s, "The button is in. agentId: abc123def", false),
            claude_agent(s, "The export button is built."),
        ]
        .join("\n")
            + "\n",
    )
    .unwrap();
    std::fs::write(
        &child,
        [
            claude_user(s, "Build the export button"),
            claude_tool(s, "Write", serde_json::json!({"file_path":"src/export.rs"})),
            claude_result(s, "File created successfully at: src/export.rs", false),
            claude_agent(s, "Done."),
        ]
        .join("\n")
            + "\n",
    )
    .unwrap();
    let (pp, cp) = (
        parent.to_string_lossy().to_string(),
        child.to_string_lossy().to_string(),
    );
    let mut e = engine();
    e.ingest_file(Harness::Claude, &pp).await.unwrap();
    e.ingest_file(Harness::Claude, &cp).await.unwrap();
    let id = claim(&e, s, &pp, 4);

    let prompt = e.proof_prompt(s).unwrap().expect("a claim to check");
    let k = proof_number(&prompt, "File created successfully at: src/export.rs");
    let answer = format!(
        "[{{\"id\":1,\"status\":\"done\",\"proof\":\"P{k}\",\"why\":\"the helper wrote it\"}}]"
    );
    assert_eq!(e.apply_proof(s, &answer, "claude").unwrap(), 1);
    let t = e
        .ledger
        .todos(s)
        .unwrap()
        .into_iter()
        .find(|t| t.id == id)
        .unwrap();
    assert_eq!(t.status, "done");
    assert!(
        t.evidence[0]
            .at
            .path
            .ends_with("par/subagents/agent-abc123def.jsonl"),
        "points into the helper's transcript: {:?}",
        t.evidence
    );
    assert_eq!(t.evidence[0].at.line, 3);
}

#[tokio::test]
async fn a_claim_without_proof_stays_claimed_and_is_asked_about_once() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("deploy.jsonl");
    let s = "deploy";
    let lines = [
        claude_user(s, "Run the migration on staging"),
        claude_tool(
            s,
            "Bash",
            serde_json::json!({"command":"./migrate staging"}),
        ),
        claude_result(s, "error: connection refused", true),
        claude_agent(s, "The migration ran on staging."),
    ];
    std::fs::write(&p, lines.join("\n") + "\n").unwrap();
    let path = p.to_string_lossy().to_string();
    let mut e = engine();
    e.ingest_file(Harness::Claude, &path).await.unwrap();
    let id = claim(&e, s, &path, 4);

    let prompt = e.proof_prompt(s).unwrap().expect("a claim to check");
    // a failed run cited as proof doesn't settle it
    let k = proof_number(&prompt, "connection refused");
    let answer = format!("[{{\"id\":1,\"status\":\"done\",\"proof\":{k},\"why\":\"it ran\"}}]");
    assert_eq!(e.apply_proof(s, &answer, "claude").unwrap(), 0);
    let t = e
        .ledger
        .todos(s)
        .unwrap()
        .into_iter()
        .find(|t| t.id == id)
        .unwrap();
    assert_eq!(t.status, "claimed");
    // asked once: the same claim isn't asked about again
    assert!(e.proof_prompt(s).unwrap().is_none());

    // a new claim (the agent said it again, later) is checked anew; a helper-less claim with
    // nothing that led to it is settled as a claim without asking
    let more = [claude_agent(s, "Retried; it's fine now.")];
    std::fs::write(&p, lines.join("\n") + "\n" + &more.join("\n") + "\n").unwrap();
    e.ingest_file(Harness::Claude, &path).await.unwrap();
    claim(&e, s, &path, 5);
    let again = e
        .proof_prompt(s)
        .unwrap()
        .expect("the new claim is asked about");
    assert!(again.contains("connection refused"), "{again}");
    // an answer that isn't JSON leaves it to ask again
    assert_eq!(e.apply_proof(s, "no idea", "claude").unwrap(), 0);
    assert!(e.proof_prompt(s).unwrap().is_some());
}

#[tokio::test]
async fn only_a_result_shown_under_that_to_do_proves_it() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("two.jsonl");
    let s = "two";
    let lines = [
        claude_user(s, "Add a dark mode toggle"),
        claude_tool(s, "Edit", serde_json::json!({"file_path":"src/theme.rs"})),
        claude_result(s, "The file src/theme.rs has been updated.", false),
        claude_agent(s, "Dark mode is in."),
        claude_user(s, "Add a font size setting"),
        claude_tool(s, "Edit", serde_json::json!({"file_path":"src/fonts.rs"})),
        claude_result(s, "The file src/fonts.rs has been updated.", false),
        claude_agent(s, "Font size is in."),
    ];
    std::fs::write(&p, lines.join("\n") + "\n").unwrap();
    let path = p.to_string_lossy().to_string();
    let mut e = engine();
    e.ingest_file(Harness::Claude, &path).await.unwrap();
    let todos = e.ledger.todos(s).unwrap();
    assert_eq!(todos.len(), 2, "{todos:?}");
    let ev = |line: u64| {
        vec![mimetic::ledger::Evidence {
            note: "claimed: claude: said so".into(),
            at: mimetic::model::Pointer {
                path: path.clone(),
                line,
            },
        }]
    };
    e.ledger.set_todo(todos[0].id, "claimed", &ev(4)).unwrap();
    e.ledger.set_todo(todos[1].id, "claimed", &ev(8)).unwrap();

    let prompt = e.proof_prompt(s).unwrap().expect("two claims to check");
    let theme_ran = proof_number(&prompt, "Edit {");
    let fonts = proof_number(&prompt, "src/fonts.rs has been updated");
    // to-do 1 citing to-do 2's result, or a "ran" line rather than a result: neither counts
    let answer = format!(
        "[{{\"id\":1,\"status\":\"done\",\"proof\":{fonts},\"why\":\"x\"}},{{\"id\":2,\"status\":\"done\",\"proof\":{theme_ran},\"why\":\"x\"}}]"
    );
    assert_eq!(e.apply_proof(s, &answer, "claude").unwrap(), 0);
    assert!(
        e.ledger
            .todos(s)
            .unwrap()
            .iter()
            .all(|t| t.status == "claimed"),
        "{:?}",
        e.ledger.todos(s).unwrap()
    );
}

#[tokio::test]
async fn a_claim_with_nothing_that_led_to_it_is_settled_without_asking() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("bare.jsonl");
    let s = "bare";
    let lines = [
        claude_user(s, "Write the release notes"),
        claude_agent(s, "The release notes are written."),
    ];
    std::fs::write(&p, lines.join("\n") + "\n").unwrap();
    let path = p.to_string_lossy().to_string();
    let mut e = engine();
    e.ingest_file(Harness::Claude, &path).await.unwrap();
    claim(&e, s, &path, 2);
    assert!(
        e.proof_prompt(s).unwrap().is_none(),
        "nothing to show, nothing asked"
    );
    // and it's checked: a pass in flight or not, it isn't planned again
    assert!(e.proof_job(s).unwrap().is_none());
}

#[tokio::test]
async fn a_stop_that_waits_on_background_work_is_not_nudged() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("bg.jsonl");
    let now = chrono::Utc::now();
    let ts = |m: i64| (now - chrono::Duration::minutes(m)).to_rfc3339();
    let user = serde_json::json!({"type":"user","sessionId":"bg","timestamp":ts(9),"message":{"role":"user","content":"Add a cache for the menu"}});
    let call = serde_json::json!({"type":"assistant","sessionId":"bg","timestamp":ts(8),"message":{"role":"assistant","stop_reason":"tool_use","content":[{"type":"tool_use","id":"tu1","name":"Bash","input":{"command":"cargo test","run_in_background":true}}]}});
    let launched = serde_json::json!({"type":"user","sessionId":"bg","timestamp":ts(8),"toolUseResult":{"stdout":"","backgroundTaskId":"b1"},"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu1","content":"Command running in background with ID: b1."}]}});
    let rest = serde_json::json!({"type":"assistant","sessionId":"bg","timestamp":ts(7),"message":{"role":"assistant","stop_reason":"end_turn","content":[{"type":"text","text":"The tests are running; I'll continue when they report back."}]}});
    std::fs::write(&p, format!("{user}\n{call}\n{launched}\n{rest}\n")).unwrap();
    let mut e = engine();
    e.ledger.set_watched(&["bg".to_string()]).unwrap();
    e.ledger.set_sending("bg", true).unwrap();
    let stop = serde_json::json!({"session_id":"bg","hook_event_name":"Stop","transcript_path":p.to_string_lossy(),"stop_hook_active":false});
    assert!(e.on_hook(Harness::Claude, &stop).await.unwrap().is_none());
    assert!(
        !e.ledger
            .verdicts("bg")
            .unwrap()
            .iter()
            .any(|v| v.kind == "nudged" || v.kind == "would_nudge")
    );
    assert_eq!(
        e.ledger.verdicts("bg").unwrap().last().unwrap().kind,
        "busy"
    );
    // the job reports back, the agent answers and stops again: now the list is checked
    let report = serde_json::json!({"type":"user","sessionId":"bg","timestamp":ts(2),"message":{"role":"user","content":"<task-notification>\n<task-id>b1</task-id>\n<status>completed</status>\n<summary>Background command \"cargo test\" completed (exit code 0)</summary>\n</task-notification>"}});
    let done = serde_json::json!({"type":"assistant","sessionId":"bg","timestamp":ts(1),"message":{"role":"assistant","stop_reason":"end_turn","content":[{"type":"text","text":"The tests pass."}]}});
    let mut f = std::fs::OpenOptions::new().append(true).open(&p).unwrap();
    use std::io::Write;
    writeln!(f, "{report}\n{done}").unwrap();
    let n = e.on_hook(Harness::Claude, &stop).await.unwrap();
    assert!(n.is_some_and(|n| n.send));
}

#[test]
fn what_an_agent_waits_on_is_read_from_its_transcript() {
    use mimetic::transcript::claude::pending_work_in;
    let now = chrono::Utc::now();
    let ts = |m: i64| (now - chrono::Duration::minutes(m)).to_rfc3339();
    let pr = "https://github.com/example/app/pull/7";
    let lines = [
        // a command sent to the background, an async helper, a monitor
        serde_json::json!({"type":"user","timestamp":ts(30),"toolUseResult":{"backgroundTaskId":"b1"}}),
        serde_json::json!({"type":"user","timestamp":ts(30),"toolUseResult":{"isAsync":true,"status":"async_launched","agentId":"a1"}}),
        serde_json::json!({"type":"user","timestamp":ts(30),"toolUseResult":{"taskId":"m1","timeoutMs":1800000}}),
        // a helper that ran in the foreground isn't waited on
        serde_json::json!({"type":"user","timestamp":ts(30),"toolUseResult":{"status":"completed","agentId":"a2"}}),
        serde_json::json!({"type":"assistant","timestamp":ts(20),"message":{"content":[{"type":"tool_use","name":"mcp__t3-code__watch_pull_request","input":{"url":pr,"until":"merged"}}]}}),
    ];
    let text = |extra: &[serde_json::Value]| {
        lines
            .iter()
            .chain(extra)
            .map(|l| l.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    };
    let mut all = pending_work_in(&text(&[]), now);
    all.sort();
    assert_eq!(all, vec!["a1", "b1", pr, "m1"]);
    let reports = [
        // reports while it was busy are queued
        serde_json::json!({"type":"attachment","timestamp":ts(10),"attachment":{"type":"queued_command","prompt":"<task-notification>\n<task-id>a1</task-id>\n<status>completed</status>\n</task-notification>"}}),
        serde_json::json!({"type":"user","timestamp":ts(9),"message":{"content":"<task-notification>\n<task-id>b1</task-id>\n<status>killed</status>\n</task-notification>"}}),
        // TaskStop
        serde_json::json!({"type":"user","timestamp":ts(8),"toolUseResult":{"message":"Successfully stopped task: m1","task_id":"m1"}}),
        serde_json::json!({"type":"user","timestamp":ts(5),"message":{"content":format!("Pull request #7 ({pr}) was merged into main by someone as abc1234, so T3 Code stopped watching it.")}}),
    ];
    assert!(pending_work_in(&text(&reports), now).is_empty());
    // the agent stopped watching it itself
    let unwatch = serde_json::json!({"type":"assistant","timestamp":ts(5),"message":{"content":[{"type":"tool_use","name":"mcp__t3-code__unwatch_pull_request","input":{"url":pr}}]}});
    assert!(!pending_work_in(&text(&[unwatch]), now).contains(&pr.to_string()));
    // a job never heard from again stops counting after two hours
    let later = now + chrono::Duration::hours(3);
    assert!(pending_work_in(&text(&[]), later).is_empty());
    // T3 Code woke it about the PR: the stop after that is its answer
    let update = serde_json::json!({"type":"user","timestamp":ts(5),"message":{"content":format!("Update on pull request #7 ({pr}), which T3 Code is watching for you:\n- All 1 required check passed on abc1234.\n\nLook into each item and act on it as your task requires. This PR stays linked and watched.")}});
    assert!(!pending_work_in(&text(&[update]), now).contains(&pr.to_string()));
    // you wrote since: what it left running doesn't hold back what you asked
    let typed = serde_json::json!({"type":"user","timestamp":ts(4),"message":{"content":"Also fix the footer"}});
    assert!(pending_work_in(&text(&[typed]), now).is_empty());
    let queued = serde_json::json!({"type":"attachment","timestamp":ts(4),"attachment":{"type":"queued_command","prompt":"Also fix the footer"}});
    assert!(pending_work_in(&text(&[queued]), now).is_empty());
    // queued as blocks, with a screenshot, or a screenshot alone
    let blocks = serde_json::json!({"type":"attachment","timestamp":ts(4),"attachment":{"type":"queued_command","prompt":[{"type":"image","source":{}},{"type":"text","text":"Also fix the footer"}]}});
    assert!(pending_work_in(&text(&[blocks]), now).is_empty());
    let shot = serde_json::json!({"type":"user","timestamp":ts(4),"message":{"content":[{"type":"image","source":{}}]}});
    assert!(pending_work_in(&text(&[shot]), now).is_empty());
    // a helper's report or a skill's text isn't you writing
    let meta = serde_json::json!({"type":"user","isMeta":true,"timestamp":ts(4),"message":{"content":"Base directory for this skill: /x"}});
    assert_eq!(pending_work_in(&text(&[meta]), now).len(), 4);
    // a persistent monitor never reports finished, so it isn't waited on
    let watcher = serde_json::json!({"type":"user","timestamp":ts(3),"toolUseResult":{"taskId":"m2","timeoutMs":0,"persistent":true}});
    assert!(!pending_work_in(&text(&[watcher]), now).contains(&"m2".to_string()));
}

#[test]
fn a_waiting_answer_without_its_line_changes_nothing_it_shouldnt() {
    use mimetic::engine::Seen;
    use mimetic::ledger::Evidence;
    use mimetic::model::Pointer;
    let mut e = engine();
    let a = e.ledger.add_todo("t", None, "Add dark mode").unwrap();
    let b = e
        .ledger
        .add_todo("t", None, "Turn on the maps tools")
        .unwrap();
    let ev = |note: &str, line| Evidence {
        note: note.into(),
        at: Pointer {
            path: "x.jsonl".into(),
            line,
        },
    };
    // a claim from before the lines shown, and a wait on a key said long ago
    e.ledger
        .set_todo(a, "claimed", &[ev("claimed: added it", 40)])
        .unwrap();
    e.ledger
        .set_todo(
            b,
            "open",
            &[ev(
                "waiting: claude: needs a token (L41: send me a token)",
                41,
            )],
        )
        .unwrap();
    let q = e.seen.entry("t".into()).or_default();
    for line in 6000..6005 {
        q.push_back(Seen {
            at: None,
            line,
            kind: "assistant_message",
            text: "working".into(),
            verdict: "kept",
            todo: None,
        });
    }
    let (prompt, ids) = e.review_prompt("t").unwrap().unwrap();
    assert!(
        prompt.contains("[waiting] Turn on the maps tools"),
        "{prompt}"
    );
    let answer = r#"[{"id":1,"status":"waiting"},{"id":2,"status":"waiting"}]"#;
    e.apply_review("t", &ids, answer, "claude").unwrap();
    let t = e.ledger.todos("t").unwrap();
    assert_eq!(
        t[0].status, "claimed",
        "an uncited wait is just open: the old claim stands"
    );
    assert!(
        mimetic::engine::is_waiting(&t[1]),
        "the wait from a line no longer shown stands"
    );
}

#[test]
fn a_todo_waiting_on_you_is_not_nudged() {
    use mimetic::engine::Seen;
    let at = mimetic::model::Pointer {
        path: "x.jsonl".into(),
        line: 1,
    };
    let mut e = engine();
    let p = e
        .ledger
        .add_prompt("t", "turn on the maps tools", &at)
        .unwrap()
        .unwrap();
    e.ledger
        .add_todo("t", Some(p), "turn on the maps tools")
        .unwrap();
    e.seen.entry("t".into()).or_default().push_back(Seen {
        at: None,
        line: 40,
        kind: "assistant_message",
        text: "The tools stay off until there are keys. Create a Mapbox token, then tell me, and I'll switch them on.".into(),
        verdict: "kept",
        todo: None,
    });
    let (prompt, ids) = e.review_prompt("t").unwrap().unwrap();
    assert!(prompt.contains("- waiting:"), "{prompt}");
    let answer = r#"[{"id":1,"status":"waiting","line":40,"why":"needs a Mapbox token from you"}]"#;
    e.apply_review("t", &ids, answer, "claude").unwrap();
    let t = &e.ledger.todos("t").unwrap()[0];
    assert_eq!(t.status, "open");
    assert!(mimetic::engine::is_waiting(t));
    // nothing to say: it's yours, so the chat waits on you
    assert!(e.on_stop_sending("t", true).unwrap().is_none());
    let v = e.ledger.verdicts("t").unwrap();
    let last = v.last().unwrap();
    assert_eq!(last.kind, "needs_you");
    assert!(last.detail.contains("Mapbox token"), "{}", last.detail);
    // once the judge sees it open again, it's asked about
    let answer = r#"[{"id":1,"status":"open"}]"#;
    e.apply_review("t", &ids, answer, "claude").unwrap();
    assert!(e.on_stop_sending("t", true).unwrap().is_some());
}
