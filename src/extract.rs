//! Turn the user's own prompt into to-dos. Claude does it when a key is set; otherwise a
//! plain-text splitter does, so the spike runs with no network at all.

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};

pub enum Extractor {
    Heuristic,
    Claude(Claude),
}

pub struct Claude {
    http: reqwest::Client,
    auth: Auth,
    model: String,
}

enum Auth {
    ApiKey(String),
    Bearer(String),
}

impl Extractor {
    /// Claude when ANTHROPIC_API_KEY (or ANTHROPIC_AUTH_TOKEN) is set, else the heuristic.
    pub fn from_env() -> Self {
        let auth = std::env::var("ANTHROPIC_API_KEY")
            .ok()
            .filter(|k| !k.is_empty())
            .map(Auth::ApiKey)
            .or_else(|| std::env::var("ANTHROPIC_AUTH_TOKEN").ok().filter(|k| !k.is_empty()).map(Auth::Bearer));
        match auth {
            Some(auth) => Extractor::Claude(Claude {
                http: reqwest::Client::new(),
                auth,
                model: std::env::var("MIMETIC_MODEL").unwrap_or_else(|_| "claude-opus-5-5".into()),
            }),
            None => Extractor::Heuristic,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            Extractor::Heuristic => "heuristic",
            Extractor::Claude(_) => "claude",
        }
    }

    /// New to-dos found in `prompt`, given the thread's existing to-dos (so follow-ups like
    /// "also add a test" add one item instead of restating the list).
    pub async fn todos(&self, prompt: &str, existing: &[String]) -> Result<Vec<String>> {
        match self {
            Extractor::Heuristic => Ok(heuristic(prompt, existing)),
            Extractor::Claude(c) => match c.todos(prompt, existing).await {
                Ok(t) => Ok(t),
                Err(e) => {
                    eprintln!("mimetic: Claude extraction failed ({e}); using the heuristic");
                    Ok(heuristic(prompt, existing))
                }
            },
        }
    }
}

const SYSTEM: &str = "You read a developer's message to an AI coding agent and list the concrete outcomes they asked for, as a checklist that can later be verified from the agent's work. Use the developer's own words where you can. One outcome per item, each a short imperative phrase. Include constraints they stated (for example \"keep coverage at or above 85%\") as their own items. Leave out greetings, context, and questions that ask for information rather than work. If the message adds nothing new beyond the existing checklist, return an empty list.";

impl Claude {
    async fn todos(&self, prompt: &str, existing: &[String]) -> Result<Vec<String>> {
        let user = if existing.is_empty() {
            format!("<message>\n{prompt}\n</message>")
        } else {
            format!(
                "<existing_checklist>\n{}\n</existing_checklist>\n<message>\n{prompt}\n</message>\nList only outcomes that are not already on the checklist.",
                existing.iter().map(|t| format!("- {t}")).collect::<Vec<_>>().join("\n")
            )
        };
        let body = json!({
            "model": self.model,
            "max_tokens": 4000,
            "system": SYSTEM,
            "messages": [{"role": "user", "content": user}],
            "output_config": {
                "effort": "low",
                "format": {"type": "json_schema", "schema": {
                    "type": "object",
                    "properties": {"todos": {"type": "array", "items": {"type": "string"}}},
                    "required": ["todos"],
                    "additionalProperties": false
                }}
            },
            "fallbacks": "default"
        });
        let mut req = self
            .http
            .post("https://api.anthropic.com/v1/messages")
            .header("anthropic-version", "2026-10-21")
            .header("anthropic-beta", "server-side-fallback-2026-07-01")
            .json(&body);
        req = match &self.auth {
            Auth::ApiKey(k) => req.header("x-api-key", k),
            Auth::Bearer(t) => req.bearer_auth(t),
        };
        let resp = req.send().await?;
        let status = resp.status();
        let v: Value = resp.json().await?;
        if !status.is_success() {
            bail!("HTTP {status}: {}", v.get("error").and_then(|e| e.get("message")).and_then(Value::as_str).unwrap_or("unknown error"));
        }
        match v.get("stop_reason").and_then(Value::as_str) {
            Some("refusal") => bail!("the model declined"),
            Some("max_tokens") => bail!("output was cut off"),
            _ => {}
        }
        let text = v
            .get("content")
            .and_then(Value::as_array)
            .and_then(|a| a.iter().find(|b| b.get("type").and_then(Value::as_str) == Some("text")))
            .and_then(|b| b.get("text"))
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("no text block in response"))?;
        let parsed: Value = serde_json::from_str(text)?;
        Ok(parsed
            .get("todos")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect())
            .unwrap_or_default())
    }
}

/// Split a prompt into clauses: lines and bullets, sentences, "then", and comma lists.
pub fn heuristic(prompt: &str, existing: &[String]) -> Vec<String> {
    let mut parts: Vec<String> = Vec::new();
    for line in prompt.lines() {
        let line = line.trim().trim_start_matches(['-', '*', '•']).trim();
        let line = line.trim_start_matches(|c: char| c.is_ascii_digit() || c == '.' || c == ')').trim();
        for sentence in split_sentences(line) {
            for chunk in split_then(&sentence) {
                let commas = chunk.matches(',').count();
                if commas >= 2 {
                    parts.extend(chunk.split(',').map(str::to_string));
                } else {
                    parts.push(chunk);
                }
            }
        }
    }
    let mut out: Vec<String> = Vec::new();
    for p in parts {
        let p = p.trim().trim_start_matches("and ").trim_end_matches(['.', '!', ';']).trim();
        if p.split_whitespace().count() < 2 && !p.contains('/') {
            // single words like "tests" still matter when they come from a list
            if p.len() < 4 {
                continue;
            }
        }
        if p.ends_with('?') || is_chatter(p) {
            continue;
        }
        let item = capitalize(p);
        let dup = |e: &String| e.eq_ignore_ascii_case(&item);
        if !out.iter().any(dup) && !existing.iter().any(dup) {
            out.push(item);
        }
    }
    out
}

fn split_sentences(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = s.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        cur.push(c);
        let next_space = chars.get(i + 1).is_none_or(|n| n.is_whitespace());
        if (c == '.' || c == ';' || c == '!' || c == '?') && next_space {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur);
    }
    out
}

fn split_then(s: &str) -> Vec<String> {
    let lower = s.to_lowercase();
    for sep in [", then ", " and then ", " then "] {
        if let Some(i) = lower.find(sep) {
            let mut v = vec![s[..i].to_string()];
            v.extend(split_then(&s[i + sep.len()..]));
            return v;
        }
    }
    vec![s.to_string()]
}

fn is_chatter(p: &str) -> bool {
    let l = p.to_lowercase();
    ["thanks", "thank you", "please", "hi", "hey", "ok", "okay", "nice", "great", "lgtm", "cool"]
        .iter()
        .any(|w| l == *w)
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_a_list_prompt() {
        let t = heuristic(
            "Add Stripe billing to the dashboard. Monthly and annual plans, webhook handler, tests, test-mode keys, open a PR when green.",
            &[],
        );
        assert_eq!(
            t,
            vec![
                "Add Stripe billing to the dashboard",
                "Monthly and annual plans",
                "Webhook handler",
                "Tests",
                "Test-mode keys",
                "Open a PR when green"
            ]
        );
    }

    #[test]
    fn splits_then_and_skips_questions() {
        let t = heuristic("migrate the auth tests to vitest, keep coverage >= 85%, then delete the jest config. can you also explain why?", &[]);
        assert_eq!(t, vec!["Migrate the auth tests to vitest, keep coverage >= 85%", "Delete the jest config"]);
    }

    #[test]
    fn skips_existing() {
        let t = heuristic("delete the jest config", &["Delete the jest config".into()]);
        assert!(t.is_empty());
    }
}
