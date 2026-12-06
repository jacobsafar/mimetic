//! Turn the user's own prompt into to-dos. Claude does it when a key is set; otherwise a
//! plain-text splitter does, so the spike runs with no network at all.

use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};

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
            .or_else(|| {
                std::env::var("ANTHROPIC_AUTH_TOKEN")
                    .ok()
                    .filter(|k| !k.is_empty())
                    .map(Auth::Bearer)
            });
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
                Ok(mut t) => {
                    t.truncate(PROMPT_CAP);
                    Ok(t)
                }
                Err(e) => {
                    eprintln!("mimetic: Claude extraction failed ({e}); using the heuristic");
                    Ok(heuristic(prompt, existing))
                }
            },
        }
    }
}

const SYSTEM: &str = "You read a developer's message to an AI coding agent and list the concrete outcomes they asked for, as a checklist that can later be verified from the agent's work. Use the developer's own words where you can. One outcome per item, each a short imperative phrase. Include constraints they stated (for example \"keep coverage at or above 85%\") as their own items. Leave out greetings, background, descriptions of what they're imagining, opinions, and questions that ask for information rather than work. Most messages have zero to five outcomes; never more than eight. If the message adds nothing new beyond the existing checklist, return an empty list.";

impl Claude {
    async fn todos(&self, prompt: &str, existing: &[String]) -> Result<Vec<String>> {
        let user = if existing.is_empty() {
            format!("<message>\n{prompt}\n</message>")
        } else {
            format!(
                "<existing_checklist>\n{}\n</existing_checklist>\n<message>\n{prompt}\n</message>\nList only outcomes that are not already on the checklist.",
                existing
                    .iter()
                    .map(|t| format!("- {t}"))
                    .collect::<Vec<_>>()
                    .join("\n")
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
            bail!(
                "HTTP {status}: {}",
                v.get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or("unknown error")
            );
        }
        match v.get("stop_reason").and_then(Value::as_str) {
            Some("refusal") => bail!("the model declined"),
            Some("max_tokens") => bail!("output was cut off"),
            _ => {}
        }
        let text = v
            .get("content")
            .and_then(Value::as_array)
            .and_then(|a| {
                a.iter()
                    .find(|b| b.get("type").and_then(Value::as_str) == Some("text"))
            })
            .and_then(|b| b.get("text"))
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("no text block in response"))?;
        let parsed: Value = serde_json::from_str(text)?;
        Ok(parsed
            .get("todos")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default())
    }
}

/// At most this many to-dos come from one message, and a thread stops taking new ones from the
/// stand-in rules past `THREAD_CAP`. A long message is mostly context, not a checklist.
pub const PROMPT_CAP: usize = 8;
pub const THREAD_CAP: usize = 30;

/// The stand-in for Claude: keep only the asks. A sentence or bullet is an ask when it starts
/// with a verb of work ("add", "fix", "ditch", "don't") after any softeners ("can you", "also",
/// "maybe", "just"). A comma list right after an ask ("Monthly and annual plans, tests, ...")
/// is read as that ask's items. Descriptions, opinions and questions are left out.
pub fn heuristic(prompt: &str, existing: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut after_ask = false;
    let push = |item: String, out: &mut Vec<String>| {
        // a parenthesis cut in half by the sentence split
        let item = if item.matches(')').count() > item.matches('(').count() {
            item.replacen(
                ')',
                "",
                item.matches(')').count() - item.matches('(').count(),
            )
        } else {
            item
        };
        let item = capitalize(
            clip_words(&item, 18)
                .trim_end_matches(['.', '!', ';', ',', ':'])
                .trim(),
        );
        if item.chars().count() < 4 {
            return;
        }
        let dup = |e: &String| e.eq_ignore_ascii_case(&item);
        if !out.iter().any(dup) && !existing.iter().any(dup) && out.len() < PROMPT_CAP {
            out.push(item);
        }
    };
    for raw in prompt.lines() {
        let line = raw.trim();
        if line.is_empty()
            || line.starts_with("```")
            || line.starts_with('>')
            || line.starts_with('#')
            || pasted(line)
        {
            after_ask = false;
            continue;
        }
        let bullet = line.starts_with(['-', '*', '•'])
            || line.split_once(['.', ')']).is_some_and(|(n, _)| {
                !n.is_empty() && n.len() <= 2 && n.chars().all(|c| c.is_ascii_digit())
            });
        let line = line.trim_start_matches(['-', '*', '•']).trim();
        let line = line
            .trim_start_matches(|c: char| c.is_ascii_digit())
            .trim_start_matches(['.', ')'])
            .trim();
        for sentence in split_sentences(line) {
            for chunk in split_then(&sentence) {
                let chunk = chunk.trim();
                if chunk.is_empty() {
                    continue;
                }
                match ask(chunk) {
                    Some(a) => {
                        push(a, &mut out);
                        after_ask = true;
                    }
                    None if after_ask && is_list(chunk) => {
                        for item in chunk.split(',') {
                            let item = item.trim().trim_start_matches("and ").trim();
                            if let Some(a) = ask(item) {
                                push(a, &mut out);
                            } else if !item.ends_with('?') {
                                push(item.to_string(), &mut out);
                            }
                        }
                    }
                    // a short bullet under a list of asks is an ask too ("- webhook handler")
                    None if bullet
                        && after_ask
                        && chunk.split_whitespace().count() <= 8
                        && !chunk.ends_with('?') =>
                    {
                        push(chunk.to_string(), &mut out)
                    }
                    None => after_ask = after_ask && bullet,
                }
            }
        }
    }
    out
}

const SOFTENERS: &[&str] = &[
    "can you",
    "could you",
    "would you",
    "will you",
    "can we",
    "could we",
    "please",
    "pls",
    "plz",
    "also",
    "and",
    "then",
    "now",
    "just",
    "maybe",
    "so",
    "ok",
    "okay",
    "i want you to",
    "i want to",
    "i want",
    "i'd like you to",
    "id like you to",
    "i'd like",
    "i need you to",
    "we need to",
    "we should",
    "you should",
    "let's",
    "lets",
    "go ahead and",
    "make sure to",
    "try to",
    "first",
    "finally",
    "next",
    "lastly",
    "after that",
];

const VERBS: &[&str] = &[
    "add",
    "make",
    "build",
    "create",
    "fix",
    "implement",
    "update",
    "change",
    "remove",
    "delete",
    "rename",
    "move",
    "write",
    "run",
    "test",
    "open",
    "ship",
    "deploy",
    "merge",
    "migrate",
    "refactor",
    "replace",
    "set",
    "use",
    "keep",
    "show",
    "put",
    "include",
    "support",
    "handle",
    "wire",
    "connect",
    "integrate",
    "install",
    "upgrade",
    "bump",
    "clean",
    "check",
    "verify",
    "ensure",
    "debug",
    "investigate",
    "review",
    "start",
    "finish",
    "publish",
    "push",
    "commit",
    "document",
    "design",
    "convert",
    "split",
    "combine",
    "increase",
    "decrease",
    "reduce",
    "improve",
    "optimize",
    "polish",
    "redesign",
    "ditch",
    "drop",
    "switch",
    "turn",
    "enable",
    "disable",
    "allow",
    "prevent",
    "block",
    "hide",
    "align",
    "center",
    "resize",
    "animate",
    "generate",
    "draw",
    "port",
    "restore",
    "revert",
    "rewrite",
    "extract",
    "store",
    "save",
    "send",
    "post",
    "fetch",
    "load",
    "cache",
    "sort",
    "filter",
    "group",
    "list",
    "track",
    "log",
    "measure",
    "benchmark",
    "profile",
    "upload",
    "download",
    "import",
    "export",
    "sign",
    "rotate",
    "restart",
    "stop",
    "kill",
    "retry",
    "pin",
    "lock",
    "unlock",
    "label",
    "tag",
    "mark",
    "flag",
    "close",
    "resolve",
    "reply",
    "draft",
    "plan",
    "spec",
    "outline",
    "rebase",
    "squash",
    "cherry-pick",
    "configure",
    "setup",
    "seed",
    "mock",
    "stub",
    "lint",
    "format",
    "type",
    "translate",
    "dont",
    "don't",
    "do",
    "never",
    "always",
    "avoid",
    "stay",
    "leave",
    "get",
    "give",
    "find",
    "look",
    "try",
    "go",
];

/// The ask in `s` with its softeners stripped, or None when `s` isn't an ask.
fn ask(s: &str) -> Option<String> {
    let mut rest = s.trim();
    let lower_full = rest.to_lowercase();
    // questions that ask for information, not work
    if rest.ends_with('?') {
        let polite = [
            "can you",
            "could you",
            "would you",
            "will you",
            "can we",
            "could we",
        ]
        .iter()
        .any(|p| lower_full.starts_with(p));
        if !polite {
            return None;
        }
    }
    loop {
        let l = rest.to_lowercase();
        let Some(p) = SOFTENERS
            .iter()
            .filter(|p| l.starts_with(*p) && l[p.len()..].starts_with([' ', ',']))
            .max_by_key(|p| p.len())
        else {
            break;
        };
        rest = rest[p.len()..].trim_start_matches([' ', ',']);
    }
    let first = rest.split_whitespace().next()?.to_lowercase();
    let first = first.trim_matches(|c: char| !c.is_alphanumeric() && c != '\'' && c != '-');
    if !VERBS.contains(&first) {
        return None;
    }
    // "explain/tell me why" style asks are for information
    if ["tell", "explain", "describe"].contains(&first) {
        return None;
    }
    let ask = rest.trim_end_matches('?').trim();
    if ask.split_whitespace().count() < 2 {
        return None;
    }
    // "keep going", "get it all done", "do what you think": nothing in it could be checked off
    let al = ask.to_lowercase();
    // "don't commit", "never push": rules to keep, not work that can be checked off
    if ["do not ", "don't ", "dont ", "never "]
        .iter()
        .any(|n| al.starts_with(n))
    {
        return None;
    }
    if is_rule(ask) {
        return None;
    }
    if crate::triage::words(ask).is_empty()
        || al.starts_with("do what you")
        || al.starts_with("do whatever")
    {
        return None;
    }
    Some(ask.to_string())
}

/// How to work, not work that gets done: "use your own build folder", "keep both files compiling
/// at every save", "write only the one file below".
pub fn is_rule(s: &str) -> bool {
    let al = s.to_lowercase();
    let al = al.trim_end_matches(['.', '!', ' ']);
    let words: Vec<&str> = al.split_whitespace().collect();
    // what to leave be, said in a few words: "leave weather out", "leave out the weather tab",
    // "leave the footer alone" (not "leave a comment explaining why the flag is left out")
    let leave = words.first() == Some(&"leave")
        && words.len() <= 6
        && (words.get(1) == Some(&"out")
            || (words.last() == Some(&"out")
                // "leave a button to log out" is work
                && !matches!(
                    words.get(words.len().saturating_sub(2)),
                    Some(&"opt") | Some(&"log") | Some(&"sign") | Some(&"check")
                ))
            || words.last() == Some(&"alone")
            || al.ends_with(" as is")
            || al.ends_with(" as it is"));
    // the whole ask is the agent's own choice, which names nothing to check: "do your pick",
    // "go with your recommendation", "your call"
    let core = ["just ", "do ", "go with ", "use ", "take ", "pick "]
        .iter()
        .fold(al, |a, p| a.strip_prefix(p).unwrap_or(a));
    let yours = [
        "your pick",
        "your call",
        "your choice",
        "your recommendation",
        "your judgment",
        "your judgement",
        "what you suggested",
        "what you recommend",
        "what you recommended",
        "what you think is best",
        "whichever you think is best",
    ]
    .contains(&core);
    leave
        || yours
        || al.starts_with("keep ")
        || al.starts_with("stay ")
        || [
            "your own ",
            "your shell",
            "absolute path",
            " at every ",
            " every time",
            " only the ",
            " at all times",
        ]
        .iter()
        .any(|r| format!(" {al} ").contains(r))
}

/// Text you pasted rather than wrote: tool and git output, an agent's formatted reply, ids.
/// None of it is an ask, even when it starts with a verb ("create mode 100644 ...").
fn pasted(line: &str) -> bool {
    let l = line.to_lowercase();
    [
        "mode 100644",
        "mode 100755",
        "file changed",
        "files changed",
        "insertion(+",
        "insertions(+",
        "deletion(-",
        "deletions(-",
        "**",
        "→",
        "taskid",
        "exit code",
    ]
    .iter()
    .any(|p| l.contains(p))
        || line.starts_with(['$', '%', '|', '[', '{', '<'])
        || line.contains(" | ")
        || l.starts_with("error")
        || l.starts_with("warning")
        // ids, paths and urls: one long unbroken token
        || line.split_whitespace().any(|w| w.chars().count() > 40)
}

fn is_list(s: &str) -> bool {
    let items: Vec<&str> = s.split(',').collect();
    items.len() >= 3 && items.iter().all(|i| i.split_whitespace().count() <= 7)
}

fn clip_words(s: &str, n: usize) -> String {
    let w: Vec<&str> = s.split_whitespace().collect();
    if w.len() <= n {
        w.join(" ")
    } else {
        w[..n].join(" ") + "…"
    }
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
            v.extend(
                split_then(&s[i + sep.len()..])
                    .into_iter()
                    .map(|x| format!("then {x}")),
            );
            return v;
        }
    }
    vec![s.to_string()]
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
        let t = heuristic(
            "migrate the auth tests to vitest, keep coverage >= 85%, then delete the jest config. can you also explain why?",
            &[],
        );
        assert_eq!(
            t,
            vec![
                "Migrate the auth tests to vitest, keep coverage >= 85%",
                "Delete the jest config"
            ]
        );
    }

    #[test]
    fn working_rules_in_a_brief_are_not_todos() {
        let brief = "Use your OWN build folder (`-derivedDataPath build/DD-iron`) and your OWN simulator.\n\
            Use absolute paths, your shell starts elsewhere).\n\
            Keep both files compiling at every save.\n\
            Write only the one output file named below.\n\
            Run your own tests and the snapshot tests you need.\n\
            Draw the iron and clay tiles for the spawner.\n\
            Add errand reasons to the errands file (one per errand).";
        let got = heuristic(brief, &[]);
        assert_eq!(
            got,
            vec![
                "Draw the iron and clay tiles for the spawner",
                "Add errand reasons to the errands file (one per errand)"
            ]
        );
    }

    #[test]
    fn pasted_output_and_formatted_text_are_not_todos() {
        let t = heuristic(
            "create mode 100644 firebase.json\n create mode 100644 Sources/App/CloudSetup.swift\n 3 files changed, 40 insertions(+)",
            &[],
        );
        assert!(t.is_empty(), "{t:?}");
        let t = heuristic(
            "- **Build the rose arbor** (timber, iron)\n- Young Tom is holding the ladder\n- The nails\n- Very nearly still → iron",
            &[],
        );
        assert!(t.is_empty(), "{t:?}");
        let t = heuristic(
            "Use task_status with taskId node:delegated-task:command%3Amcp%3Acc29c1b5-13ea-4d0c-b9b4 to read the result",
            &[],
        );
        assert!(t.is_empty(), "{t:?}");
        // your own words around a paste still count
        let t = heuristic(
            "fix this:\nerror: cannot find type 'Plant'\nthen build to my phone",
            &[],
        );
        assert_eq!(t, vec!["Fix this", "Build to my phone"]);
    }

    #[test]
    fn vague_pushes_are_not_todos() {
        let t = heuristic(
            "keep working on it. get it all done. make it even better and more interesting. build to my device",
            &[],
        );
        assert_eq!(t, vec!["Build to my device"]);
    }

    #[test]
    fn skips_existing() {
        let t = heuristic("delete the jest config", &["Delete the jest config".into()]);
        assert!(t.is_empty());
    }

    #[test]
    fn descriptions_are_not_todos() {
        let t = heuristic(
            "think a match-three game but of plants, this is going to be an app for a friend. They love to match things. Yes match-three. Build the first level with 3 plant types and make the tiles swap smoothly.",
            &[],
        );
        assert_eq!(
            t,
            vec!["Build the first level with 3 plant types and make the tiles swap smoothly"]
        );
    }

    #[test]
    fn casual_asks_are_found() {
        let t = heuristic("ditch the orbit idea. just make them rows", &[]);
        assert_eq!(t, vec!["Ditch the orbit idea", "Make them rows"]);
        let t = heuristic("dont color the names. do NOT commit", &[]);
        assert!(t.is_empty(), "{t:?}");
        let t = heuristic(
            "can you build this app out so i can see exactly whats goin on",
            &[],
        );
        assert_eq!(
            t,
            vec!["Build this app out so i can see exactly whats goin on"]
        );
        assert!(heuristic("whats next", &[]).is_empty());
        assert!(heuristic("is mimos the root or mimosis", &[]).is_empty());
    }

    #[test]
    fn long_messages_are_capped() {
        let msg = (0..40)
            .map(|i| format!("Add feature number {i}."))
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(heuristic(&msg, &[]).len(), PROMPT_CAP);
    }
}
