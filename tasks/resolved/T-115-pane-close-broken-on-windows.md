---
status: now
blocked-by: []
type: bug
---

# T-115: pane.close (Ctrl+Shift+W) not working on Windows

Ctrl+Shift+W did not close the focused pane on the owner's Windows 11 machine.

Spec: ../spec/0004-commands-keybindings-palette.md, ../spec/0003-tabs-splits-and-session-restore.md

**Resolved without a code change: not a Tern defect.** Another program on
that machine holds Ctrl+Shift+W as a system-wide hotkey, so Windows never
delivers the key to Tern, and that program sends Ctrl+C to the focused
window instead. It was the STARFACE app; the owner turned its hotkey off.

How it was found (2026-12-01):
- A debug build with a print in `close_focused_pane` and in the pane's
  `key_down` got Ctrl+Shift+D as a split, but for Ctrl+Shift+W it got no
  key at all, only a plain Ctrl+C. The shell printed `^C`.
- `RegisterHotKey` for Ctrl+Shift+W fails with error 1409 (hotkey already
  registered). Tern's other Ctrl+Shift letters are free.

Tern can't take a key back from a system-wide hotkey. The fix is to change
the hotkey in the program that holds it, or to rebind `pane.close` under
`keybindings:` in `config.yaml`.
