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
    /// the line of your message it came from, when that says more than the to-do itself
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    /// the to-do said so it stands on its own ("them" named), when your words lean on what came before
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plain: Option<String>,
}

/// The words around a to-do in the message it came from: its own line (and, for a bullet, the line
/// that introduces the list), when they say more than the to-do does.
pub fn context_of(prompt: &str, todo: &str) -> Option<String> {
    let key: Vec<String> = todo
        .split_whitespace()
        .take(3)
        .map(|w| w.to_lowercase())
        .collect();
    if key.is_empty() {
        return None;
    }
    let key = key.join(" ");
    let lines: Vec<&str> = prompt.lines().map(str::trim).collect();
    let i = lines.iter().position(|l| l.to_lowercase().contains(&key))?;
    let bullet = |l: &str| {
        l.starts_with(['-', '*', '•'])
            || l.split_once(['.', ')']).is_some_and(|(n, _)| {
                !n.is_empty() && n.len() <= 2 && n.chars().all(|c| c.is_ascii_digit())
            })
    };
    let mut ctx = lines[i].to_string();
    if bullet(lines[i])
        && let Some(head) = lines[..i]
            .iter()
            .rev()
            .find(|l| !l.is_empty() && !bullet(l))
    {
        ctx = format!("{head} {ctx}");
    }
    let ctx = ctx.split_whitespace().collect::<Vec<_>>().join(" ");
    if ctx.chars().count() < todo.chars().count() + 12 {
        return None;
    }
    // the whole line, so a nudge can quote you in full; only a runaway line is cut
    let mut out: String = ctx.chars().take(1000).collect();
    if ctx.chars().count() > 1000 {
        out.push('…');
    }
    Some(out)
}

impl Todo {
    /// You marked it done or not done yourself; nothing automatic changes it after that.
    pub fn by_you(&self) -> bool {
        self.evidence
            .last()
            .is_some_and(|e| e.note.starts_with(YOU))
    }
}

/// How a mark you made by hand is recorded.
pub const YOU: &str = "you: ";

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
             PRAGMA synchronous=NORMAL;
             CREATE TABLE IF NOT EXISTS seen(id INTEGER PRIMARY KEY, thread_id TEXT NOT NULL, at TEXT, line INTEGER NOT NULL,
               kind TEXT NOT NULL, text TEXT NOT NULL, verdict TEXT NOT NULL, todo INTEGER);
             CREATE INDEX IF NOT EXISTS seen_thread ON seen(thread_id, id);
             CREATE TABLE IF NOT EXISTS threads(id TEXT PRIMARY KEY, harness TEXT NOT NULL, cwd TEXT, transcript TEXT,
               state TEXT NOT NULL DEFAULT 'working', last_event_at TEXT);
             CREATE TABLE IF NOT EXISTS prompts(id INTEGER PRIMARY KEY, thread_id TEXT NOT NULL, text TEXT NOT NULL,
               path TEXT NOT NULL, line INTEGER NOT NULL, UNIQUE(path, line));
             CREATE TABLE IF NOT EXISTS todos(id INTEGER PRIMARY KEY, thread_id TEXT NOT NULL, prompt_id INTEGER,
               text TEXT NOT NULL, status TEXT NOT NULL DEFAULT 'open', evidence TEXT NOT NULL DEFAULT '[]');
             CREATE TABLE IF NOT EXISTS offsets(path TEXT PRIMARY KEY, bytes INTEGER NOT NULL, lines INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS watched(thread_id TEXT PRIMARY KEY);
             -- chats you let Mimetic send its nudge into (off unless you turn it on)
             CREATE TABLE IF NOT EXISTS sending(thread_id TEXT PRIMARY KEY);
             CREATE TABLE IF NOT EXISTS verdicts(id INTEGER PRIMARY KEY, thread_id TEXT NOT NULL, at TEXT NOT NULL,
               kind TEXT NOT NULL, detail TEXT NOT NULL);
             -- the dashboard and the drops ask for each thread's to-dos every couple of seconds
             CREATE INDEX IF NOT EXISTS todos_thread ON todos(thread_id, id);
             CREATE INDEX IF NOT EXISTS prompts_thread ON prompts(thread_id, id);
             CREATE INDEX IF NOT EXISTS verdicts_thread ON verdicts(thread_id, id);
             -- kinds of transcript line Mimetic doesn't know (a harness changed its format)
             CREATE TABLE IF NOT EXISTS shapes(key TEXT PRIMARY KEY, count INTEGER NOT NULL,
               first_path TEXT NOT NULL, first_line INTEGER NOT NULL, first_at TEXT NOT NULL, last_at TEXT NOT NULL);",
        )?;
        // added after the first spike; ignore "duplicate column" on databases that have them
        for col in ["title TEXT", "origin TEXT NOT NULL DEFAULT 'you'"] {
            let _ = db.execute(&format!("ALTER TABLE threads ADD COLUMN {col}"), []);
        }
        let _ = db.execute("ALTER TABLE todos ADD COLUMN plain TEXT", []);
        // when you sent a message, so a nudge already said isn't repeated until you speak again
        let _ = db.execute("ALTER TABLE prompts ADD COLUMN at TEXT", []);
        // threads read before sub-agent briefs were recognized: mark them and drop their to-dos
        db.execute_batch(
            "UPDATE threads SET origin='agent' WHERE origin='you' AND (title LIKE 'Act as the %sub-agent%' OR title LIKE 'Context handoff (%' OR title LIKE 'The note below was written by the coordinator%' OR title LIKE '<coordinator-relay%');",
        )?;
        let l = Self { db };
        l.one_path_per_file()?;
        Ok(l)
    }

    /// A transcript reached through a symlinked folder (`~/.claude-other/projects` pointing at
    /// `~/.claude/projects`) is one file. Rows recorded under the link's path are folded into the
    /// real path's, so nothing is read or counted twice.
    fn one_path_per_file(&self) -> Result<usize> {
        let paths: Vec<String> = {
            let mut st = self.db.prepare_cached(
                "SELECT path FROM prompts UNION SELECT path FROM offsets \
                 UNION SELECT transcript FROM threads WHERE transcript IS NOT NULL",
            )?;
            st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?
        };
        let mut n = 0;
        let tx = self.db.unchecked_transaction()?;
        for p in paths {
            let Some(real) = real_path(&p).filter(|r| *r != p) else {
                continue;
            };
            n += 1;
            tx.execute(
                "UPDATE threads SET transcript=?2 WHERE transcript=?1",
                params![p, real],
            )?;
            // a line recorded under both paths keeps the real one; to-dos follow it
            tx.execute(
                "UPDATE todos SET prompt_id=(SELECT r.id FROM prompts r, prompts d \
                   WHERE d.id=todos.prompt_id AND r.path=?2 AND r.line=d.line) \
                 WHERE prompt_id IN (SELECT d.id FROM prompts d JOIN prompts r \
                   ON r.line=d.line AND r.path=?2 WHERE d.path=?1)",
                params![p, real],
            )?;
            tx.execute(
                "DELETE FROM prompts WHERE path=?1 AND line IN (SELECT line FROM prompts WHERE path=?2)",
                params![p, real],
            )?;
            tx.execute("UPDATE prompts SET path=?2 WHERE path=?1", params![p, real])?;
            // the real path's read position wins; else the link's becomes the real one's
            tx.execute(
                "DELETE FROM offsets WHERE path=?1 AND EXISTS (SELECT 1 FROM offsets WHERE path=?2)",
                params![p, real],
            )?;
            tx.execute("UPDATE offsets SET path=?2 WHERE path=?1", params![p, real])?;
        }
        tx.commit()?;
        Ok(n)
    }

    /// Rows changed since the ledger was opened: when this hasn't moved, nothing on disk has.
    pub fn changes(&self) -> u64 {
        self.db.total_changes()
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
        // a hook may name the transcript through a symlinked folder; keep the real path
        let real = transcript.and_then(real_path);
        let transcript = real.as_deref().or(transcript);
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

    /// Once per ledger: drop to-dos today's extractor wouldn't find in their prompt (pasted output,
    /// story lines) and evidence today's rules wouldn't accept. `reextract` is false when to-dos
    /// came from a model, whose picks a heuristic shouldn't second-guess.
    pub fn recheck(&self, reextract: bool) -> Result<(usize, usize)> {
        let v: i64 = self.db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if v >= 9 {
            return Ok((0, 0));
        }
        // 8: harness notes found by the shape scan (another session's event, a slash command's
        // instructions) stopped being yours
        if v == 8 {
            let d = self.drop_new_notes()?;
            self.db.execute_batch("PRAGMA user_version=9")?;
            return Ok((d, 0));
        }
        // 4 to 7: since then other agents speaking in a chat you started (7) stopped being asks,
        // rules to keep, deferring to the agent and helpers' reports (6) too, and harness notes in
        // your seat (5) stopped being yours
        if (4..=7).contains(&v) {
            let mut d = 0;
            if v < 7 {
                d += self.drop_rules(reextract)? + self.drop_not_yours()?;
            }
            d += self.drop_relayed_in_yours()?;
            d += self.drop_new_notes()?;
            self.db.execute_batch("PRAGMA user_version=9")?;
            return Ok((d, 0));
        }
        let rows: Vec<(i64, Option<String>, String, String, String)> = {
            let mut st = self.db.prepare_cached(
                "SELECT t.id, p.text, t.text, t.status, t.evidence FROM todos t LEFT JOIN prompts p ON p.id=t.prompt_id",
            )?;
            st.query_map([], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })?
            .collect::<Result<_, _>>()?
        };
        let (mut dropped, mut reopened) = (0, 0);
        let tx = self.db.unchecked_transaction()?;
        for (id, prompt, text, status, ev) in rows {
            if reextract
                && let Some(p) = prompt
                && (crate::transcript::is_relayed(p.trim())
                    || !crate::extract::heuristic(&p, &[])
                        .iter()
                        .any(|f| f.eq_ignore_ascii_case(&text)))
            {
                tx.execute("DELETE FROM todos WHERE id=?1", [id])?;
                dropped += 1;
                continue;
            }
            if v >= 2 || (status != "claimed" && status != "done") {
                continue;
            }
            let list: Vec<Evidence> = serde_json::from_str(&ev).unwrap_or_default();
            let kept: Vec<Evidence> = list
                .into_iter()
                .filter(|e| crate::triage::still_proof(&text, &e.note))
                .collect();
            let next = if kept.iter().any(|e| !e.note.starts_with("claimed: ")) {
                "done"
            } else if !kept.is_empty() {
                "claimed"
            } else {
                "open"
            };
            if next != status {
                reopened += 1;
            }
            tx.execute(
                "UPDATE todos SET status=?2, evidence=?3 WHERE id=?1",
                params![id, next, serde_json::to_string(&kept)?],
            )?;
        }
        if v >= 2 {
            // versions 2 and 3 judged proof too loosely or too harshly. Threads you watch are judged again
            // from their transcripts: clear their proof and their read position.
            let watched: Vec<(String, Option<String>)> = {
                let mut st = tx.prepare_cached("SELECT w.thread_id, t.transcript FROM watched w LEFT JOIN threads t ON t.id=w.thread_id")?;
                st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<Result<_, _>>()?
            };
            for (id, path) in watched {
                reopened += tx.execute("UPDATE todos SET status='open', evidence='[]' WHERE thread_id=?1 AND status!='open'", [&id])?;
                tx.execute("DELETE FROM seen WHERE thread_id=?1", [&id])?;
                if let Some(p) = path {
                    let real = std::fs::canonicalize(&p)
                        .map(|x| x.to_string_lossy().to_string())
                        .unwrap_or(p.clone());
                    tx.execute(
                        "DELETE FROM offsets WHERE path=?1 OR path=?2",
                        params![p, real],
                    )?;
                }
            }
        }
        tx.commit()?;
        dropped += self.drop_rules(reextract)?;
        dropped += self.drop_not_yours()?;
        dropped += self.drop_relayed_in_yours()?;
        dropped += self.drop_new_notes()?;
        self.db.execute_batch("PRAGMA user_version=9")?;
        Ok((dropped, reopened))
    }

    /// Messages saved as yours that today's rules read as a harness note (they open with a tag a
    /// rule now knows): forgotten, with their to-dos unless you marked one yourself. Returns how
    /// many to-dos went.
    fn drop_new_notes(&self) -> Result<usize> {
        let rows: Vec<(i64, String)> = {
            let mut st = self.db.prepare(
                // only chats you started: a brief another agent wrote is saved without its
                // relay label, and read alone could look like a note
                "SELECT p.id, p.text FROM prompts p JOIN threads t ON t.id=p.thread_id
                     WHERE t.origin='you' AND ltrim(p.text) LIKE '<%'",
            )?;
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?
        };
        let mut dropped = 0;
        let tx = self.db.unchecked_transaction()?;
        for (pid, text) in rows {
            if crate::transcript::user_kind(&text).is_some() {
                continue;
            }
            let todos: Vec<(i64, String)> = {
                let mut st =
                    tx.prepare_cached("SELECT id, evidence FROM todos WHERE prompt_id=?1")?;
                st.query_map([pid], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<Result<_, _>>()?
            };
            // one you marked yourself keeps its message
            let marked = todos.iter().any(|(_, ev)| {
                serde_json::from_str::<Vec<Evidence>>(ev)
                    .is_ok_and(|e| e.iter().any(|e| e.note.starts_with(YOU)))
            });
            if marked {
                continue;
            }
            dropped += tx.execute("DELETE FROM todos WHERE prompt_id=?1", [pid])?;
            tx.execute("DELETE FROM prompts WHERE id=?1", [pid])?;
        }
        tx.commit()?;
        Ok(dropped)
    }

    /// Version 8: in a chat you started, what another agent said in your seat (a delegated task
    /// reporting back, another session's status) was saved as asks. Messages without a time are
    /// read again from their transcript line; one is forgotten with its to-dos (unless you marked
    /// one yourself) only when that line still holds the saved text and isn't yours.
    fn drop_relayed_in_yours(&self) -> Result<usize> {
        let rows: Vec<(i64, String, i64, String)> = {
            let mut st = self.db.prepare_cached(
                "SELECT p.id, p.path, p.line, p.text FROM prompts p JOIN threads t ON t.id=p.thread_id
                 WHERE t.origin='you' AND t.title IS NOT NULL AND p.at IS NULL",
            )?;
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                .collect::<Result<_, _>>()?
        };
        let mut by_path: std::collections::BTreeMap<String, Vec<(i64, u64, String)>> =
            Default::default();
        for (id, path, line, text) in rows {
            by_path
                .entry(path)
                .or_default()
                .push((id, line as u64, text));
        }
        let mut gone = Vec::new();
        for (path, wanted) in by_path {
            let Some(harness) = crate::transcript::detect(&path) else {
                continue;
            };
            let Ok(f) = std::fs::File::open(&path) else {
                continue;
            };
            let want: std::collections::HashSet<u64> = wanted.iter().map(|w| w.1).collect();
            let last = want.iter().copied().max().unwrap_or(0);
            let mut lines: std::collections::HashMap<u64, String> = Default::default();
            use std::io::BufRead;
            let mut r = std::io::BufReader::new(f);
            let mut buf = Vec::new();
            let mut n = 0u64;
            while n < last {
                buf.clear();
                if r.read_until(b'\n', &mut buf).unwrap_or(0) == 0 {
                    break;
                }
                n += 1;
                if want.contains(&n) {
                    let l = String::from_utf8_lossy(&buf);
                    lines.insert(n, l.trim_end_matches(['\n', '\r']).to_string());
                }
            }
            for (id, n, text) in wanted {
                let Some(raw) = lines.get(&n) else { continue };
                // the line must still be the one the message came from (a rewritten transcript
                // moves lines): its start appears in it, as JSON writes it
                let snippet: String = text.trim().chars().take(80).collect();
                let quoted = serde_json::to_string(&snippet).unwrap_or_default();
                let quoted = quoted.trim_matches('"');
                if quoted.is_empty() || !raw.contains(quoted) {
                    continue;
                }
                let yours = crate::transcript::parse(harness, &path, raw, n)
                    .iter()
                    .any(|e| matches!(e.kind, crate::model::EventKind::UserPrompt { .. }));
                if !yours {
                    gone.push(id);
                }
            }
        }
        let mut n = 0;
        let tx = self.db.unchecked_transaction()?;
        for pid in gone {
            let todos: Vec<(i64, String)> = {
                let mut st =
                    tx.prepare_cached("SELECT id, evidence FROM todos WHERE prompt_id=?1")?;
                st.query_map([pid], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<Result<_, _>>()?
            };
            let mut kept = false;
            for (id, ev) in todos {
                let by_you = serde_json::from_str::<Vec<Evidence>>(&ev)
                    .unwrap_or_default()
                    .iter()
                    .any(|e| e.note.starts_with(YOU));
                if by_you {
                    kept = true;
                } else {
                    n += tx.execute("DELETE FROM todos WHERE id=?1", [id])?;
                }
            }
            if !kept {
                tx.execute("DELETE FROM prompts WHERE id=?1", [pid])?;
            }
        }
        tx.commit()?;
        Ok(n)
    }

    /// Version 5: working rules in an agent's brief ("use your own build folder") are not to-dos.
    /// What you set by hand stays.
    /// Messages read as yours before Mimetic knew them for a harness's own notes (a PR update
    /// from T3 Code, a skill's instructions, a scheduled task) are forgotten, with the to-dos taken
    /// from them, unless you marked one yourself. Another agent's words are left as they were:
    /// a sub-agent's brief is where its to-dos come from.
    fn drop_not_yours(&self) -> Result<usize> {
        let prompts: Vec<(i64, String)> = {
            let mut st = self.db.prepare_cached("SELECT id, text FROM prompts")?;
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?
        };
        let mut n = 0;
        let tx = self.db.unchecked_transaction()?;
        for (pid, text) in prompts {
            // a whole skill message saved before only its arguments were: its to-dos may be the
            // skill's instructions, not yours
            let skill = text
                .trim_start()
                .starts_with("Base directory for this skill:");
            if !skill && crate::transcript::user_kind(&text).is_some() {
                continue;
            }
            let todos: Vec<(i64, String)> = {
                let mut st =
                    tx.prepare_cached("SELECT id, evidence FROM todos WHERE prompt_id=?1")?;
                st.query_map([pid], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<Result<_, _>>()?
            };
            let mut kept = false;
            for (id, ev) in todos {
                let by_you = serde_json::from_str::<Vec<Evidence>>(&ev)
                    .unwrap_or_default()
                    .iter()
                    .any(|e| e.note.starts_with(YOU));
                if by_you {
                    kept = true;
                } else {
                    n += tx.execute("DELETE FROM todos WHERE id=?1", [id])?;
                }
            }
            // a to-do you marked keeps the message it came from, for its context
            if !kept {
                tx.execute("DELETE FROM prompts WHERE id=?1", [pid])?;
            }
        }
        tx.commit()?;
        Ok(n)
    }

    fn drop_rules(&self, reextract: bool) -> Result<usize> {
        if !reextract {
            return Ok(0);
        }
        let rows: Vec<(i64, String, String)> = {
            let mut st = self
                .db
                .prepare_cached("SELECT id, text, evidence FROM todos")?;
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<Result<_, _>>()?
        };
        let mut n = 0;
        for (id, text, ev) in rows {
            let by_you = serde_json::from_str::<Vec<Evidence>>(&ev)
                .unwrap_or_default()
                .iter()
                .any(|e| e.note.starts_with(YOU));
            if !by_you && crate::extract::is_rule(&text) {
                n += self.db.execute("DELETE FROM todos WHERE id=?1", [id])?;
            }
        }
        Ok(n)
    }

    pub fn add_todo(&self, thread: &str, prompt_id: Option<i64>, text: &str) -> Result<i64> {
        self.db.execute(
            "INSERT INTO todos(thread_id, prompt_id, text) VALUES(?1,?2,?3)",
            params![thread, prompt_id, text],
        )?;
        Ok(self.db.last_insert_rowid())
    }

    pub fn todos(&self, thread: &str) -> Result<Vec<Todo>> {
        let mut st = self.db.prepare_cached(
            "SELECT t.id, t.thread_id, t.text, t.status, t.evidence, p.text, t.plain FROM todos t \
             LEFT JOIN prompts p ON p.id=t.prompt_id WHERE t.thread_id=?1 ORDER BY t.id",
        )?;
        let rows = st.query_map([thread], |r| {
            let ev: String = r.get(4)?;
            let text: String = r.get(2)?;
            let prompt: Option<String> = r.get(5)?;
            Ok(Todo {
                id: r.get(0)?,
                thread_id: r.get(1)?,
                context: prompt.and_then(|p| context_of(&p, &text)),
                text,
                status: r.get(3)?,
                evidence: serde_json::from_str(&ev).unwrap_or_default(),
                plain: r.get(6)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Where in the transcript each of a thread's to-dos was asked, and the message it came from:
    /// (to-do, path, line, message).
    pub fn asked_at(&self, thread: &str) -> Result<Vec<(i64, String, u64, String)>> {
        let mut st = self.db.prepare_cached(
            "SELECT t.id, p.path, p.line, p.text FROM todos t JOIN prompts p ON p.id=t.prompt_id WHERE t.thread_id=?1",
        )?;
        let rows = st.query_map([thread], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? as u64, r.get(3)?))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Say a to-do so it stands on its own. Your own words stay as they were.
    pub fn set_plain(&self, todo: i64, plain: &str) -> Result<()> {
        self.db.execute(
            "UPDATE todos SET plain=?2 WHERE id=?1",
            params![todo, plain],
        )?;
        Ok(())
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

    /// Replace a to-do's status and proof outright (the judge's call wins over the guesswork).
    pub fn set_todo(&self, todo: i64, status: &str, ev: &[Evidence]) -> Result<()> {
        self.db.execute(
            "UPDATE todos SET status=?2, evidence=?3 WHERE id=?1",
            params![todo, status, serde_json::to_string(ev)?],
        )?;
        Ok(())
    }

    /// Mark a to-do done (or not done) by hand. Returns the thread it belongs to.
    pub fn mark_by_you(&self, todo: i64, done: bool) -> Result<String> {
        let (thread, cur): (String, String) = self.db.query_row(
            "SELECT thread_id, evidence FROM todos WHERE id=?1",
            [todo],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        // keep the agent's proof or claims, minus earlier hand marks, and add this one
        let mut list: Vec<Evidence> = serde_json::from_str(&cur).unwrap_or_default();
        list.retain(|e| !e.note.starts_with(YOU));
        list.push(Evidence {
            note: format!(
                "{YOU}{}",
                if done {
                    "marked it done"
                } else {
                    "marked it not done"
                }
            ),
            at: crate::model::Pointer {
                path: String::new(),
                line: 0,
            },
        });
        self.set_todo(todo, if done { "done" } else { "open" }, &list)?;
        Ok(thread)
    }

    /// You said it isn't a to-do: it leaves the list, and nothing automatic brings it back.
    pub fn drop_by_you(&self, todo: i64) -> Result<String> {
        let thread: String =
            self.db
                .query_row("SELECT thread_id FROM todos WHERE id=?1", [todo], |r| {
                    r.get(0)
                })?;
        let ev = [Evidence {
            note: format!("{YOU}not a to-do"),
            at: crate::model::Pointer {
                path: String::new(),
                line: 0,
            },
        }];
        self.set_todo(todo, "dropped", &ev)?;
        Ok(thread)
    }

    pub fn transcript(&self, thread: &str) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row(
                "SELECT transcript FROM threads WHERE id=?1",
                [thread],
                |r| r.get(0),
            )
            .ok()
            .flatten())
    }

    pub fn verdict(&self, thread: &str, kind: &str, detail: &str) -> Result<()> {
        self.db.execute(
            "INSERT INTO verdicts(thread_id, at, kind, detail) VALUES(?1,?2,?3,?4)",
            params![thread, chrono::Utc::now().to_rfc3339(), kind, detail],
        )?;
        Ok(())
    }

    /// Rewrite one verdict, named by its thread, kind and time (an answer you changed).
    pub fn rewrite_verdict(&self, thread: &str, kind: &str, at: &str, detail: &str) -> Result<()> {
        self.db.execute(
            "UPDATE verdicts SET detail=?4 WHERE thread_id=?1 AND kind=?2 AND at=?3",
            params![thread, kind, at, detail],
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

    /// Read a thread's transcript again from the start: forget where reading stopped and what was seen.
    pub fn reread(&self, thread: &str, path: &str) -> Result<()> {
        let real = std::fs::canonicalize(path)
            .map(|x| x.to_string_lossy().to_string())
            .unwrap_or(path.to_string());
        self.db.execute(
            "DELETE FROM offsets WHERE path=?1 OR path=?2",
            params![path, real],
        )?;
        self.db
            .execute("DELETE FROM seen WHERE thread_id=?1", [thread])?;
        Ok(())
    }

    /// Count `count` lines of a transcript line shape Mimetic doesn't know. True the first time
    /// it's seen.
    pub fn note_shape(&self, key: &str, path: &str, line: u64, count: u64) -> Result<bool> {
        let now = chrono::Utc::now().to_rfc3339();
        let n = self.db.execute(
            "UPDATE shapes SET count=count+?3, last_at=?2 WHERE key=?1",
            rusqlite::params![key, now, count as i64],
        )?;
        if n > 0 {
            return Ok(false);
        }
        self.db.execute(
            "INSERT INTO shapes(key, count, first_path, first_line, first_at, last_at) VALUES(?1, ?5, ?2, ?3, ?4, ?4)",
            rusqlite::params![key, path, line as i64, now, count as i64],
        )?;
        Ok(true)
    }

    /// The shapes Mimetic doesn't know, most seen first.
    pub fn shapes(&self) -> Result<Vec<ShapeRow>> {
        let mut st = self.db.prepare_cached(
            "SELECT key, count, first_path, first_line, first_at, last_at FROM shapes ORDER BY count DESC, key",
        )?;
        st.query_map([], |r| {
            Ok(ShapeRow {
                key: r.get(0)?,
                count: r.get::<_, i64>(1)? as u64,
                first_path: r.get(2)?,
                first_line: r.get::<_, i64>(3)? as u64,
                first_at: r.get(4)?,
                last_at: r.get(5)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()
        .map_err(Into::into)
    }

    pub fn set_offset(&self, path: &str, bytes: u64, lines: u64) -> Result<()> {
        self.db.execute(
            "INSERT INTO offsets(path, bytes, lines) VALUES(?1,?2,?3) ON CONFLICT(path) DO UPDATE SET bytes=?2, lines=?3",
            params![path, bytes as i64, lines as i64],
        )?;
        Ok(())
    }

    /// Every thread's id, without its to-dos and history.
    pub fn thread_ids(&self) -> Result<Vec<String>> {
        let mut st = self.db.prepare_cached("SELECT id FROM threads")?;
        let rows = st.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Sub-agent threads recorded under a chat (`<chat>/<agent>`).
    pub fn ids_under(&self, id: &str) -> Result<Vec<String>> {
        let mut st = self.db.prepare_cached(
            "SELECT id FROM threads WHERE substr(id, 1, length(?1) + 1) = ?1 || '/'",
        )?;
        let rows = st.query_map([id], |r| r.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// When you sent this message (its transcript time).
    pub fn set_prompt_at(&self, id: i64, at: &str) -> Result<()> {
        self.db
            .execute("UPDATE prompts SET at=?2 WHERE id=?1", params![id, at])?;
        Ok(())
    }

    /// Whether you sent a message in this thread after `since` (an RFC 3339 time).
    pub fn you_spoke_since(&self, thread: &str, since: &str) -> Result<bool> {
        let Ok(since) = chrono::DateTime::parse_from_rfc3339(since) else {
            return Ok(false);
        };
        // the order rows were read in isn't the order you wrote them
        let mut st = self
            .db
            .prepare_cached("SELECT at FROM prompts WHERE thread_id=?1 AND at IS NOT NULL")?;
        let ats: Vec<String> = st
            .query_map([thread], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        Ok(ats
            .iter()
            .filter_map(|a| chrono::DateTime::parse_from_rfc3339(a).ok())
            .any(|a| a > since))
    }

    /// Whether you started this thread: its first message, which named it, was yours.
    pub fn started_by_you(&self, id: &str) -> Result<bool> {
        Ok(self
            .db
            .query_row(
                "SELECT title IS NOT NULL AND origin='you' FROM threads WHERE id=?1",
                [id],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(false))
    }

    /// When a thread last wrote to its transcript, and its harness.
    pub fn last_event_of(&self, id: &str) -> Result<Option<(Option<String>, String)>> {
        Ok(self
            .db
            .query_row(
                "SELECT last_event_at, harness FROM threads WHERE id=?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    /// One thread's transcript and harness, without loading the rest.
    pub fn transcript_of(&self, id: &str) -> Result<Option<(String, String)>> {
        let mut st = self
            .db
            .prepare_cached("SELECT transcript, harness FROM threads WHERE id=?1")?;
        let mut rows = st.query_map([id], |r| {
            Ok((r.get::<_, Option<String>>(0)?, r.get::<_, String>(1)?))
        })?;
        Ok(match rows.next().transpose()? {
            Some((Some(p), h)) => Some((p, h)),
            _ => None,
        })
    }

    pub fn threads(&self) -> Result<Vec<Thread>> {
        let mut st = self.db.prepare_cached(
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

    /// The chats you watch. Only these show on the dashboard. The app sends its list every few
    /// seconds; an unchanged list writes nothing, so the dashboard's cached answer stays good.
    pub fn set_watched(&self, ids: &[String]) -> Result<()> {
        let want: std::collections::HashSet<&str> = ids.iter().map(String::as_str).collect();
        let mut st = self.db.prepare_cached("SELECT thread_id FROM watched")?;
        let have: std::collections::HashSet<String> = st
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<_>>()?;
        if have.len() == want.len() && have.iter().all(|h| want.contains(h.as_str())) {
            return Ok(());
        }
        self.db.execute("DELETE FROM watched", [])?;
        for id in ids {
            self.db
                .execute("INSERT OR IGNORE INTO watched(thread_id) VALUES(?1)", [id])?;
        }
        Ok(())
    }

    /// Let Mimetic send its nudge into this chat, or stop it.
    pub fn set_sending(&self, id: &str, on: bool) -> Result<()> {
        if on {
            self.db
                .execute("INSERT OR IGNORE INTO sending(thread_id) VALUES(?1)", [id])?;
        } else {
            self.db
                .execute("DELETE FROM sending WHERE thread_id=?1", [id])?;
        }
        Ok(())
    }

    pub fn sending(&self) -> Result<std::collections::HashSet<String>> {
        let mut st = self.db.prepare_cached("SELECT thread_id FROM sending")?;
        let rows = st.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn watched(&self) -> Result<std::collections::HashSet<String>> {
        let mut st = self.db.prepare_cached("SELECT thread_id FROM watched")?;
        let rows = st.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Everything the user typed in a thread, oldest first.
    pub fn prompts(&self, thread: &str) -> Result<Vec<String>> {
        let mut st = self
            .db
            .prepare_cached("SELECT text FROM prompts WHERE thread_id=?1 ORDER BY id")?;
        let rows = st.query_map([thread], |r| r.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The "What Mimetic saw" window, kept so a restart doesn't empty it. Capped per thread.
    #[allow(clippy::too_many_arguments)]
    pub fn add_seen(
        &self,
        thread: &str,
        at: Option<&str>,
        line: u64,
        kind: &str,
        text: &str,
        verdict: &str,
        todo: Option<i64>,
        cap: usize,
    ) -> Result<()> {
        self.db.execute(
            "INSERT INTO seen(thread_id, at, line, kind, text, verdict, todo) VALUES(?1,?2,?3,?4,?5,?6,?7)",
            params![thread, at, line as i64, kind, text, verdict, todo],
        )?;
        let id = self.db.last_insert_rowid();
        // trim now and then, not on every insert
        if id % 50 == 0 {
            self.db.execute(
                "DELETE FROM seen WHERE thread_id=?1 AND id <= (SELECT id FROM seen WHERE thread_id=?1 ORDER BY id DESC LIMIT 1 OFFSET ?2)",
                params![thread, cap as i64],
            )?;
        }
        Ok(())
    }

    /// (thread, at, line, kind, text, verdict, todo), oldest first.
    #[allow(clippy::type_complexity)]
    pub fn seen(
        &self,
    ) -> Result<
        Vec<(
            String,
            Option<String>,
            u64,
            String,
            String,
            String,
            Option<i64>,
        )>,
    > {
        let mut st = self.db.prepare_cached(
            "SELECT thread_id, at, line, kind, text, verdict, todo FROM seen ORDER BY id",
        )?;
        let rows = st.query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get::<_, i64>(2)? as u64,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
            ))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn verdicts(&self, thread: &str) -> Result<Vec<Verdict>> {
        let mut st = self.db.prepare_cached(
            "SELECT at, kind, detail FROM verdicts WHERE thread_id=?1 ORDER BY id",
        )?;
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

/// The file a path really names, with symlinks resolved; None when it can't be resolved.
fn real_path(p: &str) -> Option<String> {
    std::fs::canonicalize(p)
        .ok()
        .map(|r| r.to_string_lossy().to_string())
}

/// A kind of transcript line Mimetic doesn't know, how often it came, and where it first did.
#[derive(Debug, Clone, serde::Serialize, PartialEq, Eq)]
pub struct ShapeRow {
    pub key: String,
    pub count: u64,
    pub first_path: String,
    pub first_line: u64,
    pub first_at: String,
    pub last_at: String,
}
