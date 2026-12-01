---
status: next
blocked-by: []
---

# T-116: Right-click menus on tabs and panes, middle-click to close a pane

Right-click a tab for Clone, Rename, Close, Close others and Restart. Right-click a split pane's grab handle for Split right, Split down, Zoom, Clone, Close and Restart. Middle-click the handle to close the pane.

Spec: ../spec/0023-tab-and-pane-context-menus.md

**Resolved:** built as spec 0023 pins, in `src/layout/menus.rs`, with the commands `tab.clone`, `tab.closeOthers`, `tab.restart` and `pane.restart`. Checked in the running app on Windows 11; the Linux run is CI's.
