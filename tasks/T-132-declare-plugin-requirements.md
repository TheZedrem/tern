---
status: next
blocked-by: []
---
# T-132: Declare what the official plugins need, and carry it in the index

In `TheZedrem/tern-plugins`: `tools/registry.py` copies each version's
`requires` from its `plugin.yaml` into `index.yaml`, and the README
documents the key. The Docker plugin declares `docker` (1.5), the
Kubernetes plugin `kubectl` (1.1); each bump also replaces the old
"spec 0019" / "spec 0026" mentions with `spec/<id>.md`.

Docker 1.5 also moves to `uv`, as every official plugin runs through it
for now (owner, 2026-12-03): `run: [uv, run, --script, main.py]` with an
inline header naming Python and no packages, and its README says it
needs `uv` instead of a system Python. A changed `run` isn't started
until the user confirms it again on the Plugins tab (spec 0016), so an
automatic update to 1.5 waits for that click; the README notes it. The man pages
plugin declares its own when T-130 builds it. Older Terns ignore the key,
so this can ship before T-131. Area: meta.

Spec: ../spec/0028-plugin-requirements.md
