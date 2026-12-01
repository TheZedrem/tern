---
status: draft        # draft | approved | implemented
phase: 3
tasks: [T-116]
related: [spec 0003, spec 0004, spec 0007, spec 0008]
---

# Spec: Tab and pane context menus and middle-click close

Adds a right-click menu on tabs and on panes within a tab, and middle-click to
close a tab or pane. Pins which actions the menus offer and how the close paths
reuse the existing ones, so an SFTP edit prompt or a last-tab rule still applies.

## Problem & goal

Closing, cloning and resetting a tab or pane today needs a keyboard shortcut or
the palette. Users who work with the mouse want the same actions where the tab
or pane is.

Done means: right-clicking a tab or pane shows its menu, middle-clicking a tab
or pane closes it, and every item runs the same code path as its command.

## Scope

**In scope:**

- A context menu on a tab: Clone, Rename, Close, Close others, Reset.
- A context menu on a pane: Split right, Split down, Zoom, Clone, Close, Reset.
- Middle-click on a tab closes that tab.
- Middle-click on a pane closes that pane.

**Out of scope** (say where each item lives instead: a later phase, *Later*, never):

- Menus for the sidebar, the file browser and plugin panels.
- Drag-to-reorder tabs (spec 0003 owns tab order).
- Custom menu items from plugins (*Later*, with spec 0016's commands).

## Design

### Affected areas

- `src/layout/tabs.rs`, `src/layout/chrome.rs`: tab bar hit handling and the tab menu.
- `src/layout/` pane rendering: the pane menu and middle-click on a pane.
- `src/layout/closing.rs`: close entry points used by the menus and middle-click.

### Model

- A menu item runs the same action as its command in spec 0004 (`tab.close`,
  `pane.close`, `pane.zoom`, and so on). The menu adds no separate behavior.
- Clone opens a new tab (tab) or split (pane) with the source's profile and
  working directory. A pane whose directory cannot be read clones into the
  profile's default directory.
- Reset clears the pane's terminal state (screen and scrollback reset, the
  program keeps running). The exact meaning is in Open questions.
- Close and middle-click go through `Workspace::close` (spec 0008, flow 3):
  pending SFTP edits still get the prompt.

### Module surface

- `Workspace::tab_menu(ix)` and `Workspace::pane_menu(leaf)` build the menus
  from the same action types the keymap uses.
- Middle-click calls `ask_close_tab` / `close` directly; it does not go through
  the keymap.

### Flows

1. Right-click a tab: its menu opens at the pointer, the tab is focused, and
   Escape or a click elsewhere closes the menu with no change.
2. Choose Clone on a tab: a new tab opens beside it, same profile and working
   directory.
3. Choose Close on a tab with unsent SFTP edits: the spec 0008 prompt shows
   before anything closes.
4. Middle-click a tab: it closes as Close does, with the same prompt in flow 3.
5. Middle-click a pane: it closes as `pane.close` does. A pane that is the last
   in its tab follows spec 0003's last-tab rule.
6. Right-click a pane: the menu opens; choosing Split right or Split down uses
   the pane as the split source.
7. Right-click on the tab's own close button: the tab menu opens, not a close.
8. A right-click or middle-click while a menu is open closes the menu first and
   does nothing else.
9. A pane that has no program left to stop (restored and never started) closes
   without a prompt, as it does today.

### Startup impact

Nothing. The menus are built on the first right-click and the handlers are
ordinary view listeners. Boot path unchanged, no TTFP measurement needed.

### Platform notes

- **Windows 11:** right-click and middle-click arrive as normal mouse events
  through GPUI. A pane's program may use mouse reporting (vim, tmux); those
  programs must not receive a middle-click that the terminal handles itself.
  Check that case on Windows, where ConPTY forwards mouse modes.
- **Linux (Wayland):** middle-click is the primary-selection paste in many
  terminals. Middle-click on a pane takes over that gesture, which the Open
  questions decide.
- **macOS:** only needs to compile.

### Security & privacy

Nothing stored. Clone copies the profile and directory only, never pane output
or scrollback (architecture §Ground rules). No new trust boundary crossed: the
menus call the existing close, split and clone paths.

## Acceptance criteria

1. Right-clicking a tab opens its menu at the pointer; Escape and a click outside
   close it with no change to the tabs (Windows and Linux).
2. Clone on a tab opens a new tab on the same profile and working directory;
   the source tab is unchanged.
3. Middle-click on a tab closes it; with unsent SFTP edits in it, the spec 0008
   prompt appears first and Cancel keeps the tab.
4. Middle-click on a pane closes only that pane; the other panes in the tab keep
   running and keep their focus.
5. Middle-click on the last pane of the last tab follows `close_last_tab`.
6. Right-clicking a pane offers Split right and Split down, and each splits the
   right-clicked pane, not the focused one.
7. A middle-click or right-click while a menu is open closes the menu and does
   not also close a tab or pane.
8. A pane running `vim` or `tmux` with mouse reporting on receives its
   middle-click, not a terminal paste or close (Windows; checked on the ConPTY
   path).
9. Every menu item triggers the same behavior as its keyboard command in the
   palette, including the SFTP prompt on close.

## Open questions

- **Middle-click on a pane vs. paste.** On Linux, middle-click pastes the
  primary selection in many terminals. Options: (a) middle-click closes a pane
  only when the program has no mouse reporting; (b) middle-click on a pane
  always pastes and closing is menu-only. Recommendation: (a).
- **Reset.** Does it clear the screen and scrollback only, or also send the
  terminal reset sequence to the program? Recommendation: clear only, so a
  running program is not disturbed.
- **Clone of a pane running a program.** Clone starts a fresh shell in the same
  directory, not the program. Confirm.
