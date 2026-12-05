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

/// Seconds Claude Code and Codex give Mimetic's hook before stopping it.
pub const HOOK_TIMEOUT: u64 = 10;
/// At a stop the hook waits for the judge (one Claude call), so it gets longer.
pub const STOP_HOOK_TIMEOUT: u64 = 90;

fn timeout_for(event: &str) -> u64 {
    if event == "Stop" {
        STOP_HOOK_TIMEOUT
    } else {
        HOOK_TIMEOUT
    }
}

pub struct Plan {
    pub path: PathBuf,
    pub before: Value,
    pub after: Value,
}

pub fn plan(home: &Path, exe: &str) -> Result<Vec<Plan>> {
    plan_for(home, exe, &crate::providers::load())
}

/// The default Claude Code and Codex folders, plus each connected account's own folder, once each.
pub fn plan_for(
    home: &Path,
    exe: &str,
    accounts: &[crate::providers::Account],
) -> Result<Vec<Plan>> {
    use crate::judge_cli::Provider;
    let codex_home = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".codex"));
    let mut files = vec![
        (home.join(".claude/settings.json"), "claude"),
        (codex_home.join("hooks.json"), "codex"),
    ];
    for a in accounts {
        if let Some(h) = a.home_dir() {
            files.push(match a.driver {
                Provider::Claude => (h.join("settings.json"), "claude"),
                Provider::Codex => (h.join("hooks.json"), "codex"),
            });
        }
    }
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for (path, harness) in files {
        let real = path
            .parent()
            .and_then(|d| std::fs::canonicalize(d).ok())
            .map(|d| d.join(path.file_name().unwrap_or_default()))
            .unwrap_or(path.clone());
        if !seen.insert(real) {
            continue;
        }
        let events = if harness == "claude" {
            CLAUDE_EVENTS
        } else {
            CODEX_EVENTS
        };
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

/// A hook that runs some copy of mimetic, not another tool whose command looks alike.
fn is_mimetic(command: &str) -> bool {
    command
        .split_once(" hook --harness ")
        .is_some_and(|(exe, _)| exe.trim_matches(['"', '\'']).ends_with("mimetic"))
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
        let mut present = false;
        for m in arr.iter_mut() {
            let Some(hs) = m.get_mut("hooks").and_then(Value::as_array_mut) else {
                continue;
            };
            for h in hs {
                let ours = h
                    .get("command")
                    .and_then(Value::as_str)
                    .is_some_and(is_mimetic);
                if ours {
                    present = true;
                    // an older install's command and timeout are brought up to date: a hook
                    // left pointing at another copy of mimetic (an old build) runs old code
                    h["command"] = json!(command);
                    h["timeout"] = json!(timeout_for(ev));
                }
            }
        }
        if !present {
            arr.push(json!({"hooks": [{"type": "command", "command": command, "timeout": timeout_for(ev)}]}));
        }
    }
    cfg
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_connected_account_gets_the_hook_once() {
        use crate::judge_cli::Provider;
        use crate::providers::Account;
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        std::fs::create_dir_all(home.join(".claude-work")).unwrap();
        let acct = |id: &str, home: Option<&Path>| Account {
            id: id.into(),
            driver: Provider::Claude,
            name: id.into(),
            home: home.map(|h| h.to_string_lossy().into_owned()),
            enabled: true,
        };
        let accounts = [
            acct("default", None),
            acct("work", Some(&home.join(".claude-work"))),
            // the default folder again, by its own path: still one plan
            acct("again", Some(&home.join(".claude"))),
        ];
        let plans = plan_for(home, "/Applications/Mimetic.app/mimetic", &accounts).unwrap();
        let paths: Vec<String> = plans
            .iter()
            .map(|p| p.path.strip_prefix(home).unwrap().display().to_string())
            .filter(|p| !p.contains("codex"))
            .collect();
        assert_eq!(
            paths,
            [".claude/settings.json", ".claude-work/settings.json"]
        );
    }

    #[test]
    fn the_stop_hook_gets_time_for_the_judge_and_older_installs_are_updated() {
        let cmd = "/Applications/Mimetic.app/mimetic hook --harness claude";
        let old = json!({"hooks": {"Stop": [{"hooks": [{"type": "command", "command": cmd, "timeout": 10}]}]}});
        let after = merge(&old, cmd, &["Stop", "UserPromptSubmit"]);
        assert_eq!(
            after["hooks"]["Stop"][0]["hooks"][0]["timeout"],
            STOP_HOOK_TIMEOUT
        );
        assert_eq!(after["hooks"]["Stop"].as_array().unwrap().len(), 1);
        assert_eq!(
            after["hooks"]["UserPromptSubmit"][0]["hooks"][0]["timeout"],
            HOOK_TIMEOUT
        );
    }

    #[test]
    fn a_hook_pointing_at_another_copy_of_mimetic_is_moved_to_this_one() {
        let old = "/Users/you/src/mimetic/target/release/mimetic hook --harness claude";
        let new = "/Applications/Mimetic.app/Contents/MacOS/mimetic hook --harness claude";
        let before = json!({"hooks": {"Stop": [{"hooks": [{"type": "command", "command": old, "timeout": 90}]}]}});
        let after = merge(&before, new, &["Stop"]);
        assert_eq!(after["hooks"]["Stop"].as_array().unwrap().len(), 1);
        assert_eq!(after["hooks"]["Stop"][0]["hooks"][0]["command"], new);
    }

    #[test]
    fn another_tools_look_alike_hook_is_left_alone() {
        let other = "/usr/local/bin/othertool hook --harness claude";
        let before =
            json!({"hooks": {"Stop": [{"hooks": [{"type": "command", "command": other}]}]}});
        let after = merge(&before, "/bin/mimetic hook --harness claude", &["Stop"]);
        assert_eq!(after["hooks"]["Stop"][0]["hooks"][0]["command"], other);
        assert_eq!(after["hooks"]["Stop"].as_array().unwrap().len(), 2);
    }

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
