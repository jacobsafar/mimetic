//! The ledger: the only long-term memory Mimetic keeps. Goals (prompts), to-dos, decisions and
//! evidence pointers. Every model call is rebuilt from here, so the watcher never needs compaction.

use crate::model::Pointer;
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use std::path::Path;

pub struct Ledger {
    pub db: Connection,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Todo {
    pub id: i64,
    pub thread_id: String,
    pub text: String,
    /// open | claimed | done | dropped
    pub status: String,
    pub evidence: Vec<Evidence>,
}

#[derive(Debug, Clone, Serialize, serde::Deserialize, PartialEq)]
pub struct Evidence {
    pub note: String,
    pub at: Pointer,
}

#[derive(Debug, Clone, Serialize)]
pub struct Thread {
    pub id: String,
    pub title: Option<String>,
    /// "you" when you started it, "agent" when another agent handed it the work
    pub origin: String,
    pub harness: String,
    pub cwd: Option<String>,
    pub transcript: Option<String>,
    pub state: String,
    pub last_event_at: Option<String>,
    pub todos: Vec<Todo>,
    pub verdicts: Vec<Verdict>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Verdict {
    pub at: String,
    pub kind: String,
    pub detail: String,
}

impl Ledger {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        Self::init(Connection::open(path)?)
    }
    pub fn memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }
    fn init(db: Connection) -> Result<Self> {
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS threads(id TEXT PRIMARY KEY, harness TEXT NOT NULL, cwd TEXT, transcript TEXT,
               state TEXT NOT NULL DEFAULT 'working', last_event_at TEXT);
             CREATE TABLE IF NOT EXISTS prompts(id INTEGER PRIMARY KEY, thread_id TEXT NOT NULL, text TEXT NOT NULL,
               path TEXT NOT NULL, line INTEGER NOT NULL, UNIQUE(path, line));
             CREATE TABLE IF NOT EXISTS todos(id INTEGER PRIMARY KEY, thread_id TEXT NOT NULL, prompt_id INTEGER,
               text TEXT NOT NULL, status TEXT NOT NULL DEFAULT 'open', evidence TEXT NOT NULL DEFAULT '[]');
             CREATE TABLE IF NOT EXISTS offsets(path TEXT PRIMARY KEY, bytes INTEGER NOT NULL, lines INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS watched(thread_id TEXT PRIMARY KEY);
             CREATE TABLE IF NOT EXISTS verdicts(id INTEGER PRIMARY KEY, thread_id TEXT NOT NULL, at TEXT NOT NULL,
               kind TEXT NOT NULL, detail TEXT NOT NULL);",
        )?;
        // added after the first spike; ignore "duplicate column" on databases that have them
        for col in ["title TEXT", "origin TEXT NOT NULL DEFAULT 'you'"] {
            let _ = db.execute(&format!("ALTER TABLE threads ADD COLUMN {col}"), []);
        }
        // threads read before sub-agent briefs were recognized: mark them and drop their to-dos
        db.execute_batch(
            "UPDATE threads SET origin='agent' WHERE origin='you' AND (title LIKE 'Act as the %sub-agent%' OR title LIKE 'Context handoff (%' OR title LIKE 'The note below was written by the coordinator%' OR title LIKE '<coordinator-relay%');
             DELETE FROM todos WHERE thread_id IN (SELECT id FROM threads WHERE origin='agent');",
        )?;
        Ok(Self { db })
    }

    /// Name the thread after the first message in it, once. `origin` is "you" or "agent".
    pub fn set_title(&self, id: &str, title: &str, origin: &str) -> Result<()> {
        if title.trim().is_empty() {
            return Ok(());
        }
        self.db.execute(
            "UPDATE threads SET title=?2, origin=?3 WHERE id=?1 AND title IS NULL",
            params![id, title, origin],
        )?;
        Ok(())
    }

    pub fn upsert_thread(
        &self,
        id: &str,
        harness: &str,
        cwd: Option<&str>,
        transcript: Option<&str>,
        ts: Option<&str>,
    ) -> Result<()> {
        self.db.execute(
            "INSERT INTO threads(id, harness, cwd, transcript, last_event_at) VALUES(?1,?2,?3,?4,?5)
             ON CONFLICT(id) DO UPDATE SET cwd=COALESCE(?3,cwd), transcript=COALESCE(?4,transcript),
               last_event_at=COALESCE(?5,last_event_at)",
            params![id, harness, cwd, transcript, ts],
        )?;
        Ok(())
    }

    pub fn set_state(&self, id: &str, state: &str) -> Result<()> {
        self.db.execute(
            "UPDATE threads SET state=?2 WHERE id=?1",
            params![id, state],
        )?;
        Ok(())
    }

    /// Returns the new prompt id, or None if this transcript line was already recorded.
    pub fn add_prompt(&self, thread: &str, text: &str, at: &Pointer) -> Result<Option<i64>> {
        let n = self.db.execute(
            "INSERT OR IGNORE INTO prompts(thread_id, text, path, line) VALUES(?1,?2,?3,?4)",
            params![thread, text, at.path, at.line as i64],
        )?;
        Ok(if n == 0 {
            None
        } else {
            Some(self.db.last_insert_rowid())
        })
    }

    pub fn add_todo(&self, thread: &str, prompt_id: Option<i64>, text: &str) -> Result<i64> {
        self.db.execute(
            "INSERT INTO todos(thread_id, prompt_id, text) VALUES(?1,?2,?3)",
            params![thread, prompt_id, text],
        )?;
        Ok(self.db.last_insert_rowid())
    }

    pub fn todos(&self, thread: &str) -> Result<Vec<Todo>> {
        let mut st = self.db.prepare("SELECT id, thread_id, text, status, evidence FROM todos WHERE thread_id=?1 ORDER BY id")?;
        let rows = st.query_map([thread], |r| {
            let ev: String = r.get(4)?;
            Ok(Todo {
                id: r.get(0)?,
                thread_id: r.get(1)?,
                text: r.get(2)?,
                status: r.get(3)?,
                evidence: serde_json::from_str(&ev).unwrap_or_default(),
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn mark(&self, todo: i64, status: &str, ev: Option<Evidence>) -> Result<()> {
        let cur: String =
            self.db
                .query_row("SELECT evidence FROM todos WHERE id=?1", [todo], |r| {
                    r.get(0)
                })?;
        let mut list: Vec<Evidence> = serde_json::from_str(&cur).unwrap_or_default();
        if let Some(e) = ev
            && !list.contains(&e)
        {
            list.push(e);
        }
        self.db.execute(
            "UPDATE todos SET status=?2, evidence=?3 WHERE id=?1",
            params![todo, status, serde_json::to_string(&list)?],
        )?;
        Ok(())
    }

    pub fn verdict(&self, thread: &str, kind: &str, detail: &str) -> Result<()> {
        self.db.execute(
            "INSERT INTO verdicts(thread_id, at, kind, detail) VALUES(?1,?2,?3,?4)",
            params![thread, chrono::Utc::now().to_rfc3339(), kind, detail],
        )?;
        Ok(())
    }

    pub fn offset(&self, path: &str) -> Result<(u64, u64)> {
        Ok(self
            .db
            .query_row(
                "SELECT bytes, lines FROM offsets WHERE path=?1",
                [path],
                |r| Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u64)),
            )
            .optional()?
            .unwrap_or((0, 0)))
    }

    pub fn set_offset(&self, path: &str, bytes: u64, lines: u64) -> Result<()> {
        self.db.execute(
            "INSERT INTO offsets(path, bytes, lines) VALUES(?1,?2,?3) ON CONFLICT(path) DO UPDATE SET bytes=?2, lines=?3",
            params![path, bytes as i64, lines as i64],
        )?;
        Ok(())
    }

    pub fn threads(&self) -> Result<Vec<Thread>> {
        let mut st = self.db.prepare(
            "SELECT id, harness, cwd, transcript, state, last_event_at, title, origin FROM threads ORDER BY last_event_at DESC",
        )?;
        type Row = (
            String,
            String,
            Option<String>,
            Option<String>,
            String,
            Option<String>,
            Option<String>,
            String,
        );
        let base: Vec<Row> = st
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                ))
            })?
            .collect::<Result<_, _>>()?;
        base.into_iter()
            .map(
                |(id, harness, cwd, transcript, state, last, title, origin)| {
                    let todos = self.todos(&id)?;
                    let verdicts = self.verdicts(&id)?;
                    Ok(Thread {
                        id,
                        title,
                        origin,
                        harness,
                        cwd,
                        transcript,
                        state,
                        last_event_at: last,
                        todos,
                        verdicts,
                    })
                },
            )
            .collect()
    }

    /// The threads you attached a drop to. Only these show on the dashboard.
    pub fn set_watched(&self, ids: &[String]) -> Result<()> {
        self.db.execute("DELETE FROM watched", [])?;
        for id in ids {
            self.db
                .execute("INSERT OR IGNORE INTO watched(thread_id) VALUES(?1)", [id])?;
        }
        Ok(())
    }

    pub fn watched(&self) -> Result<std::collections::HashSet<String>> {
        let mut st = self.db.prepare("SELECT thread_id FROM watched")?;
        let rows = st.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Everything the user typed in a thread, oldest first.
    pub fn prompts(&self, thread: &str) -> Result<Vec<String>> {
        let mut st = self
            .db
            .prepare("SELECT text FROM prompts WHERE thread_id=?1 ORDER BY id")?;
        let rows = st.query_map([thread], |r| r.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn verdicts(&self, thread: &str) -> Result<Vec<Verdict>> {
        let mut st = self
            .db
            .prepare("SELECT at, kind, detail FROM verdicts WHERE thread_id=?1 ORDER BY id")?;
        let rows = st.query_map([thread], |r| {
            Ok(Verdict {
                at: r.get(0)?,
                kind: r.get(1)?,
                detail: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
}
