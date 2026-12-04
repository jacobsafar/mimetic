# Contributing to Mimetic

Thanks for helping. Issues and pull requests are welcome.

## Before you start

- For anything bigger than a small fix, open an issue first so we can agree on the approach.
- Mimetic is read-only by design: it must never type into a chat or change an agent's context.
  Changes that write anywhere outside Mimetic's own folder need a clear reason.
- Never commit real transcripts, ledgers, keys or personal paths. Test fixtures use made-up
  threads under `/Users/you/acme/...`.

## Develop

```sh
cargo fmt
cargo clippy --all-targets
cargo test
```

The Mac app builds only on macOS: `mac/package.sh` (Xcode command line tools, Apple silicon).
Run the built app from `mac/build/Mimetic.app`, or install it into Applications.

Useful while working:

- `mimetic ingest <transcript.jsonl> --dry --stop` runs one transcript through an in-memory ledger.
- `MIMETIC_DB=/tmp/mimetic.db mimetic daemon` keeps your real ledger untouched.
- The dashboard is plain HTML in `ui/`, served by the daemon at http://127.0.0.1:7457.

## Pull requests

- Keep them focused, with a test for behavior changes (to-do extraction and proof rules
  especially: add a case to `src/extract.rs`, `src/triage.rs` or `tests/spike.rs`).
- CI runs fmt, clippy and tests on Linux and builds the Mac app on macOS. Both must pass.
- By contributing you agree your work is released under the [MIT license](LICENSE).

## Code of conduct

Be kind and assume good faith. Harassment of any kind isn't welcome. We follow the
[Contributor Covenant](https://www.contributor-covenant.org/version/2/1/code_of_conduct/).
