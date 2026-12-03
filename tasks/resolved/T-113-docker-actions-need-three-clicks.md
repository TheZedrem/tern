---
status: now
blocked-by: []
type: bug
---
# T-113: Docker actions ask to confirm the same command twice

Following a container's logs in the Docker plugin (1.3, Tern 0.11.0,
Windows 11) takes three clicks: **Follow logs** on the container, then
the button beside the command the sidebar now shows, then **Allow** on
the bar on the terminal pane. The last two both confirm the same
command. Expected: one confirmation, so two clicks.

Owner's decision (2026-11-26): both ways are allowed, and the plugin
chooses which one an action uses:

- no preview in the sidebar: the first click leads straight to the bar
  on the pane; or
- the preview's button is the confirmation, with no bar, as spec 0020
  already does for Shell.

Either way Tern draws the one confirmation and shows the command there
in full; a plugin can never choose neither. Then the Docker plugin
picks one per action (Follow logs, Inspect full JSON, Edit Compose), so
none of them confirms twice.

Spec 0016 and plugin spec docker ask for both steps today ("Selecting an action
shows its command before confirmation"), so this needs an amendment to
them before the fix, with the `write-spec` skill, and a look at threat
model 0005 (TM-plug-03, -23) — src, plugins/docker, meta.
Spec: https://github.com/TheZedrem/tern-plugins/blob/main/spec/docker.md
