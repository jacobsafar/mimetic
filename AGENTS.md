# Mimetic

Mimetic is an overwatcher for AI coding threads on a Mac. It reads Claude Code, Codex and T3 Code
threads, turns the person's own words into to-dos, checks each off only with proof, and drafts what
they'd say when an agent stops early. A Rust watcher (`src/`) does the work; a Swift Dock app
(`mac/`) runs it and shows the dashboard (`ui/`), where the person picks the chats it watches.

This file is for coding agents working on Mimetic (and for people, too). `CLAUDE.md` points here.

## What we never compromise on

1. **Read-only by default.** Mimetic never types into a chat and never writes another app's data.
   T3 Code's database is opened with `mode=ro`. The one exception is opt-in, per chat (or, with
   "Watch every new T3 thread automatically" turned on, for each T3 thread started after that): with
   "Speak for me in this chat" on, Mimetic sends your next message (the nudge about open to-dos):
   into a T3 Code chat running Claude through `t3 thread send`, otherwise as the Stop hook's reply. Never right
   after Mimetic spoke (`stop_hook_active`, or the stop after a T3 send), never while the chat's
   sub-agents are still working, and each ask only once (a new one waits 15 minutes after the
   last nudge unless the person wrote since). In a T3 Code chat the person is in (wrote in the
   last 15 minutes) it's held, and goes once they've been away that long. When the agent stops to ask
   you something, or hands you the next step ("run this in your terminal", "needs your go"),
   Mimetic doesn't answer for you: the chat turns gold and waits (a "want me to
   carry on?" with your to-dos open gets the nudge, never a yes). Nothing else is sent.
2. **Local and private.** Everything stays on the Mac unless the person turns on the AI judge
   (then only through their own Claude Code or Codex CLI) or adds a TypeSafe key for Jev (then
   only the chats they watch). No telemetry. No keys or tokens handled
   by Mimetic for sign-in; API keys, if any, live in the Keychain.
3. **What you asked for, with proof.** Mimetic makes sure what the person asked for gets done;
   it isn't in charge of shipping. "Done" needs the agent's own work to show it: the change that
   does the ask, the run (build, test, install) when that's what was asked, or the reply itself
   when the ask was for words (ideas, names, an answer). An agent saying it's done is only
   "claimed". Never expect or add a PR, merge or deploy nobody asked for.
4. **Your words only.** To-dos come from what the person typed, never from pasted output, agent
   briefs or coordinator relays.
5. **Small and obvious.** Prefer the smallest change that makes the right behavior unsurprising.
   No new machinery because it looks impressive.

## The ways to hurt the person you're working for

- **Writing to their real ledger or transcripts.** Develop with `MIMETIC_DB=/tmp/mimetic-dev.db`
  and `MIMETIC_PORT=7458`. Never edit `~/.claude`, `~/.codex` or `~/.t3`.
- **Killing by pattern.** Don't `pkill -f mimetic`: the person's own Mimetic is running. Stop only
  the process you started.
- **Committing their data.** This repo is public. Never commit real transcripts, ledgers, logs,
  paths with a real user name, team IDs or keys, and never copy text from the person's own chats
  into code, tests, commits or PRs: no names of people, their projects or apps, their company,
  or their email. Fixtures and examples are made up (`/Users/you/acme/...`, "add dark mode").
  Commit as a noreply address. `scripts/privacy-check.sh` runs in CI and as the pre-commit hook
  (`git config core.hooksPath .githooks`); it also reads a personal denylist kept outside the
  repo at `~/.config/mimetic/denylist`.

## Verifying

- `cargo fmt`, `cargo clippy --all-targets -- -D warnings`, `cargo test`. Add a test for any change
  to extraction (`src/extract.rs`), proof rules (`src/triage.rs`) or the engine (`tests/spike.rs`):
  a case that fails before your fix.
- The Mac app builds only on macOS: `mac/package.sh`. For a change in `mac/` or `ui/`, run the app
  and look at it; include screenshots in the PR.

## Pull requests

- Never open a PR unless the person you're working for asks you to.
- One problem per PR. Use a conventional title in plain words, e.g. `fix(drops): drop follows the
  row when the sidebar scrolls`.
- Fill in the PR template. End with the model and harness that did the work.
