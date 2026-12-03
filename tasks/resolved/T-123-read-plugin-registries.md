---
status: next
blocked-by: []
---
# T-123: Registries in the config, and reading an index

`plugin_registries` (`official: on | off`, and `others` with a URL, a public key and `enabled` each) in the config, with its
template lines in `src/default-config.yaml`, and `src/plugins/registry.rs`:
the official registry's URL and public key, the rules for a registry URL and key, fetching `index.yaml` with the HTTP client
shared with the update check, reading it under spec 0024's limits, and
picking each plugin's offered version for this OS and API. No UI yet
beyond what the settings rule asks for. Area: src.

Spec: ../spec/0024-plugin-registries.md

**Done (2026-12-03):** `src/config/registries.rs`, `src/plugins/registry.rs`
and `src/http.rs`, the client now shared with the release check. Tested
against spec 0024 by a separate agent; no request is made in tests.
