# Security

Mimetic reads your coding agents' transcripts, so we take reports seriously.

Please report a vulnerability privately through
[GitHub's private vulnerability reporting](https://github.com/jacobsafar/mimetic/security/advisories/new)
rather than a public issue. Include steps to reproduce and what an attacker could reach.

What Mimetic should never do, so these count as security bugs:

- send transcript content anywhere other than the AI judge you picked, through that judge's own CLI
- listen on anything but 127.0.0.1
- write to a chat, to an agent's context, or to another app's data (T3 Code's database is opened read-only)
- store credentials outside the macOS Keychain
