#!/usr/bin/env bash
# Keeps personal information out of this public repo. Fails on:
#  - an email address that isn't a noreply or example address
#  - a home folder path other than the made-up /Users/you (or /home/you)
#  - a commit whose author or committer email isn't a noreply address
#  - any word in your own denylist, kept outside the repo (one per line):
#    ${MIMETIC_DENYLIST:-~/.config/mimetic/denylist}
#
# Usage:
#   scripts/privacy-check.sh            # every tracked file
#   scripts/privacy-check.sh --staged   # what you're about to commit (the pre-commit hook)
#   scripts/privacy-check.sh --commits <range>   # commit emails, e.g. origin/main..HEAD
set -euo pipefail

ok_email='(noreply@anthropic\.com|noreply@github\.com|[A-Za-z0-9._+-]+@users\.noreply\.github\.com|[A-Za-z0-9._+-]+@example\.(com|org)|you@acme\.dev)'
email='[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,}'
home='/(Users|home)/[A-Za-z0-9._-]+'
deny="${MIMETIC_DENYLIST:-$HOME/.config/mimetic/denylist}"
fail=0

report() { echo "privacy: $1" >&2; fail=1; }

# the text to scan: staged additions, or every tracked file
scan() {
  if [[ "${1:-}" == "--staged" ]]; then
    git diff --cached -U0 --no-color -- . ':!scripts/privacy-check.sh' | grep -E '^\+' | grep -vE '^\+\+\+ ' || true
  else
    git grep -nI -e '' -- . ':!scripts/privacy-check.sh' || true
  fi
}

check_commits() {
  local range="$1"
  while IFS='|' read -r sha a c; do
    for e in "$a" "$c"; do
      [[ "$e" =~ ^$ok_email$ ]] || report "commit ${sha:0:7} uses a personal email ($e); set git config user.email to your GitHub noreply address"
    done
  done < <(git log --format='%H|%ae|%ce' "$range")
}

if [[ "${1:-}" == "--commits" ]]; then
  check_commits "${2:?range}"
  exit $fail
fi

text="$(scan "${1:-}")"

while read -r hit; do
  [[ -z "$hit" ]] && continue
  [[ "$hit" =~ ^$ok_email$ ]] || report "email address: $hit"
done < <(grep -oE "$email" <<<"$text" | sort -u)

while read -r hit; do
  [[ -z "$hit" || "$hit" == "/Users/you" || "$hit" == "/home/you" || "$hit" == "/home/runner" ]] && continue
  report "home folder path: $hit (use /Users/you)"
done < <(grep -oE "$home" <<<"$text" | sort -u)

if [[ -f "$deny" ]]; then
  while IFS= read -r word; do
    word="${word%%#*}"; word="$(echo "$word" | xargs)"
    [[ -z "$word" ]] && continue
    grep -qiF -- "$word" <<<"$text" && report "a word from your denylist ($deny) is in the change"
  done < "$deny"
fi

# when committing, the identity you're about to commit as
if [[ "${1:-}" == "--staged" ]]; then
  e="$(git config user.email || true)"
  [[ "$e" =~ ^$ok_email$ ]] || report "git config user.email is $e; use your GitHub noreply address (git config user.email <id>+<login>@users.noreply.github.com)"
fi

if [[ $fail -ne 0 ]]; then
  echo "privacy: fix the above, or replace it with made-up text (see AGENTS.md)." >&2
fi
exit $fail
