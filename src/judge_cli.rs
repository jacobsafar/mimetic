//! The AI judge, signed in the way T3 Code is: through the Claude Code or Codex CLI you already
//! use. Mimetic never sees a password, key or token. It runs `claude -p` or `codex exec` and
//! those tools use their own sign-in (`claude auth login`, `codex login`).

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::Stdio;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    Claude,
    Codex,
}

impl Provider {
    /// MIMETIC_JUDGE=claude|codex; anything else (or nothing) means off.
    pub fn from_env() -> Option<Self> {
        match std::env::var("MIMETIC_JUDGE").ok()?.to_lowercase().as_str() {
            "claude" => Some(Provider::Claude),
            "codex" => Some(Provider::Codex),
            _ => None,
        }
    }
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

/// Installed and signed in, for each provider. Fed to the app's Settings.
pub async fn status() -> Value {
    let mut out = serde_json::Map::new();
    for (p, args) in [
        (Provider::Claude, vec!["auth", "status"]),
        (Provider::Codex, vec!["login", "status"]),
    ] {
        let bin = find_bin(p.bin());
        let signed_in = match &bin {
            Some(b) => Command::new(b)
                .args(&args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await
                .is_ok_and(|s| s.success()),
            None => false,
        };
        out.insert(
            p.name().into(),
            json!({
                "installed": bin.is_some(),
                "signed_in": signed_in,
                "path": bin.map(|b| b.to_string_lossy().to_string()),
                "login": match p { Provider::Claude => "claude auth login", Provider::Codex => "codex login" },
            }),
        );
    }
    out.insert(
        "judge".into(),
        json!(Provider::from_env().map(Provider::name)),
    );
    Value::Object(out)
}

/// One question, one answer, no tools. The prompt goes in on stdin.
pub async fn ask(p: Provider, prompt: &str) -> Result<String> {
    let bin = find_bin(p.bin()).with_context(|| format!("{} isn't installed", p.name()))?;
    let dir = workdir();
    std::fs::create_dir_all(&dir)?;
    let model = std::env::var("MIMETIC_JUDGE_MODEL").ok();
    let mut cmd = Command::new(&bin);
    cmd.current_dir(&dir);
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
    stdin.write_all(prompt.as_bytes()).await?;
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
