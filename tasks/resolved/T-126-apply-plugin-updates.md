---
status: next
blocked-by: [T-124]
---
# T-126: Keep downloaded plugin updates and apply them when the plugin isn't running

An update is downloaded to `<plugins>/.updates/<id>/<version>/` and put in
place only at Tern's start (in discovery, before any plugin's first
event), on Restart on the Plugins tab, or at once for a disabled plugin;
never under a running plugin. A plugin remembers the key its zip was
checked with, and an update under another key isn't applied. The Plugins
tab says when a version is downloaded and offers Restart; the browser's
Update button downloads and then reads "Restart to update". Reports
`--bench-startup 10` with an update waiting. Area: src.

Spec: ../spec/0025-plugin-updates.md

## Done

`src/plugins/updates.rs` lists, prunes and applies waiting updates.
Discovery applies them before any plugin's first event: every one at
Tern's start, on a later look only those of disabled, idle plugins.
Disabling a plugin and Restart on the Plugins tab halt it and apply its
update at once. One notice names what was updated, with a second line for
a new command line to confirm. The Plugins tab shows the downloaded
version with Restart.

- The remembered key is enforced when the update is downloaded (the
  browser keeps only the plugin's `key`), which is the only way into
  `.updates`. The paused-updates notice and Trust new key are T-127.
- `--bench-startup 10`: 321.1 ms warm median (budget 500 ms). Not run
  with an update waiting, because that would plant one in the owner's
  real plugins folder; applying runs on discovery's background thread
  after the first frame either way.
- Tests: `updates.rs` units, host tests for start, later looks, AC3,
  Restart, disable and AC4, and the Plugins tab hint at 1050 and 700 px.
- Not clicked through in the running app yet.
