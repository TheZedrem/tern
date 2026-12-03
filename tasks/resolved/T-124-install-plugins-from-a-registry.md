---
status: next
blocked-by: [T-123]
---
# T-124: Install, replace and remove a plugin

`src/plugins/install.rs`: download a version's zip, check its size,
SHA-256 and signature, unpack it safely beside the plugins, check its manifest against
the index, swap it in for the old folder with the plugin stopped, record
`plugins.<id>.registry` and `plugins.<id>.key`, and remove a plugin's folder from the Plugins tab, where a plugin also says which registry it came from and whether that registry is off or was removed; discovery skips
folders starting with `.`. Checked on Windows too, where a running
plugin's files are locked (spec 0024, flows 4 and 5). Hash and
signature are checked with `ring` (OQ-045). An update is not swapped in
here: it is kept for T-126. Area: src.

Spec: ../spec/0024-plugin-registries.md

**Done (2026-12-03):** `src/plugins/install.rs`, `Host::halt`, discovery
skipping `.` folders, Remove and the "From …" line on the Plugins tab
(`src/settings/pages/plugin_origin.rs`). A replaced plugin is disabled
until enabled again (spec 0024 amended). Windows locking is handled by
the 2 s retries but wasn't exercised against a running plugin.
