---
status: implemented  # draft | approved | implemented
phase: 3
tasks: [T-116]
related: [spec 0002, spec 0003, spec 0004, spec 0007, spec 0008]
---

# Spec: Tab and pane context menus and middle-click close

Adds a right-click menu on tabs and on the panes of a split tab, and a
middle-click that closes a pane. Pins where the pane's menu opens, what each
item does, and that closing still asks about SFTP edits.

Approved by the owner on 2026-12-01, with the answers to the draft's open
questions written in below.

## Problem & goal

Cloning, closing or restarting a tab or pane today needs a keyboard shortcut
or the palette, and restarting and cloning don't exist at all. Users who
work with the mouse want these where the tab or pane is.

Done means: right-clicking a tab or a pane's grab handle shows its menu, a
middle click on the handle closes the pane, and every item acts on the tab or
pane that was clicked.

## Scope

**In scope:**

- A menu on a tab, in the tab bar and the side list: Clone, Rename, Close,
  Close others, Restart.
- A menu on a pane's grab handle (spec 0007): Split right, Split down, Zoom,
  Clone, Close, Restart.
- A middle click on a pane's grab handle closes that pane.
- Commands for what is new: `tab.clone`, `tab.closeOthers`, `tab.restart`,
  `pane.restart`.

**Out of scope:**

- A menu or a close gesture inside the terminal itself: a right click there
  pastes and a middle click pastes the primary selection, as spec 0002
  pins. Never.
- Menus for the sidebar, the file browser and plugin panels (their own specs).
- Menu items from plugins (*Later*, with spec 0016's commands).
- Middle-click on a tab: spec 0003 already closes it.

## Design

### Affected areas

- `src/layout/menus.rs` (new): the open menu, its items and what each does.
- `src/layout/chrome.rs`, `src/layout/splits.rs`: the right click on a tab,
  the right and middle click on a grab handle.
- `src/layout/closing.rs`: closing every other tab as one close.
- `src/commands/mod.rs`: the four new commands.

### Model

- **Where the pane menu is [load-bearing].** The grab handle is the only
  place a pane takes a right click for a menu or a middle click to close.
  The handle shows on the panes of a split tab that isn't zoomed, so a tab
  of one pane has no pane menu; its tab menu does the same.
- **The clicked one, not the focused one.** A tab's items act on that tab
  without showing it first; only Clone and Rename change what is shown. A
  pane's items focus that pane and then act on it.
- **Clone (tab):** a new tab right after it, with one pane: the profile and
  working directory of the tab's focused pane, as a split takes them (spec
  0003, flow 1). The program a pane runs is never copied, and neither is
  its output.
- **Clone (pane):** a split of that pane with the same profile and
  directory, to the right if there is room, else below, else nothing.
- **Restart:** the pane's program is stopped and its profile, as configured
  now, starts again in the same pane and working directory, with an empty
  scrollback. An SSH pane connects again. Nothing asks first, as for Close.
  A tab restarts each of its terminal panes; a files pane is left alone,
  and so is the pane's SFTP sidebar. A restored tab that was never shown
  has started nothing yet, so Restart leaves it waiting: its panes start
  when it is first shown (spec 0003, flow 6).
- **Close, Close others:** through `Workspace::close` (spec 0008, flow 3), so
  SFTP edits that would go are asked about once, for all the tabs closing.
- Split right, Split down, Zoom, Close and Rename are the commands of spec
  0004, run on the clicked tab or pane.

### Flows

1. Right-click a tab: its menu opens at the pointer. Escape or a click
   elsewhere closes it and nothing changes.
2. Right-click another tab or handle while a menu is open: that one's menu
   replaces it.
3. Clone on a tab: the new tab opens right after it and is shown.
4. Close others on a tab: every other tab closes and the clicked one is
   shown. With SFTP edits in the others, the prompt of spec 0008 comes
   first and Cancel keeps them all. With one tab open, the item is disabled.
5. Restart on a pane whose program has exited, failed to start, or waits
   for Enter to connect: the profile starts.
6. Right-click a pane's grab handle: the pane is focused and its menu opens.
7. Middle-click a grab handle: the pane closes as `pane.close` does, the
   SFTP prompt included.
8. `tab.restart` and `pane.restart` from the palette act on the shown tab
   and the focused pane; on a files pane `pane.restart` does nothing.

### Startup impact

Nothing. A menu is built when it's opened; the boot path is unchanged.

### Platform notes

- **Windows 11 and Linux (Wayland):** the same. The grab handle sits above
  the terminal and takes its own clicks, so a program with mouse reporting
  (vim, tmux) gets no click that lands on the handle, and keeps every
  click that lands on the terminal.
- **Windows 11:** a restarted pane starts in the working directory its shell
  reported (spec 0002, cwd), else the profile's own.
- **macOS:** only needs to compile.

### Security & privacy

Nothing stored. Clone and Restart take a profile's ID and a directory, never
a pane's output (architecture §Ground rules). No trust boundary is crossed:
the menus call the existing start, split and close paths.

## Acceptance criteria

1. Right-clicking a tab, in the bar or the side list, opens a menu with
   Clone, Rename, Close, Close others and Restart; Escape closes it with the
   tabs unchanged.
2. Clone on a tab that isn't shown opens a new tab right after it, shown,
   with one pane on the profile of the source tab's focused pane; the source
   tab is unchanged.
3. Close on a tab that isn't shown closes that tab and keeps the shown one.
4. Close others on the second of three tabs leaves only that tab, shown; with
   unsent SFTP edits in another tab the spec 0008 prompt appears first and
   Cancel keeps all three.
5. Restart on a pane replaces its program with a fresh one of the same
   profile in the same place in the split; the other panes keep running.
6. Restart on a tab restarts each of its terminal panes and no pane of
   another tab.
7. A pane of a split tab shows a menu on a right click of its grab handle
   with Split right, Split down, Zoom, Clone, Close and Restart, and Split
   right splits that pane even when another pane had the focus.
8. A middle click on a pane's grab handle closes only that pane.
9. A right click inside the terminal still pastes and opens no menu.
10. `tab.clone`, `tab.closeOthers`, `tab.restart` and `pane.restart` are in
    the palette and bindable by ID, with no default key.

## Open questions

None.
