---
status: now
blocked-by: []
type: bug
---

# T-115: pane.close (Ctrl+Shift+W) not working on Windows

Ctrl+Shift+W does not close the focused pane on Windows 11. It may be silently dropped or reach the shell instead.

Reproduce: open a split pane, focus one, press Ctrl+Shift+W. Expected: the pane closes. Actual: nothing happens.

The keybinding is correct (line 195 of `src/commands/keymap.rs`), and the action handler exists (`close_focused_pane` in `src/layout/closing.rs:264`). Check whether this is a GPUI keybinding dispatch issue, a ConPTY TTY state issue, or a keymap parsing issue on Windows.

Spec: ../spec/0004-commands-keybindings-palette.md, ../spec/0003-tabs-splits-and-session-restore.md

**Definition of Done:**
- Ctrl+Shift+W closes the focused pane on Windows 11
- Closing a split with Ctrl+Shift+W leaves the other panes untouched
- Closing the last pane in a tab behaves per spec 0003 (new tab or quit)
