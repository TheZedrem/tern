---
status: approved     # draft | approved | implemented
phase: 6
tasks: [T-126, T-127]
related: [spec 0001, spec 0011, spec 0016, spec 0024, threat model 0006, OQ-045 ✅, OQ-046 ✅]
---

# Spec: Plugin updates

Pins how an installed plugin gets a newer version: Tern downloads it by
itself, keeps it beside the plugins, and puts it in place only when the
plugin isn't running, at Tern's next start or when the user restarts the
plugin. It also pins the key a plugin remembers. The owner's design
(2026-12-02), on top of [spec 0024](0024-plugin-registries.md), which
owns registries, downloads and their checks.

## Problem & goal

A plugin swapped while it runs loses its state mid-task, and on Windows
its files are locked. A user who must open the browser to learn about
updates won't.

Done means: with a registry on, a newer version of an installed plugin
arrives without the user doing anything and is in use after the next
start of Tern, or at once after Restart on the Plugins tab. A running
plugin is never replaced under the user. A plugin whose registry changed
its signing key gets no update until the user agreed. A version that
turns out to be bad or forged can be pulled from the registry for three
days before any Tern installs it by itself.

## Scope

**In scope:**

- The automatic check and download, and the setting that turns it off
- The waiting period before a version is installed without a click
- Downloaded updates on disk, and the two moments they are applied
- The key a plugin remembers, and what happens when it changes
- What the Plugins tab and the browser say about a waiting update

**Out of scope:**

- Downloading and checking a zip: spec 0024, flow 4
- Going back to an older version, or pinning one: *Later*
- Update notes or a changelog: *Later*
- Updating Tern itself: never (spec 0011)

## Design

### Affected areas

- `src/plugins/updates.rs` [new]: the check's schedule and state file, which updates are waiting, applying them
- `src/plugins/install.rs`: an update is kept instead of swapped in
- `src/settings/pages/plugins.rs`, `plugin_browser.rs`: the hint, Restart, the key question
- config schema (`plugin_updates`, `plugins.<id>.key`), `src/default-config.yaml`

### Model

- **A waiting update** is a checked, unpacked version at
  `<plugins>/.updates/<id>/<version>/`. It got there through spec 0024,
  flow 4, steps 1 to 4, so its hash, signature and manifest are already
  checked. One per plugin: a higher version replaces a waiting lower one.
  Discovery never looks into `.updates` (spec 0024 ignores names starting
  with `.`). Not `<plugins>/docker-1.1`, as first sketched: `docker-2`
  is a valid plugin ID, and spec 0016 would list each such folder as a
  broken plugin.
- **Applied only when the plugin isn't running** [load-bearing]. A
  waiting update is put in place, by spec 0024's swap (flow 4, step 5),
  at exactly these moments:
  1. at Tern's start, in discovery, before any plugin gets its first
     event;
  2. when the user clicks Restart for that plugin on the Plugins tab;
  3. at once, when the plugin is disabled.

  Never when a plugin's process ends by itself between two events: to
  the user it is still running. After the swap spec 0016, flow 1 decides
  as for any changed folder: a `run` that differs isn't started and asks
  again, and a right or event the new version adds stays off.
- **`plugin_updates: automatic | manual`**, default `automatic`, on the
  Plugins tab and in the template.
  - `automatic`: Tern checks each registry that is on **and** has at
    least one installed plugin from it, once after start when the last
    check is over 24 h old, and every 24 h while it runs. For each such
    plugin whose offered version (spec 0024) is higher than the installed
    and the waiting one, it downloads that version to wait, once the
    version's waiting period is over.
  - `manual`: no check runs by itself. The browser shows **Update to
    x.y**, and the click downloads it to wait.

  Either way the browser's own fetch, when the user opens it, also
  counts as a check and downloads nothing by itself under `manual`.
- **The waiting period** [load-bearing]: the failsafe for a signing key
  that is lost or in the wrong hands (owner, 2026-12-03; instead of a
  root key, which every registry owner would have to run). A check
  notes when it first saw each offered higher version. The automatic
  check downloads a version only when that first sighting is at least
  72 h old on this machine's clock **and** the index still lists it. So
  a registry's owner has three days to pull a version, and a registry
  can't shorten them: the clock is the user's. A newer version starts
  its own 72 h. Fixed, no setting. A click on **Update to x.y** in the
  browser skips the wait, under `automatic` too; Install and Replace
  never wait. A waiting update whose version is gone from the index at
  a later check is deleted.
- **The check's state:** `<data_local_dir>/tern/plugin-updates.json`
  holds `last_check` and, per plugin, the offered version and when it
  was first seen (Unix seconds), written as spec 0011's state file is.
  A lost or unreadable file starts every wait again.
- **The remembered key** [load-bearing]. Installing or replacing a plugin
  writes `plugins.<id>.key`: the public key its zip was checked with. An
  update is downloaded and applied only if it checks under **that** key.
  If the registry's key is now another one (the user changed it, or a
  Tern release moved the official registry to its next key), updates of
  that plugin are **paused**: nothing is downloaded for it, one notice
  says so, and its entry on the Plugins tab reads "The registry <label>
  now signs with a different key. Updates are paused." with **Trust new
  key**, which shows both keys, writes the new one after a confirmation,
  and resumes updates. A plugin without a `registry` (copied in by hand)
  never updates.
- **A registry that is off or removed:** its plugins' waiting updates
  are deleted, not applied (spec 0024: no updates).
- **What the user sees.** On the Plugins tab, a plugin with a waiting
  update shows "Version x.y is downloaded. It is used after a restart of
  the plugin or of Tern." with **Restart**. In the browser its entry
  reads **Restart to update**; during a version's waiting period it
  reads **Update to x.y**, as under `manual`. After a start that applied updates, one
  notice names them ("Updated: Docker 1.5"); a plugin whose new `run`
  needs confirming is named in a second line.

### Module surface

- `plugins::updates`: `waiting(plugins_dir) -> Vec<Waiting>`, `prune(plugins_dir, wanted) -> Vec<Waiting>`, `apply(id, plugins_dir) -> Result<Option<Version>, String>` (blocking, off the UI thread; the caller made sure no process runs), `discard(plugins_dir, id)`, `due(now, state) -> bool`
- `Host::set_registries(sources)`: the registries that are on, so discovery keeps only their plugins' updates
- `plugins::install::stage(&Registry, id, &Offered, key, plugins_dir)`: spec 0024's steps 1 to 4 into `.updates`
- `Host::discover` calls `apply` for every waiting update before it lists; `Host` doesn't own the schedule

### Flows

1. **Start:** after the first frame, on discovery's background thread:
   clear up after a crash (spec 0024), delete waiting updates that are
   no longer wanted (lower than or equal to the installed version, of a
   removed plugin, of a registry that is off or gone, under a key other
   than the remembered one), apply the rest, then list the plugins. Only
   then are `start` events sent. A swap that fails leaves the installed
   version in place, keeps the update waiting and shows a notice.
2. **Check** (`automatic`, when due): fetch the indexes, note versions
   seen for the first time, delete waiting updates the index no longer
   lists, then download what is higher and past its waiting period, one
   zip at a time, on a background thread. Offline, a
   timeout or a registry's error fails silently and is tried again in
   24 h (as spec 0011, flow 5). A zip that fails its hash, signature or
   unpacking shows one notice per version and is not tried again until
   the index offers another version. `last_check` is saved whatever the
   result.
3. **Restart on the Plugins tab:** stop the plugin (spec 0016: EOF, 2 s,
   kill), apply its waiting update, `Host::discover`. If it was running
   or has `start` ticked it starts again; otherwise its next event
   starts it.
4. **Switching to `manual`** stops the schedule at the next config
   reload and deletes nothing: an update already waiting is still
   applied.
5. **Remove** (spec 0024, flow 5) also deletes the plugin's waiting
   update.

### Startup impact

Nothing before the first frame. `plugin_updates` and `plugins.<id>.key`
are parsed with the config already read at boot; reading `.updates`, the
swaps, the state file and every request happen after the first frame on
background threads. Applying an update delays that plugin's first event
by the time of two folder renames. T-126 reports `--bench-startup 10`
with an update waiting against none.

### Platform notes

- Windows 11: a swap at start finds no plugin process, so nothing is
  locked by Tern; a virus scanner may still hold a fresh file, hence
  spec 0024's 2 s of retries. Restart must wait for the old process to
  be gone before the swap.
- Linux: the same code path; no locks to wait for.
- A second Tern window is the same process. A second Tern process may
  run the plugin while this one starts: a swap that fails for it is the
  failure of flow 1, and the update waits for the next start.
- macOS: compiles; same code path as Linux.

### Security & privacy

- **Stored:** `plugin_updates` and `plugins.<id>.key` (a public key) in
  `config.yaml`; `last_check` and each plugin's offered version with
  its first sighting in `plugin-updates.json`; waiting updates
  under `<plugins>/.updates/`.
- **Sent:** under `automatic`, the user's IP address and `tern/<version>`
  go once a day to each registry that is on and has a plugin installed,
  and with each zip, which plugin is updated. Consent: the question that
  turns the official registry on, and the confirmation that adds any
  other, both say that Tern checks it daily for updates (spec 0024,
  flows 2 and 6); withdrawn by `manual`, or by switching the registry
  off. Never before the first frame (ground rule 1).
- **Trust boundaries:** spec 0024's registry ↔ Tern. New here: code
  from a registry can start **without a click**. With `automatic`, a
  version that checks under the plugin's remembered key and keeps its
  `run` runs after the next start, 72 h or more after Tern first saw
  it. That is the owner's design; it rests on the signature, on the
  remembered key, on updates coming only from the registry the plugin
  was installed from, and on the waiting period (threat model 0006,
  TM-reg-21 and -22). The waiting period helps only while the registry's
  owner can still change the site; a lost key still needs the user's
  Trust new key, and for the official registry a Tern release.

## Acceptance criteria

1. With `demo` 1.0 installed from registry A, enabled and running, `plugin_updates` unset and A offering 1.1: the check that first sees 1.1 downloads nothing, and neither does one 71 h later. The first check 72 h or more after the first sighting does: `<plugins>/.updates/demo/1.1/` exists, `demo`'s process is the same PID and still 1.0, and the Plugins tab says 1.1 is downloaded, with Restart. No click was needed. A click on "Update to 1.1" in the browser during the wait downloads it at once.
2. Restart on that entry stops the old process and the new one is 1.1; the `.updates/demo` folder is gone. The same after quitting and starting Tern instead: 1.1 runs, no 1.0 process was ever started in that launch, and one notice names the update (Linux and Windows).
3. A plugin whose process exited by itself with status 0 while 1.1 waits gets its next event as 1.0: the update isn't applied between events.
4. If 1.1's `run` differs from the confirmed one, it is applied at start but not started, and the Plugins tab asks for the confirmation again; a right 1.1 adds is off.
5. With `plugin_updates: manual`, a session without opening the browser sends no request. In the browser the entry reads "Update to 1.1"; the click downloads it to wait and the entry reads "Restart to update".
6. With `demo` installed under key K1 and registry A's key now K2 (A's index signed with K2): nothing is downloaded for `demo`, one notice says updates are paused, and its entry offers Trust new key. After that confirmation `plugins.demo.key` is K2 and the next check after 1.1's waiting period downloads it.
7. No request is sent before the first-frame mark, none to a registry that is off, and none to a registry without an installed plugin, across a session of 25 h with `automatic`. Launches less than 24 h after a check send none either.
8. A waiting update whose registry was switched off or removed, or that is not higher than the installed version, is deleted at the next start and not applied. Remove deletes a plugin's waiting update with it.
9. A 1.1 that leaves the index within its 72 h is never downloaded, and one already waiting is deleted by the next check after it left. A 1.1 zip with a bad signature, downloaded by the automatic check after its wait, shows one notice, leaves no folder under `.updates`, and is not downloaded again on the next check while the index is unchanged.
10. `--bench-startup 10` with one update waiting is within noise of a run with none.

## Open questions

- None. Answered by the owner on 2026-12-03: OQ-046 (all choices as written, `automatic` as the default, and the risk of updates no one clicked accepted, limited by the 72 h waiting period).
