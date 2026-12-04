<!--
Read CONTRIBUTING.md first. One problem per PR. Use a conventional title in plain words,
e.g. "fix(drops): drop follows the row when the sidebar scrolls".
-->

## Problem

<!-- What's wrong, in a sentence or two. Link the issue or discussion. -->

## Change

<!-- How this fixes it. -->

## Verification

<!-- The tests you added and the checks you ran, and what you saw. "Tests pass" alone isn't
enough. For drops or the dashboard, add before/after screenshots (upload them, don't commit them). -->

- [ ] `cargo fmt`, `cargo clippy --all-targets -- -D warnings`, `cargo test`
- [ ] `mac/package.sh` builds and I ran the app (if `mac/` or `ui/` changed)
- [ ] No real transcripts, keys or personal paths in the diff

<!-- If an agent did the work, end with the model and harness. -->
