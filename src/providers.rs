//! The accounts Mimetic may use, set up the way T3 Code does it: several Claude Code or Codex
//! accounts at once, each its own CLI sign-in in its own home folder (`CLAUDE_CONFIG_DIR`,
//! `CODEX_HOME`). Mimetic never sees a password, key or token; it only remembers which folders.

use crate::judge_cli::Provider;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Account {
    pub id: String,
    pub driver: Provider,
    pub name: String,
    /// the CLI's home folder; none means its default (~/.claude or ~/.codex)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<String>,
    #[serde(default = "yes")]
    pub enabled: bool,
}

fn yes() -> bool {
    true
}

impl Account {
    /// The home folder with `~` expanded; none for the CLI's default.
    pub fn home_dir(&self) -> Option<PathBuf> {
        self.home.as_deref().map(expand)
    }

    /// Where this account's chats are saved, for the watcher.
    pub fn transcripts(&self) -> PathBuf {
        let home = dirs::home_dir().unwrap_or_default();
        match (self.driver, self.home_dir()) {
            (Provider::Claude, Some(h)) => h.join("projects"),
            (Provider::Claude, None) => home.join(".claude/projects"),
            (Provider::Codex, Some(h)) => h.join("sessions"),
            (Provider::Codex, None) => home.join(".codex/sessions"),
        }
    }

    /// The file where this account's hooks live.
    pub fn hooks_file(&self) -> PathBuf {
        let home = dirs::home_dir().unwrap_or_default();
        match (self.driver, self.home_dir()) {
            (Provider::Claude, Some(h)) => h.join("settings.json"),
            (Provider::Claude, None) => home.join(".claude/settings.json"),
            (Provider::Codex, Some(h)) => h.join("hooks.json"),
            (Provider::Codex, None) => std::env::var_os("CODEX_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".codex"))
                .join("hooks.json"),
        }
    }

    /// Mimetic's hook is in this account, so it hears when an agent stops (and can speak for you).
    pub fn hooked(&self) -> bool {
        std::fs::read_to_string(self.hooks_file()).is_ok_and(|t| t.contains("hook --harness"))
    }

    /// The variable that points the CLI at this account's home, if it has its own.
    pub fn env(&self) -> Option<(&'static str, PathBuf)> {
        let var = match self.driver {
            Provider::Claude => "CLAUDE_CONFIG_DIR",
            Provider::Codex => "CODEX_HOME",
        };
        self.home_dir().map(|h| (var, h))
    }
}

fn expand(p: &str) -> PathBuf {
    match p.strip_prefix("~/") {
        Some(rest) => dirs::home_dir().unwrap_or_default().join(rest),
        None if p == "~" => dirs::home_dir().unwrap_or_default(),
        None => PathBuf::from(p),
    }
}

/// Where the list lives (MIMETIC_PROVIDERS overrides it, for tests).
pub fn path() -> PathBuf {
    std::env::var_os("MIMETIC_PROVIDERS")
        .map(Into::into)
        .unwrap_or_else(|| {
            dirs::data_dir()
                .unwrap_or_else(std::env::temp_dir)
                .join("mimetic")
                .join("providers.json")
        })
}

/// Your accounts. With none saved yet: Claude Code and Codex in their default folders.
pub fn load() -> Vec<Account> {
    load_from(&path())
}

pub fn load_from(p: &Path) -> Vec<Account> {
    std::fs::read_to_string(p)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(defaults)
}

pub fn save(accounts: &[Account]) -> anyhow::Result<()> {
    save_to(&path(), accounts)
}

pub fn save_to(p: &Path, accounts: &[Account]) -> anyhow::Result<()> {
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d)?;
    }
    std::fs::write(p, serde_json::to_string_pretty(accounts)?)?;
    Ok(())
}

pub fn defaults() -> Vec<Account> {
    vec![
        Account {
            id: "claude".into(),
            driver: Provider::Claude,
            name: "Claude".into(),
            home: None,
            enabled: true,
        },
        Account {
            id: "codex".into(),
            driver: Provider::Codex,
            name: "Codex".into(),
            home: None,
            enabled: true,
        },
    ]
}

/// T3 Code's own settings file (read only).
pub fn t3_settings() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_default()
        .join(".t3/userdata/settings.json")
}

/// The Claude Code and Codex accounts in T3 Code's settings (`providerInstances`), as Mimetic
/// accounts. Other drivers are left out: Mimetic can't ask them.
pub fn from_t3(settings: &Value) -> Vec<Account> {
    let Some(map) = settings.get("providerInstances").and_then(Value::as_object) else {
        return vec![];
    };
    let mut out: Vec<Account> = map
        .iter()
        .filter_map(|(id, v)| {
            let driver = v.get("driver").and_then(Value::as_str).unwrap_or(id);
            let driver = if driver.to_lowercase().contains("claude") {
                Provider::Claude
            } else if driver.to_lowercase().contains("codex") {
                Provider::Codex
            } else {
                return None;
            };
            let home = v
                .pointer("/config/homePath")
                .and_then(Value::as_str)
                .filter(|h| !h.trim().is_empty())
                .map(str::to_string);
            Some(Account {
                id: id.clone(),
                driver,
                name: v
                    .get("displayName")
                    .and_then(Value::as_str)
                    .unwrap_or(id)
                    .to_string(),
                home,
                enabled: v.get("enabled").and_then(Value::as_bool).unwrap_or(true),
            })
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Add T3 Code's accounts to yours, one per home folder. An account you both have keeps your
/// name and takes T3 Code's on or off, so importing sets things up the way T3 Code has them.
pub fn merge(mine: &[Account], theirs: &[Account]) -> Vec<Account> {
    let mut out = mine.to_vec();
    for a in theirs {
        let same = |b: &&mut Account| {
            b.driver == a.driver && b.home_dir().map(canon) == a.home_dir().map(canon)
        };
        match out.iter_mut().find(same) {
            Some(b) => b.enabled = a.enabled,
            None => out.push(a.clone()),
        }
    }
    out
}

fn canon(p: PathBuf) -> PathBuf {
    std::fs::canonicalize(&p).unwrap_or(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn t3_codes_claude_and_codex_accounts_come_over_with_their_own_folders() {
        let t3 = json!({"providerInstances": {
            "claudeAgent": {"driver": "claudeAgent", "enabled": false},
            "claudeAgent_work": {"driver": "claudeAgent", "displayName": "Work", "enabled": true,
                                 "config": {"homePath": "~/.claude-work"}},
            "claudeSide": {"driver": "claudeAgent", "displayName": "Side",
                           "config": {"homePath": "/Users/you/.claude-side"}},
            "codex": {"driver": "codex", "enabled": false},
            "other": {"driver": "someOtherAgent", "enabled": true}
        }});
        let got = from_t3(&t3);
        let names: Vec<&str> = got.iter().map(|a| a.name.as_str()).collect();
        // another app's agents can't be asked, so they're left out
        assert_eq!(names, ["Side", "Work", "claudeAgent", "codex"]);
        let work = got.iter().find(|a| a.name == "Work").unwrap();
        assert!(work.enabled);
        let (var, dir) = work.env().unwrap();
        assert_eq!(var, "CLAUDE_CONFIG_DIR");
        assert!(dir.ends_with(".claude-work") && !dir.starts_with("~"));
        assert!(work.transcripts().ends_with(".claude-work/projects"));
        // no enabled flag means on, as in T3 Code; off stays off
        assert!(got.iter().find(|a| a.name == "Side").unwrap().enabled);
        assert!(!got.iter().find(|a| a.name == "codex").unwrap().enabled);
        let codex = got.iter().find(|a| a.name == "codex").unwrap();
        assert!(codex.env().is_none());

        // importing adds only folders you don't have yet, and takes T3 Code's on or off
        let merged = merge(&defaults(), &got);
        assert_eq!(merged.len(), 4, "{merged:?}");
        assert_eq!(merged[0].name, "Claude");
        assert!(!merged[0].enabled && !merged[1].enabled);
        assert_eq!(merge(&merged, &got), merged);
    }

    #[test]
    fn an_account_knows_whether_mimetics_hook_is_in_it() {
        let dir = tempfile::tempdir().unwrap();
        let a = Account {
            id: "work".into(),
            driver: Provider::Claude,
            name: "Work".into(),
            home: Some(dir.path().to_string_lossy().into_owned()),
            enabled: true,
        };
        assert!(!a.hooked(), "no settings file yet");
        std::fs::write(dir.path().join("settings.json"), r#"{"hooks":{}}"#).unwrap();
        assert!(!a.hooked());
        std::fs::write(
            dir.path().join("settings.json"),
            r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"/Applications/Mimetic.app/Contents/MacOS/mimetic hook --harness claude"}]}]}}"#,
        )
        .unwrap();
        assert!(a.hooked());
    }

    #[test]
    fn your_accounts_are_saved_and_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("providers.json");
        assert_eq!(load_from(&p), defaults());
        let mut list = defaults();
        list[1].enabled = false;
        save_to(&p, &list).unwrap();
        assert_eq!(load_from(&p), list);
    }
}
