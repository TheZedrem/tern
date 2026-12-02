---
status: next
blocked-by: []
type: bug
---

# T-120: The tab and pane menu tests fail on Windows, where there is no `cat`

Found while testing T-119 on Windows 11, 2026-12-01 — src (tests).
`cargo test --bins` fails 18 tests in `layout::menus::tests`, 16 of them
with `pane 1 runs no program` (`src/layout/menus.rs`, `pids`). Their
profiles run `command: [cat]` (`two_profiles`), and a Windows PATH without
Git's tools has no `cat.exe`, so no pane ever starts. They came in with
T-116 and presumably pass on Linux.

Separately, `plugins::tests::what_a_swapped_plugins_manifest_adds_stays_off_until_ticked`
failed once in a full run and passed alone, so it may depend on timing.

Spec: ../spec/0023-tab-and-pane-context-menus.md

**Definition of Done:**
- The menu tests start a program that exists on Windows 11 and Linux and
  waits on its input (a per-platform command in `two_profiles`, or whatever
  the other pane tests already use)
- `cargo test` is green on Windows 11 and Linux
- The plugins test is run repeatedly under a full `cargo test`; fixed, or
  filed on its own if it does fail again
