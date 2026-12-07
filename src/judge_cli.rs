//! The AI judge, signed in the way T3 Code is: through the Claude Code or Codex CLI you already
//! use. Mimetic never sees a password, key or token. It runs `claude -p` or `codex exec` and
//! those tools use their own sign-in (`claude auth login`, `codex login`).

use crate::providers::Account;
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::Stdio;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    Claude,
    Codex,
}

/// Whether the judge is on: MIMETIC_JUDGE=on (or claude or codex, which put that kind of account
/// first). Off, or unset, means word matching only.
pub fn judge_on() -> Option<Option<Provider>> {
    match std::env::var("MIMETIC_JUDGE").ok()?.to_lowercase().as_str() {
        "on" | "yes" | "1" => Some(None),
        "claude" => Some(Some(Provider::Claude)),
        "codex" => Some(Some(Provider::Codex)),
        _ => None,
    }
}

/// The accounts the judge tries, in order: turned on, with the preferred kind first.
pub fn judges(accounts: &[Account]) -> Vec<Account> {
    let Some(first) = judge_on() else {
        return vec![];
    };
    let mut on: Vec<Account> = accounts.iter().filter(|a| a.enabled).cloned().collect();
    if let Some(p) = first {
        on.sort_by_key(|a| a.driver != p);
    }
    on
}

impl Provider {
    pub fn name(self) -> &'static str {
        match self {
            Provider::Claude => "claude",
            Provider::Codex => "codex",
        }
    }
    fn bin(self) -> &'static str {
        self.name()
    }
}

/// Where the judge runs. Its own sessions (if a CLI saves any) land under this folder and are
/// skipped, so Mimetic never watches itself.
pub fn workdir() -> PathBuf {
    dirs::data_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("mimetic")
        .join("judge")
}

/// A Mac app starts with a bare PATH, so look where installers put these CLIs, then ask a login shell.
pub fn find_bin(name: &str) -> Option<PathBuf> {
    let home = dirs::home_dir().unwrap_or_default();
    let mut dirs_: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    for d in [
        ".local/bin",
        ".claude/local",
        ".npm-global/bin",
        ".bun/bin",
        ".volta/bin",
        "bin",
    ] {
        dirs_.push(home.join(d));
    }
    dirs_.extend(["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"].map(PathBuf::from));
    if let Some(p) = dirs_.iter().map(|d| d.join(name)).find(|p| p.is_file()) {
        return Some(p);
    }
    let out = std::process::Command::new("/bin/zsh")
        .args(["-lc", &format!("command -v {name}")])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let p = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
    p.is_file().then_some(p)
}

/// Installed and signed in, for each of your accounts. Fed to the app's Settings.
pub async fn status() -> Value {
    let accounts = crate::providers::load();
    let mut list = Vec::new();
    for a in &accounts {
        let bin = find_bin(a.driver.bin());
        let args: &[&str] = match a.driver {
            Provider::Claude => &["auth", "status"],
            Provider::Codex => &["login", "status"],
        };
        let signed_in = match &bin {
            Some(b) => {
                let mut c = Command::new(b);
                c.args(args)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                if let Some((k, v)) = a.env() {
                    c.env(k, v);
                }
                c.status().await.is_ok_and(|s| s.success())
            }
            None => false,
        };
        let mut v = serde_json::to_value(a).unwrap_or_default();
        if let Some(o) = v.as_object_mut() {
            o.insert("installed".into(), json!(bin.is_some()));
            o.insert("signed_in".into(), json!(signed_in));
            o.insert("hooked".into(), json!(a.hooked()));
            o.insert(
                "path".into(),
                json!(bin.map(|b| b.to_string_lossy().to_string())),
            );
            o.insert(
                "login".into(),
                json!(match a.driver {
                    Provider::Claude => "claude auth login",
                    Provider::Codex => "codex login",
                }),
            );
        }
        list.push(v);
    }
    json!({
        "accounts": list,
        "judge": judge_on().is_some(),
        "t3": crate::providers::t3_settings().is_file(),
    })
}

/// Ask your accounts in turn until one answers (one may be signed out or out of usage).
/// Returns the answer and which kind of account gave it ("claude" or "codex").
pub async fn ask_any(accounts: &[Account], prompt: &str) -> Result<(String, &'static str)> {
    let mut errors = Vec::new();
    for a in accounts {
        match ask(a, prompt).await {
            Ok(answer) => return Ok((answer, a.driver.name())),
            Err(e) => errors.push(format!("{}: {e:#}", a.name)),
        }
    }
    if errors.is_empty() {
        bail!("no account is turned on for the judge");
    }
    bail!("{}", errors.join("; "))
}

/// One question, one answer, no tools. The prompt goes in on stdin.
pub async fn ask(a: &Account, prompt: &str) -> Result<String> {
    let p = a.driver;
    let bin = find_bin(p.bin()).with_context(|| format!("{} isn't installed", p.name()))?;
    let dir = workdir();
    std::fs::create_dir_all(&dir)?;
    let model = std::env::var("MIMETIC_JUDGE_MODEL").ok();
    let mut cmd = Command::new(&bin);
    cmd.current_dir(&dir);
    // this account's own sign-in
    if let Some((k, v)) = a.env() {
        cmd.env(k, v);
    }
    let last = dir.join("last-answer.txt");
    match p {
        Provider::Claude => {
            cmd.args([
                "-p",
                "--no-session-persistence",
                "--output-format",
                "text",
                "--max-turns",
                "1",
                "--disallowedTools",
                "*",
                "--model",
                model.as_deref().unwrap_or("sonnet"),
            ]);
        }
        Provider::Codex => {
            let _ = std::fs::remove_file(&last);
            cmd.args([
                "exec",
                "--skip-git-repo-check",
                "--sandbox",
                "read-only",
                "--color",
                "never",
                "--output-last-message",
            ])
            .arg(&last);
            if let Some(m) = &model {
                cmd.args(["--model", m]);
            }
            cmd.arg("-");
        }
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("couldn't start {}", bin.display()))?;
    let mut stdin = child.stdin.take().context("no stdin")?;
    // a long question fills the pipe; one the CLI never reads would wait forever
    tokio::time::timeout(
        std::time::Duration::from_secs(60),
        stdin.write_all(prompt.as_bytes()),
    )
    .await
    .context("the judge didn't read the question")??;
    drop(stdin);
    let out = tokio::time::timeout(
        std::time::Duration::from_secs(180),
        child.wait_with_output(),
    )
    .await
    .context("the judge took longer than 3 minutes")??;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        bail!(
            "{} exited with {}: {}",
            p.name(),
            out.status,
            crate::model::clip(err.trim(), 300)
        );
    }
    Ok(match p {
        Provider::Claude => String::from_utf8_lossy(&out.stdout).to_string(),
        Provider::Codex => std::fs::read_to_string(&last)
            .unwrap_or_else(|_| String::from_utf8_lossy(&out.stdout).to_string()),
    })
}

/// The first JSON array in an answer, tolerating prose or code fences around it.
pub fn json_array(answer: &str) -> Option<Vec<Value>> {
    let start = answer.find('[')?;
    let end = answer.rfind(']')?;
    serde_json::from_str(answer.get(start..=end)?).ok()
}
