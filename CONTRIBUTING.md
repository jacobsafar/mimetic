# Contributing to Mimetic

Mimetic is open source under the [MIT license](LICENSE), and contributions are welcome. This guide
says what helps most and how to get a PR merged. For quick questions or to say hi, join us on
[Discord](https://discord.gg/mUywmwHrMJ).

## The best ways to help

- **Report bugs** with the [bug form](https://github.com/jacobsafar/mimetic/issues/new?template=bug_report.yml).
  The most useful ones show a to-do Mimetic got wrong (found, missed, or checked off without proof).
- **Fix bugs.** Look for [`good first issue`](https://github.com/jacobsafar/mimetic/labels/good%20first%20issue)
  and [`help wanted`](https://github.com/jacobsafar/mimetic/labels/help%20wanted).
- **Add cases.** A failing test for a real prompt or transcript line that Mimetic misreads is a
  great first PR, even without the fix.
- **Triage.** Point out duplicates, confirm bugs on the latest build, and test open PRs.

Ideas and features start in [Discussions](https://github.com/jacobsafar/mimetic/discussions/categories/ideas),
not as a PR. Agree on the approach there first; a feature PR without that may be closed.

## Rules for a PR

1. **One problem per PR.** Include everything that fix needs (code, tests, docs). Cleanups and a
   second fix go in their own PRs.
2. **Show that it works.** Say how you found the problem, how you checked the fix and what you saw.
   "Tests pass" alone isn't evidence. UI changes need before and after screenshots (upload them to
   the PR, don't commit them).
3. **Keep Mimetic's promises.** It stays read-only, local and private, and "done" needs proof. See
   [AGENTS.md](AGENTS.md#what-we-never-compromise-on).
4. **No personal data.** Never commit real transcripts, ledgers, logs, keys or paths with your user
   name, and commit with your GitHub noreply email. CI's privacy check fails a PR that has them.
5. **Say if an agent did the work.** End the PR description with the model and harness. Agent PRs
   are welcome; you're responsible for what you submit.
6. **Keep it mergeable.** Rebase when it conflicts. A conflicting PR with no activity for 14 days
   may be closed.

Use a conventional title in plain words: `fix(extract): pasted git output isn't a to-do`,
`feat(drops): ...`, `docs: ...`.

## Develop

You need Rust (stable). The Mac app also needs macOS on Apple silicon and Xcode's command line tools.

```sh
git clone https://github.com/jacobsafar/mimetic && cd mimetic
git config core.hooksPath .githooks   # privacy check before every commit
cargo test
cargo run -- ingest tests/fixtures/claude.jsonl --dry --stop    # one transcript, in-memory ledger
MIMETIC_DB=/tmp/mimetic-dev.db MIMETIC_PORT=7458 cargo run -- daemon   # leaves your real ledger alone
mac/package.sh                                                  # → mac/build/Mimetic.app and .dmg
```

Before you push: `cargo fmt`, `cargo clippy --all-targets -- -D warnings`, `cargo test`. CI runs the
same checks on Linux and builds the Mac app on macOS; both must pass before a merge.

Where things are: `src/transcript/` (readers), `src/extract.rs` (to-dos), `src/triage.rs` (proof),
`src/judge_cli.rs` (the AI judge), `src/engine.rs`, `src/ledger.rs`, `src/view.rs`, `ui/` (dashboard
and drop), `mac/` (menu-bar app and packaging).

## Conduct and security

Everyone here follows the [code of conduct](CODE_OF_CONDUCT.md). Report vulnerabilities privately,
as described in [SECURITY.md](SECURITY.md).
