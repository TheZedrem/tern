---
status: now
blocked-by: []
---
# T-129: Kubernetes plugin: pods in the sidebar, with shell, logs, describe and YAML

A plugin in the official registry (`TheZedrem/tern-plugins`,
`plugins/kubernetes/`) that lists the pods of one context and namespace
of this machine's kubeconfig and opens a shell, the logs, `describe`
or the YAML of a pod in a terminal split. Context and namespace are
chosen in the panel and always passed explicitly; the plugin changes
neither the kubeconfig nor the cluster. A Python script run by `uv` with
its requirements inline; its tests live in the registry repository
and run in its `check` job. Tern's own code doesn't change: `README.md`
and architecture §Roadmap name the plugin. Area: meta.

Spec: https://github.com/TheZedrem/tern-plugins/blob/main/spec/kubernetes.md

**Published (2026-12-03):** `plugins/kubernetes/` (version 1.0),
`tests/test_kubernetes.py` and the test step of the `check` job are on
`tern-plugins` `main` (1f5b29e). Checked: 39 tests against the spec's
criteria with a fake cluster and a fake API server, a run over stdio
through `uv`, `tools/registry.py check`, and the owner's run in the app
on Windows 11 against a real cluster. Still open, which keeps this task
open: the same check in the running app on Linux (Wayland).
