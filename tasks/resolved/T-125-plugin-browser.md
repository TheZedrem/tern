---
status: next
blocked-by: [T-124]
---
# T-125: The plugin browser on the Plugins tab

**Get new** on the Plugins tab and `plugins.browse` in the palette open a
browser that lists the plugins of the user's registries with a filter,
and Install, Update and Replace per entry. The first open asks
whether to enable the official registry, saying that it is hosted on
GitHub and what is sent. A **+** in the corner lists the registries, switches each on or off and
adds one, with its URL and public key, or removes one (spec 0024, flows 1 to 3 and 6). README's Plugins
section and roadmap say what now exists. Area: src.

Spec: ../spec/0024-plugin-registries.md

**Done (2026-12-03):** `src/settings/pages/plugin_browser.rs` with
`cards.rs` and `registries.rs`, and the `plugins.browse` command. Not yet
clicked through in the running app against the live registry: that is
the owner's check before spec 0024 is set to implemented.
