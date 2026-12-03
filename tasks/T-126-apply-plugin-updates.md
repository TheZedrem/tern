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
