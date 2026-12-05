//! T3 Code knows each thread's real title ("New Personal Project Kickoff"), which project it is in,
//! and which sessions are its sub-agents. Mimetic reads that from T3's own database, read-only,
//! and keys it by the Claude session id that names the transcript file.

use anyhow::Result;
use rusqlite::{Connection, OpenFlags};
use std::collections::HashMap;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq)]
pub struct T3Thread {
    pub thread_id: String,
    pub title: String,
    pub project: Option<String>,
    /// a task another agent delegated (T3 marks these lineage.relationshipToParent = 'subagent')
    pub subagent: bool,
    pub parent: Option<String>,
    pub archived: bool,
    pub settled: bool,
    /// when you last opened it in T3; the one you're looking at has the newest
    pub last_visited: Option<String>,
    /// when you started it in T3, so a thread started after you turned on auto-attach is new
    pub created: Option<String>,
    /// who started it, as T3 records it: "user", "agent" (launched through T3's tools) or "system"
    pub created_by: Option<String>,
}

pub fn db_path() -> PathBuf {
    std::env::var_os("MIMETIC_T3_DB")
        .map(Into::into)
        .unwrap_or_else(|| {
            dirs::home_dir()
                .unwrap_or_default()
                .join(".t3/userdata/statev2.sqlite")
        })
}

const QUERY: &str = "
SELECT json_extract(p.payload_json,'$.nativeThreadRef.nativeId') AS session_id,
       t.thread_id, t.title, t.archived_at,
       json_extract(t.payload_json,'$.settledAt'),
       json_extract(t.payload_json,'$.lineage.relationshipToParent'),
       json_extract(t.payload_json,'$.lineage.parentThreadId'),
       pr.title,
       COALESCE(json_extract(t.payload_json,'$.lastVisitedAt'), t.updated_at),
       t.created_at,
       json_extract(t.payload_json,'$.createdBy')
FROM orchestration_v2_projection_provider_threads p
JOIN orchestration_v2_projection_threads t USING(thread_id)
LEFT JOIN projection_projects pr ON pr.project_id = t.project_id
WHERE json_extract(p.payload_json,'$.nativeThreadRef.driver') = 'claudeAgent' AND t.deleted_at IS NULL";

/// Claude session id → T3 thread. Empty when T3 isn't installed or its schema has changed.
pub fn load() -> HashMap<String, T3Thread> {
    let path = db_path();
    if !path.exists() {
        return HashMap::new();
    }
    match read(&path) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("mimetic: couldn't read T3 Code's thread titles ({e}); using first messages");
            HashMap::new()
        }
    }
}

fn read(path: &std::path::Path) -> Result<HashMap<String, T3Thread>> {
    let uri = format!("file:{}?mode=ro", path.display());
    let db = Connection::open_with_flags(
        &uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(std::time::Duration::from_secs(2))?;
    read_from(&db)
}

pub fn read_from(db: &Connection) -> Result<HashMap<String, T3Thread>> {
    let mut st = db.prepare(QUERY)?;
    let rows = st.query_map([], |r| {
        let sid: Option<String> = r.get(0)?;
        Ok((
            sid,
            T3Thread {
                thread_id: r.get(1)?,
                title: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                archived: r.get::<_, Option<String>>(3)?.is_some(),
                settled: r.get::<_, Option<String>>(4)?.is_some(),
                subagent: r.get::<_, Option<String>>(5)?.as_deref() == Some("subagent"),
                parent: r.get(6)?,
                project: r.get::<_, Option<String>>(7)?.filter(|p| !p.is_empty()),
                last_visited: r.get::<_, Option<String>>(8).ok().flatten(),
                created: r.get::<_, Option<String>>(9).ok().flatten(),
                created_by: r.get::<_, Option<String>>(10).ok().flatten(),
            },
        ))
    })?;
    let mut out = HashMap::new();
    for row in rows {
        if let (Some(sid), t) = row? {
            out.insert(sid, t);
        }
    }
    Ok(out)
}
