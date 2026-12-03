---
status: next
blocked-by: []
---
# T-130: Man pages plugin: search manual pages in the sidebar and open one in a split

A plugin in the official registry (`TheZedrem/tern-plugins`,
`plugins/man/`) with a search field over this machine's `apropos`
(on Windows, the default WSL distribution's) that opens a chosen page as
`man <section> <name>` in a terminal split. A Python script run by `uv`,
standard library only; its tests live in the registry repository and run
in its `check` job. Tern's own code doesn't change: `README.md` and
architecture §Roadmap name the plugin. Area: meta.

Waits for the owner to approve plugin spec man and answer OQ-048.

Spec: https://github.com/TheZedrem/tern-plugins/blob/main/spec/man.md
