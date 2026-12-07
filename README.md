# Mimetic

[![Discord](https://img.shields.io/badge/chat-Discord-5865F2?logo=discord&logoColor=white)](https://discord.gg/mUywmwHrMJ)

"Did the agent do everything I asked of it?" Mimetic makes sure that answer is yes.

Mimetic reads your Claude Code, Codex and T3 Code
threads on your Mac, turns **your own words** into a to-do list, and checks each item off only
when it sees the work itself: the change that does what you asked, the build, test, install
or PR you asked for, or the reply that gives the ideas or answer you asked for. When an agent stops with work still open, Mimetic drafts what you'd say to push it
on. It makes sure you get what you asked for; it isn't in charge of shipping, so it never adds a
PR, merge or deploy you didn't ask for.

It is **read-only** unless you say otherwise: it never types into a chat. The one thing you can turn
on, chat by chat, is letting it speak for you (**Speak for me in this chat** on the dashboard).
Then, when the agent stops with to-dos still open, Mimetic sends your next message: the nudge. In
a T3 Code chat running Claude it goes in as a message (`t3 thread send`; T3 marks it as sent through its tools),
elsewhere Mimetic's Stop hook hands it to Claude Code or Codex. Never twice in a row, never while its sub-agents are still working,
and each ask only once: the agent's answer is in the chat for you to read (a new ask waits 15
minutes after the last nudge, unless you wrote since). In a T3 Code chat you're in (you wrote in
the last 15 minutes) it holds its nudge, and sends it once you've been away that long. When the
agent stops to ask you something, or hands you the next step ("run this in your terminal", "needs
your go"), Mimetic doesn't answer for you; only "want me to carry on?" with your to-dos open gets the nudge.

> Mimetic is an independent project. It is not affiliated with or endorsed by Anthropic, OpenAI or
> T3 Tools. "Claude Code", "Codex" and "T3 Code" are named only to say which apps it reads.

## Install

Download `Mimetic-<version>.dmg` from [Releases](https://github.com/jacobsafar/mimetic/releases),
open it and drag Mimetic into Applications. It's a Dock app with the watcher inside it, so
there's nothing to run in Terminal. Closing its window keeps it watching; quit it from the Dock to stop. Apple silicon, macOS 13 or later.

Until releases are signed with a Developer ID, macOS blocks the first open: go to System
Settings > Privacy & Security and click Open Anyway.

## Use it

1. **Pick the chats to watch.** Open Mimetic: its window is the dashboard. Click **Watch a chat…**
   for a list of your recent chats (T3 Code, Claude Code, Codex), or **Watch every new T3 thread
   automatically**. Each watched chat shows as a drop, colored by its state, and the Dock icon
   counts the ones waiting on you. **Stop watching** takes one off.
2. **Allow Accessibility** (System Settings > Privacy & Security > Accessibility), only if you
   want **Open chat** to jump to the thread's row in T3 Code's sidebar. macOS asks the first time.
3. **Connect your accounts and turn on the AI judge** in Settings. Like T3 Code, Mimetic uses the
   Claude Code or Codex you're already signed in to (`claude auth login`, `codex login`); it never
   asks for a password, key or token. Connect as many accounts as you like, each in its own folder
   (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`), or click **Import from T3 Code** to bring over T3 Code's. Mimetic
   reads the chats in each one, and the judge asks them in order, moving on when one is signed out
   or out of usage. Without the judge, Mimetic matches words, which is often wrong.
4. **Read the dashboard** (⌘D brings it back) to see each watched chat: its to-dos, the proof behind
   each checked item, what Mimetic would say as you, and what it saw.

Only the chats you watch show up. Settings can also connect Mimetic's hook to Claude Code
and Codex so it hears the moment an agent stops.

## How it works

- **To-dos come from your words only.** A sentence counts when it asks for work ("add billing",
  "build to my phone"). Pasted output, descriptions, questions and vague pushes ("keep going")
  don't. Briefs that another agent or a coordinator wrote into a thread are never your to-dos.
  With the judge on, a to-do that leans on what came before ("make it stay until I close it") is also
  said plainly ("keep the save toast open until the user closes it"), with your own words
  under it.
- **Done means the work is there.** A to-do is done when the agent's own work shows it: the change
  that does it, the build, test, install or PR when that's what you asked for, or the reply that
  gives you the ideas or answer you asked for. An agent saying "done" only makes it *claimed*. When the judge saw no proof for a claim, it looks once more where
  the proof often is: the tool runs that led up to the claim (even ones too far back to show
  before) and the end of each helper's transcript the chat heard from, so work a sub-agent or a
  delegated T3 task did can settle it.
  The judge also sees what the agent did right after each older ask, so work finished early in a
  long chat still counts. With the judge on, Claude or
  Codex checks a watched chat when its agent stops, and only when there's open work and something
  new since its last look (it's sent only what's new). The Stop hook waits for that answer, up to
  about a minute, so the nudge is decided on it; if the judge fails or is slow, the agent stops as
  usual and the chat shows as unchecked. It can also mark an item as not a to-do. After updating,
  click **Connect Claude Code and Codex** in Settings once so the Stop hook gets the longer wait.
- **Jev, if you add a TypeSafe key.** With a key in Settings (kept in your Keychain), TypeSafe's
  Jev decides for every event in the chats you watch: which to-do it's about, and
  whether it's proof or the answer you asked for. It reads each watched chat once from the start,
  many events at once, and keeps up as new lines arrive. Only watched chats are sent to TypeSafe;
  everything else stays on the Mac. Claude still writes the plain versions and the nudges.
- **Questions are yours.** When the agent stops on a question ("Which would you like?", "Should I
  also add a test?"), Mimetic doesn't answer for you, even with speaking for you on: the chat turns
  gold and waits for you.
- **New T3 threads, watched for you.** With **Watch every new T3 thread automatically** on (dashboard, or the Dock icon's menu),
  every T3 Code thread you start from then on (on Claude; Mimetic reads T3's Claude threads) is
  watched with **Speak for me** on. Threads an agent starts, sub-agents (they
  come along with their thread as always) and threads from before you turned it on aren't. Stop watching
  one and it stays unwatched, even after T3 hands it to another account. A thread quiet for 30 days
  leaves the list.
- **It tells you when a harness changes its format.** Claude Code, Codex and T3 Code change how
  they write chats without warning, and a line read wrong fails quietly (a harness note taken for
  your words, or your words never read). Mimetic notes each kind of line it has never seen, logs
  it once, and the dashboard's footer says "1 transcript format Mimetic doesn't read yet", with
  the kinds on hover.
- **It remembers little.** Noise is forgotten at once, maybe-relevant events sit in a short
  attention buffer, and proof is kept as a pointer (file and line) into the transcript, never as
  a copy. The ledger is a SQLite file at `~/Library/Application Support/mimetic/ledger.db`.
- **It only reads**, apart from nudges you let it send. Transcripts under `~/.claude/projects` and `~/.codex/sessions`, and T3 Code's
  local database (opened read-only) for thread titles.

Nothing leaves your Mac unless you turn on the judge, which sends the watched chat's to-dos and
recent events to the provider you picked, through that provider's own CLI.

## Build from source

You need Rust (stable) and, for the Mac app, Xcode's command line tools.

```sh
cargo test
cargo build --release
./target/release/mimetic ingest tests/fixtures/claude.jsonl --dry --stop   # try it on a sample
mac/package.sh                                                              # → mac/build/Mimetic.app and the .dmg
```

`mac/package.sh` signs with your local "Apple Development" certificate when there is one (so the
Accessibility permission survives rebuilds), ad-hoc otherwise, and with a Developer ID and
notarization when `DEVELOPER_ID` and `NOTARY_PROFILE` are set.

The watcher also runs on its own:

```sh
mimetic daemon           # 127.0.0.1:7457, tails ~/.claude/projects and ~/.codex/sessions
mimetic status           # every thread, its to-dos and the proof for each
mimetic hooks [--apply]  # show (or write) the Stop hook for Claude Code and Codex
mimetic app              # the dashboard in a browser window
mimetic reset --yes      # clear the ledger
```

| Setting | What it does |
|---|---|
| `MIMETIC_JUDGE=on\|claude\|codex` | The AI judge, through your accounts' own sign-in (the app sets this); a driver name asks those accounts first |
| `MIMETIC_PROVIDERS` | Your accounts list (default `~/Library/Application Support/mimetic/providers.json`) |
| `MIMETIC_JUDGE_MODEL` | Model for the judge (default `sonnet` for Claude) |
| `ANTHROPIC_API_KEY` | Optional: Claude extracts to-dos instead of the rules |
| `TYPESAFE_API_KEY` | Optional: Jev decides for every event in the chats you watch |
| `MIMETIC_BACKFILL_HOURS` | How far back to read on start (48) |
| `MIMETIC_DB`, `MIMETIC_PORT`, `MIMETIC_T3_DB` | Where things are |

## Layout

- `src/transcript/` reads Claude Code JSONL and Codex rollouts into one event type
- `src/extract.rs` turns your prompts into to-dos
- `src/triage.rs` decides what each event is about and whether it's proof
- `src/judge_cli.rs` asks Claude Code or Codex, through their own sign-in
- `src/ledger.rs` is the SQLite ledger; `src/engine.rs` ties it together
- `src/t3.rs` reads T3 Code's thread titles; `src/view.rs` shapes the app's data
- `ui/` is the dashboard; `mac/` is the Dock app and packaging

## Contributing

Bug reports, fixes and test cases are welcome; ideas start in
[Discussions](https://github.com/jacobsafar/mimetic/discussions), and you can chat with us on
[Discord](https://discord.gg/mUywmwHrMJ). See [CONTRIBUTING.md](CONTRIBUTING.md)
and, for coding agents, [AGENTS.md](AGENTS.md). Security issues: [SECURITY.md](SECURITY.md).

## License

[MIT](LICENSE)
