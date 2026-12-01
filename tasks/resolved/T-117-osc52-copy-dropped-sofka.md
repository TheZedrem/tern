---
status: now
blocked-by: []
type: bug
---
# T-117: Copy in sofka (`c`) does nothing in Tern

sofka (a Kubernetes TUI) copies a resource with `c`. Nothing reached the clipboard in a Tern pane on Windows 11: sofka writes the clipboard with OSC 52, which Tern dropped by design (TM-escape-04).

Decided by the owner (2026-11-30): a program's clipboard write is allowed after a prompt in its pane, with the answers Allow once, Allow in this panel, Always allow this program, Always allow all programs and Keep forbidden; the settings `clipboard_write` and `clipboard_programs` hold the lasting ones. Reads stay unanswered.

Spec: ../spec/0002-terminal-pane.md (Security & privacy, Clipboard)

Resolved: `src/terminal/clipboard.rs` (policy and prompt), `src/terminal/foreground.rs` (the program's name from the OS), both settings on the settings screen. Not yet checked: the prompt with sofka in the running app, and the Linux `/proc` lookup with real processes. Follow-up: T-118.
