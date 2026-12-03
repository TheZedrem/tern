---
status: next
blocked-by: [T-125, T-126]
---
# T-127: Check registries for plugin updates automatically

`plugin_updates: automatic | manual` (default `automatic`), on the Plugins
tab and in `src/default-config.yaml`. With `automatic`, Tern checks each
registry that is on and has a plugin installed from it, after the first
frame when the last check is over 24 h old and daily while it runs, and
downloads newer versions to wait, each only 72 h after it was first
seen and while the index still lists it; a waiting update that left the
index is deleted. A changed registry key pauses a
plugin's updates, says so in a notice, and the Plugins tab offers Trust
new key. After a start that applied updates, one notice names them.
README says that plugins update by themselves and how to turn it off.
Area: src.

Spec: ../spec/0025-plugin-updates.md
