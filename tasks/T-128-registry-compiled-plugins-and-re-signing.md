---
status: later
blocked-by: [T-122]
---
# T-128: Registry pipeline: compiled plugins, and signing again after a key change

Two things T-122's pipeline in `TheZedrem/tern-plugins` doesn't do,
left out until one is needed. Area: meta.

- A plugin that must be compiled: build it on Linux and Windows runners
  and put both results into its one zip. Today the workflow zips a
  plugin's folder as it is in git, which is enough for script plugins.
- After the signing key changed (lost or leaked, threat model 0006,
  TM-reg-19): every published version needs a signature under the new
  key, or the site no longer builds. Today a release's signature is
  written once and never replaced.

Spec: ../spec/0024-plugin-registries.md
