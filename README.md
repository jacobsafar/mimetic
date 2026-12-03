# Mimetic

An overwatcher for your AI coding threads. Mimetic reads every Claude Code and Codex thread, turns
**your own prompts** into a to-do list, and checks each item off only when it sees proof: a passing
test run, a diff, a PR. It never adds anything to the thread's context.

This is **phase 1: read-only.** When an agent stops with work still open, Mimetic records what it
*would* say as you, but it never posts. Later phases add the nudge, Jev's decisions made for you,
the done contract, and the liquid-metal Mac app.

Design: https://claude.ai/artifact/YVAQiMZdmotHks1D8RparK

## Try it

```sh
cargo build --release
./target/release/mimetic ingest tests/fixtures/claude.jsonl --dry --stop
```

On your own threads:

```sh
./target/release/mimetic hooks            # shows the change to ~/.claude/settings.json and ~/.codex/hooks.json
./target/release/mimetic hooks --apply    # writes it (keeps a .json.bak). Codex asks you to trust it in /hooks.
./target/release/mimetic daemon           # listens on 127.0.0.1:7457 and tails ~/.claude/projects and ~/.codex/sessions
./target/release/mimetic status           # every thread, its to-dos and the proof for each
./target/release/mimetic app              # opens the app window, starting the daemon if needed
```

### The Mac app

Download `Mimetic-<version>.dmg` from Releases, open it and drag Mimetic into Applications. It's a
menu-bar app with the watcher inside it, so there's nothing to run in Terminal. On first open it
shows the dashboard and Settings, where you can connect Claude Code and Codex (adds the hooks),
add optional API keys (saved in your Keychain) and turn on "Open at login". Until the app is
signed with a Developer ID, macOS blocks the first open: go to System Settings > Privacy &
Security and click Open Anyway.

Build it yourself with `mac/package.sh` (Xcode and Rust needed; Apple silicon). It writes
`mac/build/Mimetic.app` and `mac/build/Mimetic-<version>.dmg`, and signs and notarizes them when
`DEVELOPER_ID` and `NOTARY_PROFILE` are set.

**Drops on your chats.** A tray in the bottom-right corner holds a liquid-metal drop. Drag it
onto any chat (a T3 Code thread, Claude Code in a terminal, Codex). Mimetic reads the chat's text
through Accessibility to work out which thread it is, and asks with a short list when it can't
tell. The drop then stays pinned to that spot on that window, colored by the thread's state, and
hides when another window covers it. Hover for its name, click for its to-dos and draft,
right-click to change or detach it, and press ⌥⌘M to show every drop's name.

### The app

`mimetic app` opens a window on `http://127.0.0.1:7457`. Threads sit in folders by state
(failing, would speak up, working, paused, done), with a drop per thread sized by activity.
Pick one to see the to-dos pulled from your words, the proof behind each checked item, what
Mimetic would say as you if the agent stopped now, and the last 150 events with what was
decided about each (forgotten, held, kept, proof). On start the daemon reads transcripts touched
in the last 48 hours (`MIMETIC_BACKFILL_HOURS`). `mimetic reset --yes` clears the ledger.

Messages that another agent typed into a thread (T3 Code hand-offs tagged "sent this message,
not the user") name the thread but never become your to-dos.

The hook command never blocks a thread. If the daemon isn't running, it does nothing.

## Models

| Job | With a key | Without |
|---|---|---|
| To-dos from your prompt | Claude (`ANTHROPIC_API_KEY`, model `claude-opus-5-5`, override with `MIMETIC_MODEL`) | Rules that keep only asks (sentences that start with a verb of work), at most 8 per message |
| Triage of every event | Jev from TypeSafe AI (`TYPESAFE_API_KEY`) | Word-overlap stand-in |

Everything runs without keys, so you can try it offline. The stand-ins are deliberately simple.

## How it remembers little

Each event gets three typed questions: which to-do is it about, is it proof that to-do is done,
and should it be kept. Noise is dropped at once, maybe-relevant events sit in a five-minute
attention buffer, and proof is kept as a pointer (file and line) into the transcript, never as a
copy. The SQLite ledger (`~/Library/Application Support/mimetic/ledger.db`, or `MIMETIC_DB`) holds
only prompts, to-dos, evidence pointers and verdicts.

## Layout

- `src/transcript/` reads Claude Code JSONL and Codex rollouts into one event type
- `src/extract.rs` turns prompts into to-dos
- `src/triage.rs` asks Jev (or the stand-in) about each event
- `src/ledger.rs` is the SQLite ledger
- `src/engine.rs` ties it together and drafts the would-be nudge on Stop
- `src/hooks.rs` installs the hook, dry run by default
