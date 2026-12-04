//! Installs Mimetic's hook into Claude Code and Codex. Dry run by default: prints the merged
//! config. With --apply it writes it, after saving a .bak copy of the original.
//! One command serves both harnesses because Codex hooks can only run commands, not HTTP.

use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const CLAUDE_EVENTS: &[&str] = &[
    "SessionStart",
    "UserPromptSubmit",
    "Stop",
    "SubagentStop",
    "PreCompact",
];
const CODEX_EVENTS: &[&str] = &[
    "SessionStart",
    "UserPromptSubmit",
    "Stop",
    "SubagentStart",
    "SubagentStop",
    "PreCompact",
];

pub struct Plan {
    pub path: PathBuf,
    pub before: Value,
    pub after: Value,
}

pub fn plan(home: &Path, exe: &str) -> Result<Vec<Plan>> {
    let claude = home.join(".claude/settings.json");
    let codex = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".codex"))
        .join("hooks.json");
    let mut out = Vec::new();
    for (path, harness, events) in [
        (claude, "claude", CLAUDE_EVENTS),
        (codex, "codex", CODEX_EVENTS),
    ] {
        let before = read_json(&path)?;
        let after = merge(&before, &format!("{exe} hook --harness {harness}"), events);
        out.push(Plan {
            path,
            before,
            after,
        });
    }
    Ok(out)
}

pub fn apply(p: &Plan) -> Result<()> {
    if let Some(dir) = p.path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    if p.path.exists() {
        std::fs::copy(&p.path, p.path.with_extension("json.bak")).context("backing up config")?;
    }
    std::fs::write(&p.path, serde_json::to_string_pretty(&p.after)? + "\n")?;
    Ok(())
}

fn read_json(p: &Path) -> Result<Value> {
    if !p.exists() {
        return Ok(json!({}));
    }
    let s = std::fs::read_to_string(p)?;
    if s.trim().is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_str(&s).with_context(|| format!("{} is not valid JSON", p.display()))
}

/// Adds our command under each event, once. Leaves every other hook untouched.
pub fn merge(cfg: &Value, command: &str, events: &[&str]) -> Value {
    let mut cfg = if cfg.is_object() {
        cfg.clone()
    } else {
        json!({})
    };
    let hooks = cfg
        .as_object_mut()
        .unwrap()
        .entry("hooks")
        .or_insert_with(|| json!({}));
    if !hooks.is_object() {
        *hooks = json!({});
    }
    for ev in events {
        let list = hooks
            .as_object_mut()
            .unwrap()
            .entry(ev.to_string())
            .or_insert_with(|| json!([]));
        if !list.is_array() {
            *list = json!([]);
        }
        let arr = list.as_array_mut().unwrap();
        let present = arr.iter().any(|m| {
            m.get("hooks").and_then(Value::as_array).is_some_and(|hs| {
                hs.iter().any(|h| {
                    h.get("command")
                        .and_then(Value::as_str)
                        .is_some_and(|c| c.contains(" hook --harness "))
                })
            })
        });
        if !present {
            arr.push(json!({"hooks": [{"type": "command", "command": command, "timeout": 10}]}));
        }
    }
    cfg
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_keeps_existing_hooks_and_is_idempotent() {
        let before = json!({"model": "opus", "hooks": {"Stop": [{"hooks": [{"type": "command", "command": "say done"}]}]}});
        let once = merge(&before, "/bin/mimetic hook --harness claude", CLAUDE_EVENTS);
        let twice = merge(&once, "/bin/mimetic hook --harness claude", CLAUDE_EVENTS);
        assert_eq!(once, twice);
        assert_eq!(once["model"], "opus");
        assert_eq!(once["hooks"]["Stop"].as_array().unwrap().len(), 2);
        assert_eq!(once["hooks"]["Stop"][0]["hooks"][0]["command"], "say done");
        assert_eq!(
            once["hooks"]["UserPromptSubmit"].as_array().unwrap().len(),
            1
        );
    }
}
