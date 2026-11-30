---
status: now
blocked-by: []
type: bug
---
# T-114: The Plugins tab must notice a swapped plugin

After replacing a plugin's folder with a newer copy (Docker 1.3 by 1.4,
Tern 0.11.0, Windows 11), the Plugins tab keeps showing the old version
until Tern is restarted: plugin folders are read once, at launch. The
owner's rule (2026-11-30): the tab must notice the swap and show the
new version.

Build spec 0016's "Looking again" (flow 1) and criterion 11: read the
folders again when the Plugins tab is shown and when the window gets the
focus back with the tab showing; leave unchanged plugins and their
processes alone; stop and restart a changed one under the existing
rules for a changed `run` and new rights; drop a removed one. Today
`Host::found` replaces every plugin, so it can't be called twice as it
is. Then the Docker README's "Restart Tern to discover it" goes.

The owner approved that amendment on 2026-11-30 — src, meta.
Spec: ../spec/0016-plugin-system.md
