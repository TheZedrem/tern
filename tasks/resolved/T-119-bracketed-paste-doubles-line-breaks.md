---
status: now
blocked-by: []
type: bug
---

# T-119: A multi-line paste into WSL gets every line break twice

Reported by the owner, 2026-12-01: pasting a multi-line command into a WSL
pane on Windows 11 shows a blank line after every pasted line — src.

Cause, from reading the code (not yet reproduced in a test): the Windows
clipboard holds lines ending in `\r\n`. `select::paste_bytes` turns each
line break into one `\r` only when bracketed paste is off; with it on, the
text goes out as is, so the shell gets `\r` and `\n` and takes each as a
line break. bash, zsh and fish all turn bracketed paste on, so this is the
usual case. `plugin_io` sends through the same function.

Fix: send every line break (`\r\n`, `\n` or `\r`) as one `\r`, bracketed or
not, as xterm, VTE and Windows Terminal do.

Spec: ../spec/0002-terminal-pane.md (Security & privacy, Paste; amended for
this task, waiting for the owner's OK).

**Definition of Done:**
- `paste_bytes` sends one `\r` per line break in both modes; the test
  `a_bracketed_paste_is_one_paste_that_pasted_text_cant_end_early` expects
  `\r` where it now expects `\n`, and a new one covers `\r\n` and `\r`
  inside a bracketed paste
- Checked in the running app on Windows 11: a three-line command copied
  from a Windows editor pastes into WSL bash, PowerShell and `vim` (insert
  mode) with no blank lines between
- Checked on Linux: the same paste into bash and `vim`
