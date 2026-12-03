---
status: approved     # draft | approved | implemented
phase: 6
tasks: [T-121, T-122, T-123, T-124, T-125]
related: [spec 0009, spec 0011, spec 0016, threat model 0005, spec 0025, threat model 0006, OQ-031 ✅, OQ-043 ✅, OQ-044 ✅, OQ-045 ✅]
---

# Spec: Plugin registries and the plugin browser

Pins what a plugin registry is (a static site with an `index.yaml` and one
zip per plugin version), how Tern lists, installs, updates and removes
plugins from registries, and when it may contact one. It is the owner's
design (2026-12-02) and starts Phase 6. Installing only puts a folder in
place: finding, enabling and running a plugin stay
[spec 0016](0016-plugin-system.md)'s.

## Problem & goal

Installing a plugin today means copying a folder by hand, and nothing
tells the user that a plugin exists or has a newer version.

Done means: **Get new** on the Plugins tab opens a browser that lists the
plugins of the user's registries; one click downloads a plugin into the
plugins folder, where it shows up disabled; a newer version is one click
too. Tern contacts no registry before the user opened the browser and
agreed to that registry.

## Scope

**In scope:**

- The registry format: `index.yaml` and where the zips are
- Registries in `config.yaml`: the official one, asked about once, and any the user adds
- The plugin browser on the Plugins tab: list, filter, Install, Update, and the registries behind **+**, each with an on/off switch
- On the Plugins tab: Remove, and which registry an installed plugin came from
- Download, check and unpack of a plugin's zip
- A signature on every version, checked against the registry's public key: built in for the official registry, imported with any other
- The official registry's repository and its pipeline (T-122), as far as it produces that format

**Out of scope:**

- Automatic updates, and when a downloaded update takes effect: [spec 0025](0025-plugin-updates.md). An update is never swapped in while its plugin runs
- A registry without a key, or a version without a signature: never
- A signature over the index's own text (names, descriptions): *Later*; a changed description can mislead, but only signed code installs
- Registries behind a login: *Later*, with the secret in the keychain
- Picking an older version, ratings, screenshots, plugin pages: *Later*
- Showing a plugin's rights before it is downloaded: never here; enabling shows the real manifest (spec 0016)
- Enabling a plugin from the browser: never. Enabling stays the Plugins tab's confirmation
- Theme plugins and file-browser targets: their own Phase 5 specs

## Design

### Affected areas

- `src/plugins/registry.rs` [new]: registry URLs, fetching and reading an index, versions
- `src/plugins/install.rs` [new]: download, hash, signature, unpack, swap, remove
- `src/settings/pages/plugin_browser.rs` [new]: the browser and the registries list; `pages/plugins.rs` gets the **Get new** button, Remove and the "From …" line
- `src/update.rs`: its HTTP client moves to a small shared module both use
- config schema (`plugin_registries:`), `src/default-config.yaml`, `commands/` (`plugins.browse`)

### Model

- **A registry is a base URL** [load-bearing]: `https` only, with these
  two kinds of files under it and nothing else that Tern reads:

  ```
  <base>/index.yaml
  <base>/plugins/<id>/<version>.zip
  ```

  The zip's URL is built from the plugin's ID and version; the index
  never carries a URL or a path, so nothing in it can point Tern
  elsewhere. A redirect is followed only to the same host over `https`;
  any other fails and names the host it pointed to (TM-reg-03).
- **A registry URL** is ASCII only, with no user part, query or
  fragment, so no look-alike host and no token ends up in the config
  (TM-reg-02, -14). One ending in `/index.yaml` has that cut off;
  anything else is taken as the base.
- **The index** (sketch; code owns the schema):

  ```yaml
  registry: 1
  name: Tern plugins
  plugins:
    - id: docker
      name: Docker
      description: Containers and Compose projects in the sidebar
      author: TheZedrem
      versions:
        - version: "1.4"
          api: 1
          os: [linux, windows]        # missing: every OS
          sha256: 9f2c…               # 64 hex characters
          size: 18231
          signature: 5d0e…            # 128 hex characters
  ```

  An unknown `registry` number makes the whole registry unusable, with
  the reason. An index over 1 MiB is not parsed. IDs follow spec 0016's
  rule; a version is one to three numbers joined by dots and is compared
  number by number; an entry that breaks either rule is left out, and so
  is a version whose `sha256`, `size` or `signature` is missing or
  malformed, a version listed twice, and a plugin whose ID is listed
  twice (TM-reg-12). Every
  text is shown by spec 0016's untrusted-text rules, capped at 64
  characters (description: 200). The official registry takes
  `description` and `author` from keys of those names in a plugin's
  `plugin.yaml`, which Tern itself doesn't read.
- **Signatures** [load-bearing] (owner, 2026-12-02). Every registry has
  an Ed25519 key pair. A version's `signature` signs the ASCII line
  `tern-plugin-v1 <id> <version> <sha256>` (single spaces, the hash in
  lowercase hex, no line break at the end), so it covers the zip's
  contents and can't be moved to another plugin or version. Tern checks
  it with the registry's public key before unpacking, and a zip that
  fails is never unpacked. The official registry's public key is
  compiled into Tern; a key change ships with a release. Any other
  registry's public key (64 hex characters) is given by the user when
  they add it, from wherever the registry's owner publishes it. Tern
  never fetches a key from the registry itself: a key that arrives with
  the data it should check proves nothing. An index is not signed as a
  whole (Out of scope).
- **The offered version** of a plugin is its highest one whose `api` Tern
  speaks and whose `os` includes this OS. A plugin with none is listed
  greyed out with the reason ("needs a newer Tern", "not for Windows").
- **A zip** holds the plugin's folder contents, `plugin.yaml` at its
  top level. One zip serves every OS; `run` per OS is the manifest's
  (spec 0016). A published version never changes: a fix is a new version.
- **Registries in the config:**

  ```yaml
  plugin_registries:
    official: on                    # on | off; missing: not asked yet
    others:
      - url: https://example.org/tern-plugins
        key: 3b6a…                  # its public key, 64 hex characters
        enabled: false              # missing: true
  ```

  The official registry's URL is
  `https://thezedrem.github.io/tern-plugins/`, built in and not in
  `others`. `official` has no default and no `ask` value, as spec 0011's
  `update_check`; the template has it commented out. Adding a registry is
  the user's agreement to contact it. An entry in `others` without a
  valid `key` is listed as unusable with the reason and never contacted.
- **A registry that is off** [load-bearing] (owner, 2026-12-02), the
  official one or an added one with `enabled: false`, is never contacted:
  its plugins aren't in the browser and get no updates. It stays in the
  registries list, where it is switched on again. Its installed plugins
  stay installed and keep running.
- **Installed plugins name their registry.** On the Plugins tab, a
  plugin with a `registry` shows "From <label>". When that registry is
  off it reads "From <label>, which is off: no updates"; when it is no
  longer in the config, "From <URL>, which was removed: no updates".
  Switching the registry on, or adding the URL again, clears the mark.
- **Where a plugin came from** [load-bearing]: installing writes
  `plugins.<id>.registry: <base URL>` and `plugins.<id>.key`, the public
  key its zip was checked with (spec 0025 holds updates to that key). **Update** is offered only from
  that registry. The same ID in another registry is a different plugin
  that happens to share the folder name: it is listed under its own
  registry with **Replace**, which asks first and names both registries.
  A plugin copied in by hand has no `registry`, so every registry's entry
  for its ID offers Replace. A replaced plugin is disabled until the user
  enables it again, as a newly installed one is: it may be another
  program under the same name (TM-reg-06). Without this, a registry the user added
  could push its code into an enabled plugin of the official one.
- **Naming registries:** only the built-in URL is labelled "Official". A
  registry the user added is labelled by its host and path, taken from
  the config; its index's `name` shows after that label in a weaker
  style, never alone (TM-reg-01).
- **Network** [load-bearing]: besides spec 0025's daily check for
  updates, Tern contacts a registry in three cases only: the browser opens or its Refresh is clicked (the index of each
  registry that is on), and Install, Update or Replace is clicked (that
  one zip). Requests carry `User-Agent: tern/<version>` and nothing else: no cookie
  and no conditional header. The
  index is kept in memory while the settings screen is open, never on
  disk.

### Module surface

- `plugins::registry`: `Registry { base, keys, official }`, `Registry::fetch() -> Result<Index, String>` (blocking, on a background thread), `Listed::offered(os, api)`; `Version` is a type, not a string
- `plugins::install`: `stage(&Registry, id, &Offered, plugins_dir, Target, &Transfer)` (steps 1 to 4), `swap(id, plugins_dir)` (step 5's moves) and `remove(id, plugins_dir)`, all blocking and off the UI thread. They touch the plugins folder only. Between `stage` and `swap` the caller ends the plugin's process with `Host::halt`, and calls `Host::discover` after
- The browser view owns its list and its in-flight requests. `SettingsView` shows it and holds none of its state (AGENTS.md, hazard 9)

### Flows

1. **Open:** **Get new**, or `plugins.browse` from the palette (bindable,
   no default key), shows the browser in place of the plugin list, with
   Back. With `official` missing, it asks first (flow 2). Then each
   registry's index is fetched in parallel; the list fills per registry
   as it arrives. A registry that fails (offline, timeout of 10 s,
   non-200, too large, unreadable) shows one line with the reason and a
   Retry in its place; the others still list.
2. **The question:** "Tern's plugin registry is hosted on GitHub Pages.
   Loading it sends your IP address and Tern's version to GitHub, and
   Tern then checks it once a day for updates to the plugins you
   installed from it. Enable it?" with **Enable** and **Not now**. Enable writes `official: on` and
   fetches; Not now writes `official: off`. Closing it without a choice
   writes nothing, so the next open asks again. While `off`, the browser
   shows a line "The official registry is off" with Enable, which writes
   `on` without asking twice.
3. **The list:** one entry per plugin and registry: name, description,
   author, offered version, the registry's label, and one button:
   **Install**; **Update to x.y** when the installed plugin came from
   this registry and its manifest's version is lower, or **Restart to
   update** once that version is downloaded (spec 0025); **Installed**
   (not clickable) when it is the same or higher; **Replace** as above. A
   field filters by name and description as the user types.
4. **Install and Replace** [load-bearing], in this order, each failure
   ending the flow with a notice and leaving the plugins folder as it
   was. **Update** runs steps 1 to 4 only, into
   `<plugins>/.updates/<id>/<version>/`, and spec 0025 applies it when
   the plugin isn't running:
   1. Download `<base>/plugins/<id>/<version>.zip`, at most the index's
      `size`, itself at most 64 MiB, into a file beside the plugins;
      progress and Cancel show on the entry.
   2. Its SHA-256 must equal the index's, and the version's signature
      must be valid under the registry's key.
   3. Unpack into `<plugins>/.<id>.new/`: at most 2,000 entries and
      256 MiB, counted as written, whatever the zip's headers say. One
      rule for entry names on every OS (TM-reg-07): a name is split at
      `/` and `\`; each part is non-empty, not `.` or `..`, has no `:`
      and no control character, doesn't end in a dot or a space, and
      isn't a Windows device name (`NUL`, `CON.txt`); an entry is a plain
      file or a folder, never a link; two names equal ignoring case
      refuse the zip, as any one bad entry does. Files are created new,
      never over an existing one. On Linux a file is `0644`, or `0755`
      if the zip marks it executable, and a folder `0755`; no other mode
      bit is taken. Nothing from a zip is ever run while installing.
   4. Its `plugin.yaml` must pass spec 0016's checks, with `id` and
      `version` equal to the index's.
   5. Stop the plugin's process if one runs (spec 0016: EOF, 2 s, kill),
      move the old folder to `.<id>.old`, move the new one to `<id>`,
      delete the old one, write `plugins.<id>.registry` and
      `plugins.<id>.key`.
   6. `Host::discover`. From there spec 0016, flow 1 decides: a new
      plugin is listed disabled; an updated one keeps its enabled state
      and starts again unless its `run` changed, and a right or event the
      new version adds stays off.

   Discovery ignores folders whose name starts with `.`. Before any
   install, and whenever the Plugins tab looks at the folders again, a
   crashed swap is cleared up: a `.<id>.old` without `<id>` beside it is
   moved back; with `<id>` beside it, it is deleted, and so is any
   `.<id>.new` and any leftover download (TM-reg-11). Each install,
   update, replace and remove ends with a notice saying what it did.
5. **Remove:** on a plugin's entry on the Plugins tab, for any installed
   plugin, also one copied in by hand or from a registry that is off or
   gone. Behind a confirmation that names the plugin: stop its process,
   delete its folder, `Host::discover`. `plugins.<id>` stays in
   `config.yaml` (spec 0016, "gone").
6. **Registries (+):** a list in the browser's corner: every registry
   with an on/off switch and its public key, each added one with Remove
   too, and two fields to add one: its URL and its public key. Switching
   one off takes its plugins out of the list at once and sends nothing;
   switching it on fetches its index. Add refuses a URL that isn't
   `https`, breaks the URL rules or is already listed, and a key that
   isn't 64 hex characters. It shows the host on a line of its own and
   says before it saves: "Tern will contact <host> each time you open this page, and once a day
   for updates to the plugins you install from it. Its
   plugins are programs: add only a registry you trust." Removing or
   switching off a registry touches no installed plugin.

### Startup impact

Nothing. `plugin_registries` is parsed with the config already read at
boot. No request, thread or file read happens before the browser is
opened; discovery's extra check for a leading `.` is after the first
frame like the rest of it.

### Platform notes

- Windows 11: a running plugin's program file is locked, so step 5 stops
  the process before the move, and the move is retried for up to 2 s
  while a virus scanner still holds a file. A rename over an existing
  folder fails there, which is why the old folder moves away first.
- Linux: the unpacked program needs its execute bit from the zip; the
  registry's pipeline must set it (T-122).
- TLS and proxies as spec 0011: the OS certificate store, `HTTPS_PROXY`.
- macOS: compiles; same code path as Linux.

### Security & privacy

- **Stored:** `plugin_registries` and `plugins.<id>.registry` in
  `config.yaml`; plugin folders in `<data_local_dir>/tern/plugins/`.
  Indexes and downloads in progress live in memory. Nothing else.
- **Sent:** the user's IP address and `tern/<version>` to each enabled
  registry's host, GitHub (Microsoft, US) for the official one, only on
  the three occasions under Network. Consent: flow 2's question for the
  official registry, adding the URL for any other; withdrawn by switching
  the registry off or removing it. No list of installed plugins, no ID and no OS is sent
  (ground rules 1 and 2).
- **Trust boundaries:** a new one, registry ↔ Tern. The index and every
  zip are untrusted input: capped, shown as plain text, never a source of
  URLs or paths. The signature means a zip installs only if the holder
  of the registry's private key signed it: someone who only controls the
  site, the connection or a lapsed address can't get code installed.
  It does **not** protect against the key's holder: a registry that is
  hostile, or whose signing key or pipeline is taken over. That risk is
  spec 0016's "trusted sources only": a registry is a source the user
  chose to trust, Tern says so, and nothing a registry delivers runs
  before the user enabled it on the Plugins tab. The exception is an
  update of an already enabled plugin, which runs after the next start
  or restart (spec 0025); it comes only from the registry the plugin was
  installed from, under the key the plugin remembers.
- **Keys:** public keys only, in Tern's binary and in `config.yaml`;
  they are no secrets. Tern never holds a private key.
- STRIDE model: [threat model 0006](threat-model/0006-plugin-registries.md).
  Its mitigations are in this spec; the owner accepted its residual
  risks in OQ-045.

## Acceptance criteria

1. With `plugin_registries.official` missing, a session in which the browser is never opened makes no network connection. Opening it shows the question before any request; Enable writes `official: on` and lists the registry's plugins; Not now writes `off` and no request is sent. Closing the question writes nothing and the next open asks again.
2. Install on a plugin puts its folder into the plugins folder and the Plugins tab lists it as disabled; its program has not run. `plugins.<id>.registry` holds the registry's base URL and `plugins.<id>.key` the public key the zip was checked with.
3. A zip whose SHA-256 differs from the index's, one whose signature was made with another key or for another ID or version, one larger than its `size`, one with an entry `../x`, `a\..\x`, `NUL`, an absolute path, a link or two names differing only in case, one without `plugin.yaml`, and one whose manifest `id` or `version` differs from the index: each shows a notice, and the plugins folder holds exactly what it held before, including a previously installed version of that plugin.
4. With `demo` 1.0 installed from registry A, enabled and running, and A now offering 1.1 with the same `run`: under `plugin_updates: manual` the entry reads "Update to 1.1"; the click downloads 1.1 to `.updates/demo/1.1/`, the entry reads "Restart to update", and `demo`'s process is still the same PID running 1.0 (Linux and Windows). When it takes effect is spec 0025's.
5. Registry B, added by the user, offers `demo` 9.0 while `demo` came from A: B's entry reads Replace, never Update, and asks with both registries named before anything is downloaded.
6. An index with `registry: 2`, one over 1 MiB, and a registry that times out each show one line with the reason in that registry's place, while a second, working registry still lists. A version with `api: 2` or without this OS in `os` is never offered; a plugin with no other version is greyed out with the reason.
7. Adding `https://example.org/reg/index.yaml` and `https://example.org/reg` both save `https://example.org/reg`; an `http://` URL, one with a user part or a query, one with a non-ASCII host and a key that isn't 64 hex characters are each refused with the reason. A redirect to another host fails and names that host. The index is requested from `<base>/index.yaml` and a zip from `<base>/plugins/<id>/<version>.zip`, with no header that identifies the user or the OS beyond `User-Agent: tern/<version>`.
8. Remove on the Plugins tab asks, then leaves no folder and no process of that plugin, and its entry in the browser reads Install again. With `demo` installed from registry B: switching B off takes B's plugins out of the browser, sends no request to B on the next open or Refresh, and `demo`'s entry on the Plugins tab reads that its registry is off; removing B makes it read that the registry was removed. `demo` keeps running in both cases, and switching B on again clears the mark.
9. Text in an index containing escape sequences or control characters renders as plain text, and an entry with the ID `../x` or the version `1.0-beta` isn't listed.
10. `--bench-startup 10` with two registries configured and `official: on` is within noise of a run without the key.

## Open questions

- None. Answered by the owner on 2026-12-02: OQ-043 (as written, with an on/off switch for every registry), OQ-044 (`zip`) and OQ-045 (`ring` checks the hash and the signature, so `sha2` isn't needed; the official registry's private key is a CI secret; the residual risks are accepted).
