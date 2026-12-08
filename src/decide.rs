//! When an agent stops to ask you something, Mimetic finds the question in its last message so
//! the drop can turn gold and wait for you. Answering for you is off for now (the engine never
//! sends one); the option picking and replies here are kept for when it comes back.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Question {
    pub text: String,
    pub options: Vec<String>,
    /// the option the agent said it would pick
    pub recommended: Option<usize>,
}

/// One answer Mimetic gave (or would give) for you. Kept as a verdict so you can change it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Decision {
    pub question: String,
    pub options: Vec<String>,
    pub choice: usize,
    /// Jev's confidence; 0 when it wasn't asked
    pub confidence: f64,
    /// picked by the fallback (the agent's own pick, or the easiest to undo), not by Jev
    pub flagged: bool,
    /// true when it went to the agent; false when it's only what Mimetic would have said
    #[serde(default)]
    pub sent: bool,
    /// when it was decided; names it when you change it
    #[serde(default)]
    pub at: String,
    /// you picked another option
    #[serde(default)]
    pub changed: bool,
}

/// Jev's pick counts only when it's at least this sure.
pub const SURE: f64 = 0.6;

const ASKING: &[&str] = &[
    "should i",
    "shall i",
    "do you want",
    "want me to",
    "would you like",
    "can i",
    "may i",
    "ok to",
    "okay to",
    "ready to",
    "which ",
    "or should",
];

/// What an agent says when the next step is yours: something only you can do (sign in, buy,
/// send a key), or your go.
const YOUR_TURN: &[&str] = &[
    "waiting on you",
    "waiting for you",
    "waiting on your",
    "waiting for your",
    "needs your go",
    "need your go",
    "needs your ok",
    "need your ok",
    "needs your approval",
    "need your approval",
    "needs you to",
    "need you to",
    "i need from you",
    "in your terminal",
    "then tell me",
    "and tell me",
    "tell me, and i'll",
    "tell me and i'll",
    "tell me when",
    "once you've",
    "once you have",
    "when you're ready",
];

/// Words that turn a hand-over around ("nothing is waiting on you").
const NOT: &[&str] = &["nothing", "no", "not", "never", "none"];

/// Whether the clause right before a cue turns it around: a negation among its last three
/// words, in the same clause ("there's nothing I need from you", not "I couldn't, so it needs
/// your go").
fn negated(before: &str) -> bool {
    let clause = before
        .rsplit(['.', ';', ':', ',', '\u{2014}', '!', '?'])
        .next()
        .unwrap_or("");
    clause.split_whitespace().rev().take(3).any(|w| {
        let w = w.replace('\u{2019}', "'");
        let w = w.trim_matches(|c: char| !c.is_alphanumeric() && c != '\'');
        let w = w.strip_suffix("'s").unwrap_or(w);
        NOT.contains(&w) || w.ends_with("n't")
    })
}

/// An offer to carry on with what's already asked: that gets the nudge, not a wait.
const CARRY_ON: &[&str] = &[
    "continue",
    "carry on",
    "keep going",
    "proceed",
    "the rest",
    "remaining",
    "finish",
];

/// The line where the agent hands the next step to you, if its last message ends that way
/// ("Two things are still waiting on you", "run this in your terminal, then tell me"). It must
/// be near the end, or followed only by a list (what it needs). Quoted and code text don't
/// count: that's the agent describing words, not saying them.
pub fn waiting_on_you(reply: &str) -> Option<String> {
    let mut fenced = false;
    let lines: Vec<&str> = reply
        .lines()
        .map(str::trim)
        .filter(|l| {
            if l.starts_with("```") {
                fenced = !fenced;
                return false;
            }
            !fenced && !l.is_empty()
        })
        .collect();
    let tail = lines.len().saturating_sub(12);
    (tail..lines.len()).rev().find_map(|i| {
        let near = i + 6 >= lines.len() || lines[i + 1..].iter().all(|l| is_option(l));
        if !near {
            return None;
        }
        let low = unquoted(&lines[i].to_lowercase().replace('\u{2019}', "'"));
        // every cue on the line counts: one that's turned around ("nothing is waiting on you")
        // or a soft one beside an offer to carry on doesn't hide a hard one later
        let offer = CARRY_ON.iter().any(|c| low.contains(c));
        let handed = YOUR_TURN.iter().any(|cue| {
            low.match_indices(cue).any(|(at, _)| {
                let soft = matches!(*cue, "tell me when" | "when you're ready");
                !(negated(&low[..at]) || (soft && offer))
            })
        });
        if !handed {
            return None;
        }
        Some(crate::model::clip(&clean(lines[i]), 200))
    })
}

/// A line without what's in backticks or double quotes.
fn unquoted(l: &str) -> String {
    let mut out = String::new();
    let mut inside: Option<char> = None;
    for c in l.chars() {
        match inside {
            Some(q) if c == q || (q == '\u{201c}' && c == '\u{201d}') => inside = None,
            Some(_) => {}
            None if matches!(c, '`' | '"' | '\u{201c}') => inside = Some(c),
            None => out.push(c),
        }
    }
    out
}

/// The question the agent stopped on, if its last message ends by asking you one.
pub fn question_in(reply: &str) -> Option<Question> {
    let lines: Vec<&str> = reply
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    // the question has to be near the end: a question early on, then more work, isn't a stop
    let tail = lines.len().saturating_sub(12);
    let qi = (tail..lines.len())
        .rev()
        .find(|&i| lines[i].contains('?') && !is_option(lines[i]))?;
    // and nothing but its options may follow it
    if !lines[qi + 1..].iter().all(|l| is_option(l)) {
        return None;
    }
    let text = clean(lines[qi]);
    // the options: the list right before the question, else right after it
    let before: Vec<String> = lines[..qi]
        .iter()
        .rev()
        .take_while(|l| is_option(l))
        .filter_map(|l| option(l))
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let after: Vec<String> = lines[qi + 1..]
        .iter()
        .take_while(|l| is_option(l))
        .filter_map(|l| option(l))
        .collect();
    let mut options = if before.len() >= 2 { before } else { after };
    let lower = text.to_lowercase();
    if options.len() < 2 {
        // a yes/no question about one next step
        if !ASKING.iter().any(|a| lower.contains(a)) || lower.contains("which ") {
            return None;
        }
        options = vec!["Yes, go ahead.".into(), "No, leave it.".into()];
    }
    if options.len() > 6 {
        return None;
    }
    let recommended = recommended(&lines, &options);
    Some(Question {
        text,
        options,
        recommended,
    })
}

fn is_option(l: &str) -> bool {
    option(l).is_some()
}

/// A list item's text: "1. x", "2) x", "- x", "* x", "A. x", "**B)** x", "Option C: x".
fn option(l: &str) -> Option<String> {
    let l = l.trim_start_matches('#').trim();
    let l = l.trim_start_matches("**");
    let rest = if let Some(r) = l.strip_prefix("- ").or_else(|| l.strip_prefix("* ")) {
        r
    } else if let Some(r) = l
        .strip_prefix("Option ")
        .or_else(|| l.strip_prefix("option "))
    {
        let mut c = r.chars();
        let k = c.next()?;
        if !k.is_ascii_alphanumeric() {
            return None;
        }
        c.as_str().trim_start_matches(['.', ')', ':']).trim_start()
    } else {
        let mut c = l.char_indices();
        let (_, k) = c.next()?;
        let (i, sep) = c.next()?;
        let numbered = k.is_ascii_digit() || (k.is_ascii_uppercase() && sep != ' ');
        if !numbered || !matches!(sep, '.' | ')' | ':') {
            return None;
        }
        &l[i + 1..]
    };
    let t = clean(rest);
    (t.len() >= 2).then_some(t)
}

fn clean(s: &str) -> String {
    s.replace("**", "")
        .replace('`', "")
        .trim_start_matches([':', ' ', ')', '.'])
        .trim()
        .to_string()
}

/// "(recommended)" on an option, or "I'd go with 2" / "I recommend option B" in the message.
fn recommended(lines: &[&str], options: &[String]) -> Option<usize> {
    if let Some(i) = options
        .iter()
        .position(|o| o.to_lowercase().contains("recommend"))
    {
        return Some(i);
    }
    for l in lines.iter().rev() {
        let low = l.to_lowercase();
        for cue in [
            "recommend option ",
            "recommend ",
            "i'd go with ",
            "i would go with ",
            "i'd pick ",
        ] {
            if let Some(rest) = low.split(cue).nth(1) {
                let k = rest
                    .trim_start_matches("option ")
                    .trim_start_matches('(')
                    .chars()
                    .next()?;
                let i = if k.is_ascii_digit() {
                    k.to_digit(10)? as usize
                } else if k.is_ascii_lowercase()
                    && rest.chars().nth(1).is_none_or(|c| !c.is_alphabetic())
                {
                    (k as u8 - b'a') as usize + 1
                } else {
                    continue;
                };
                if (1..=options.len()).contains(&i) {
                    return Some(i - 1);
                }
            }
        }
    }
    None
}

const CANT_UNDO: &[&str] = &[
    "deploy",
    "production",
    "prod ",
    "to prod",
    "live site",
    "merge",
    "force push",
    "force-push",
    "push --force",
    "delete",
    "drop table",
    "drop the",
    "rm -rf",
    "wipe",
    "publish",
    "release",
    "send the email",
    "send an email",
    "email ",
    "post to",
    "tweet",
    "migrate the database",
    "run the migration",
    "charge",
    "payment",
    "refund",
    "rotate",
    "revoke",
    "reset --hard",
];

/// A step that's hard or impossible to take back once it's done. Those are yours to decide.
pub fn cannot_undo(text: &str) -> bool {
    let t = format!("{} ", text.to_lowercase());
    // "no, leave it" undoes nothing
    if t.starts_with("no,") || t.starts_with("no ") || t.starts_with("don't") {
        return false;
    }
    CANT_UNDO.iter().any(|w| t.contains(w))
}

/// Settle on an answer: Jev's pick when it's sure, else the agent's own pick, else the first
/// option that can be undone. `jev` is Jev's (option, confidence), if it was asked.
pub fn settle(q: &Question, jev: Option<(usize, f64)>) -> Option<(usize, f64, bool)> {
    match jev {
        Some((i, c)) if c >= SURE && i < q.options.len() => Some((i, c, false)),
        other => {
            let c = other.map(|(_, c)| c).unwrap_or(0.0);
            q.recommended
                .or_else(|| q.options.iter().position(|o| !cannot_undo(o)))
                .map(|i| (i, c, true))
        }
    }
}

/// What goes to the agent, as you.
pub fn reply_for(q: &Question, choice: usize) -> String {
    let o = &q.options[choice];
    if q.options.len() == 2 && o.starts_with("Yes") {
        return "Yes, go ahead.".into();
    }
    if q.options.len() == 2 && o.starts_with("No,") {
        return "No, leave that for now and carry on with the rest.".into();
    }
    format!("Go with option {}: {}", choice + 1, o)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_numbered_choice_at_the_end_is_a_question_with_options() {
        let msg = "I looked at the cache layer. Two ways to do it:\n\n1. **Keep it in memory** (simplest)\n2. Put it in SQLite so it survives restarts\n\nWhich would you like? I'd go with 2.";
        let q = question_in(msg).unwrap();
        assert_eq!(q.text, "Which would you like? I'd go with 2.");
        assert_eq!(
            q.options,
            [
                "Keep it in memory (simplest)",
                "Put it in SQLite so it survives restarts"
            ]
        );
        assert_eq!(q.recommended, Some(1));
    }

    #[test]
    fn a_yes_or_no_about_the_next_step_is_a_question() {
        let q =
            question_in("The toast now stays open.\n\nShould I also add a test for it?").unwrap();
        assert_eq!(q.options.len(), 2);
        assert_eq!(reply_for(&q, 0), "Yes, go ahead.");
    }

    #[test]
    fn a_report_that_ends_without_asking_is_not_a_question() {
        assert!(question_in("Done. The build passes and the toast stays open.").is_none());
        assert!(
            question_in(
                "Why did it fail? The path was wrong. Fixed it and the tests pass now.\nAll green."
            )
            .is_none()
        );
    }

    #[test]
    fn a_step_handed_to_you_is_your_turn() {
        for msg in [
            "I couldn't run them.\n\nRun `cargo login` in your terminal and tell me when it's done.",
            "The site is live.\n\nTwo things are still waiting on you:\n- buy the test pack\n- refund it",
            "Built and passing. It's on a branch, waiting for your look before I open a PR.",
            "The tools stay off until there are keys. To turn them on:\n1. Create a Mapbox token.\n2. Buy an Open-Meteo plan.\n3. Tell me, and I'll save both keys and switch the tools on.\n\nUntil then, calls to them return \"not enabled\".",
        ] {
            assert!(waiting_on_you(msg).is_some(), "{msg}");
        }
        assert!(waiting_on_you("Done. The build passes and the toast stays open.").is_none());
        for msg in [
            "All done, tests pass. Nothing is waiting on you.",
            "Shipped. There's nothing I need from you.",
            // an offer to carry on gets the nudge, like the question
            "Finished the first two. Tell me when you want me to continue with the rest.",
            // describing the words, not saying them
            "- added a check for `needs your go` and \"in your terminal\"",
            // a hand-over early on, then a long report
            "Run this in your terminal first.\n1\n2\n3\n4\n5\n6\n7\nAll green now.",
            "```\nrun it in your terminal\n```\nDone.",
            "All merged. Nothing's waiting on you.",
            "Done; nothing\u{2019}s waiting on you.",
            "Deployed. There isn't anything waiting on you.",
            "Merged on green, so I don't need your approval.",
        ] {
            assert!(waiting_on_you(msg).is_none(), "{msg}");
        }
        for msg in [
            "I couldn't sign in for you, so it needs your go.",
            "I cannot grant it myself: waiting on you to accept the invite.",
            "No rush. Once you've signed in, run it in your terminal and tell me.",
            "I don't have access to the console; this needs your approval.",
            "When you're ready, run the login in your terminal and I'll finish the rest.",
        ] {
            assert!(waiting_on_you(msg).is_some(), "{msg}");
        }
        assert!(
            waiting_on_you("I'm waiting on CI for the second shard; I'll merge once it's green.")
                .is_none()
        );
    }

    #[test]
    fn steps_that_cant_be_undone_are_yours() {
        assert!(cannot_undo("Deploy to production now"));
        assert!(cannot_undo("Merge the PR"));
        assert!(cannot_undo("Should I delete the old branch?"));
        assert!(!cannot_undo("Put it in SQLite so it survives restarts"));
        assert!(!cannot_undo("No, leave it."));
    }

    #[test]
    fn jev_unsure_falls_back_to_the_agents_pick_and_is_flagged() {
        let q = Question {
            text: "Which?".into(),
            options: vec!["Deploy it".into(), "Keep it local".into()],
            recommended: None,
        };
        assert_eq!(settle(&q, Some((0, 0.9))), Some((0, 0.9, false)));
        // unsure: the first option that can be undone
        assert_eq!(settle(&q, Some((0, 0.3))), Some((1, 0.3, true)));
        let q = Question {
            recommended: Some(0),
            ..q
        };
        assert_eq!(settle(&q, None), Some((0, 0.0, true)));
    }
}
