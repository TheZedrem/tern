---
status: next
blocked-by: []
---
# T-131: Show the programs a plugin needs, and which are missing

Read `requires` from a plugin's manifest and from a registry index
version, and show "Needs: …" on the Plugins tab, in the enable
confirmation and in the plugin browser, marking each program that isn't
on this machine's `PATH`. Informational only. Area: src.

Spec: ../spec/0028-plugin-requirements.md
