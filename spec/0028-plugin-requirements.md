---
status: approved       # draft | approved | implemented
phase: 6
tasks: [T-131, T-132]
related: [spec 0016, spec 0024, threat model 0005, threat model 0006, OQ-049]
---

# Spec: Programs a plugin needs

Amends spec 0016 (manifest, Plugins tab) and spec 0024 (index, plugin
browser): a plugin names the external programs it relies on (`docker`,
`kubectl`, `python3`, `uv`, …), and Tern shows them, marking the ones it
can't find, before install and before enable. The choices made on the
owner's behalf are in OQ-049.

## Problem & goal

A plugin is a program that runs other programs. Today the user learns
that the Kubernetes plugin needs `uv` only from a failed-spawn notice
after enabling it, and that it needs `kubectl` only when a split reports
it missing.

Done means: the plugin browser and the Plugins tab list what each plugin
needs, and say which of those aren't on this machine's `PATH`, before
the user installs or enables it.

## Scope

**In scope:**

- A `requires` key in `plugin.yaml`, per OS like `run`
- The list on the Plugins tab, in the enable confirmation and in the plugin browser, with "not found" marks
- `requires` in the registry index, copied from the manifest by the official registry's tooling
- Declaring it in the official plugins (Docker, Kubernetes; man pages when it is built)

**Out of scope:**

- Versions (`python3 >= 3.11`): *Later*, if a plugin needs it
- Installing a missing program, or links to where to get one: never; a plugin's README says how
- Blocking install or enable when something is missing: never; it informs only
- Programs inside WSL or on an SSH host: never checked; Tern checks this machine's `PATH` only

## Design

### Affected areas

- `src/plugins/manifest.rs`, `src/plugins/registry.rs`, the Plugins tab and plugin browser in `src/settings/pages/`
- `TheZedrem/tern-plugins`: `tools/registry.py` (index), the plugins' `plugin.yaml`, `README.md`

### Model

- **The manifest names program names.** `requires` is a list, or a map
  of `windows`/`linux`/`macos` to lists, exactly as `run` may be:

  ```yaml
  requires:
    windows: [python, docker]
    linux: [python3, docker]
    macos: [python3, docker]
  ```

  An entry is a bare program name: 1–64 of `A-Z a-z 0-9 . _ -`, not
  starting with `-` or `.`. Others are left out with a line in the
  plugin's log, and the manifest stays usable. At most 16 entries.
- **`run`'s program counts too.** When `run`'s first entry is a bare
  name (not `./…`, not absolute), it is listed first without being
  repeated in `requires`, so an interpreter is never forgotten.
- **"Not found" is this machine's `PATH` [load-bearing].** Each name is
  looked up as `run` is (spec 0016: `PATH` only, never the working
  directory; on Windows with `PATHEXT`). It is a stat per directory, no
  process is started, and it runs on a background thread each time the
  Plugins tab or the browser is shown. A name that is found isn't run or
  version-checked.
- **Informational only [load-bearing].** A missing program never stops
  Install, Update or Enable; the mark tells the user what will fail.
- **The index carries it per version.** Each version in `index.yaml` may
  have `requires`, in the manifest's form, so a version can change what
  it needs. The browser shows the offered version's list for this OS. It
  is unsigned index text like `description` (TM-reg-12), shown by the
  untrusted-text rules, and Tern trusts the installed manifest's list
  over it.

### Flows

1. **Plugin browser:** each entry shows "Needs: python3, docker", with
   a missing one marked "not found". No `requires` in the index for that
   version: no line.
2. **Plugins tab:** each plugin's entry shows the same line from its
   manifest; the enable confirmation repeats it above the trusted-source
   warning.
3. **The user installs the missing program and comes back:** showing
   the tab or the browser again checks again. No watcher.
4. **A manifest without `requires`, or an older Tern:** nothing shown /
   the key is ignored, as unknown manifest and index keys are today.

### Startup impact

Nothing. Manifests are read after the first frame (spec 0016), and the
`PATH` check runs only when the Plugins tab or the browser is shown.

### Platform notes

- Windows 11: the lookup tries `PATHEXT`'s extensions, so `docker` finds
  `docker.exe`. The Store's `python.exe` alias in `WindowsApps` is not a
  Python; it is found like any program, so the mark can't catch a
  missing Python there (OQ-049 (4)).
- Linux: a found file without its execute bit counts as not found.

### Security & privacy

- **Stored:** nothing new.
- **Network:** none; the index is fetched as before.
- **Trust boundaries:** spec 0016's and spec 0024's, unchanged. Names
  from a manifest or index are shown as text and looked up as file
  names only; nothing is run, and a name can't carry a path.

## Acceptance criteria

1. A manifest with `run: [python3, -I, main.py]` and `requires: [docker]` shows "Needs: python3, docker" on the Plugins tab and in the enable confirmation.
2. With `kubectl` not on `PATH`, the Kubernetes plugin's entry marks `kubectl` "not found" and `uv` not; putting `kubectl` on `PATH` and showing the tab again clears the mark without restarting Tern.
3. On Windows 11, `requires: {windows: [docker], linux: [podman]}` shows `docker` only, and finds `docker.exe` through `PATHEXT`.
4. A plugin with every program missing still installs and enables; only its spawn fails, with spec 0016's notice.
5. The plugin browser shows an offered version's `requires` from the index before the plugin is installed; a version without it shows no line.
6. Entries `../bin/x`, `/usr/bin/docker`, `-rf` and a name with ESC are left out with a log line, and the rest of the list is shown.
7. Opening the Plugins tab starts no process, and launching Tern does no `PATH` lookup before the tab or the browser is shown.
8. The official registry's `index.yaml` carries each version's `requires` as written in its `plugin.yaml`, and a Tern build without this spec still reads that index and those manifests.

## Open questions

None. The owner approved this spec and OQ-049 as written on 2026-12-03.
