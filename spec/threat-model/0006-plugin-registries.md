---
status: accepted
date: 2026-12-02
author: Claude (T-121), for review by the owner
related: [spec 0024, spec 0025, spec 0016, spec 0011, threat model 0005, architecture §Ground rules 1–3, OQ-031, OQ-043, OQ-044, OQ-045 ✅, OQ-046 ✅]
---

# Threat model: plugin registries

## 1. Component overview

How spec 0024 gets plugins onto the machine: a registry is a static
`https` site with an `index.yaml` and one zip per plugin version. Tern
fetches the index of each registry that is on when the user opens the
plugin browser, and one zip when the user clicks Install, Update or
Replace. The zip is hashed, its signature is checked against the
registry's public key (compiled into Tern for the official registry,
given by the user with any other), and it is unpacked beside the
plugins, checked against the index and swapped in as `<plugins>/<id>/`. A newer version of an
installed plugin is downloaded by a daily check, kept under
`<plugins>/.updates/`, and swapped in at Tern's next start or when the
user restarts the plugin (spec 0025). From there spec 0016 takes
over: the plugin is listed, and runs only once the user enabled it.

```mermaid
flowchart TD
    repo["registry's repository<br/>and pipeline"]
    site["registry site<br/>(index.yaml, zips)"]
    user(["user"])
    browser["plugin browser<br/>(UI thread)"]
    fetch["fetch and install<br/>(background threads)"]
    config["config.yaml"]
    folder["plugins folder"]
    host["plugin host<br/>(spec 0016)"]

    repo -- "TB6: signs and publishes" --> site
    user -- "TB3: a registry's public key, from its owner" --> config
    fetch -- "TB1: GET index, GET zip (IP, tern/version)" --> site
    site -- "TB1: index, zip (untrusted)" --> fetch
    fetch -- "TB3: names, versions, reasons (untrusted text)" --> browser
    user -- "TB3: enable a registry, add a URL, Install, Update, Replace, Remove" --> browser
    browser -- "TB4: plugin_registries, plugins.<id>.registry" --> config
    fetch -- "TB2: unpacked files" --> folder
    folder -- "TB5: discovery, then start once enabled" --> host
```

Trust boundaries:

- **TB1** registry host ↔ Tern: everything a registry serves is untrusted
  input. Each request tells the host the user's IP address, Tern's
  version and, for a zip, which plugin they want.
- **TB2** zip ↔ disk: file names, sizes, types and modes inside a zip are
  the registry's, and unpacking turns them into files.
- **TB3** user ↔ the browser: which registry an entry belongs to, what a
  click will fetch, and what it replaces.
- **TB4** `config.yaml`: the registries and each plugin's origin, which
  the user, a sync tool or an enabled plugin can change.
- **TB5** plugins folder → the plugin host: an unpacked folder becomes a
  program that can run. Threat model 0005 covers everything from there.
- **TB6** a registry's repository, pipeline and signing key ↔ its
  published site: who can change what the site serves, and who can sign.
  Only the official registry's is ours.

**Whom the checks are for.** A registry the user turned on is a source
they chose to trust, as a plugin is (OQ-031): one that is hostile from
the start can simply publish a harmful plugin, and no check on this side
stops a user from installing and enabling it. The checks stop three
other things: a registry reaching **beyond** its own plugins (other
registries' plugins, other folders, Tern itself), anyone who isn't the
holder of the registry's signing key (someone on the connection, on the
site, or on a lapsed address), and a harmful plugin running **before**
the user decided to enable it.

Out of scope: what an installed plugin does once enabled (threat model
0005), an attacker already running as the user or as root, and
registries that need a login (*Later*).

## 2. Data classification

| Data | Category (GDPR) | Special constraints | Storage | Retention |
|---|---|---|---|---|
| IP address and `tern/<version>`, sent with each request | Art. 4(1) personal data | Only on the user's own act, only to a registry they turned on (ground rule 1); no other header, no cookie | The registry's host: GitHub (Microsoft, US) for the official one | The host's policy |
| Which zip was requested, and when | Art. 4(1): shows which tools a person uses | Inherent in downloading; no list of installed plugins is ever sent (ground rule 2) | The registry's host | The host's policy |
| Registry URLs, each plugin's origin | Can name an employer's internal host | Plain text in `config.yaml`, which roams on Windows; no credentials (ground rule 3) | `config.yaml` | Until the user removes it |
| Registries' public keys | Not personal data, not secret | Tern holds no private key | Tern's binary (official), `config.yaml` (others) | Until the user removes the registry |
| An index | Public data from the registry; untrusted | Memory only | Memory | While the settings screen is open |
| A zip and its unpacked files | Code from the registry; untrusted | Inside the plugins folder only | `<data_local_dir>/tern/plugins/` | Until the user removes the plugin |

No sector law applies. Tern itself sends nothing beyond the first row.

## 3. STRIDE walkthrough

Impact and likelihood are H/M/L, judged with spec 0024's design and the
mitigations below in place. Every mitigation not already in spec 0024 is
added to it in the same change. The status names the task that builds it.

| ID | STRIDE | Threat | Affected element | Impact | Likelihood | Mitigation | Status |
|---|---|---|---|---|---|---|---|
| TM-reg-01 | Spoofing | A registry the user added poses as the official one: its index says `name: Official` or `Tern plugins`, so its entries read as ours. | TB1 → TB3 | H | L | Only the built-in URL is ever labelled "Official". An added registry is labelled by its host and path, taken from the URL in the config; its index's `name` is shown after that label in a weaker style, never alone and never in the label's place. | mitigated by design (T-125) |
| TM-reg-02 | Spoofing | A look-alike URL: the user is talked into adding `https://thezedrеm.github.io/…` with a Cyrillic letter, or a URL whose user part hides the real host (`https://thezedrem.github.io@evil.example/`). | TB3 → TB4 | H | L | An added URL must be ASCII only and carry no user part, query or fragment, or it is refused with the reason; an international host is typed in its `xn--` form, which doesn't look like the original. The confirmation before saving shows the host on its own line. | mitigated (T-123, T-125) |
| TM-reg-03 | Tampering | Someone between Tern and the registry changes an index or a zip, or sends Tern elsewhere with a redirect. | TB1 | H | L | A changed zip fails its signature (TM-reg-04) and is never unpacked. `https` only, checked against the OS certificate store (spec 0011's client). A redirect is followed only to the same host over `https`; any other fails with the host it pointed to, so the user can add that URL instead. A TLS-inspecting proxy the machine trusts can read and change an index's text, but not get a zip past the signature. | mitigated (T-123, T-124) |
| TM-reg-04 | Tampering | A registry is hostile or taken over (its GitHub account, its Pages site, its maintainer) and serves a harmful plugin, as a new entry or as a new version of one the user runs. Index and zip come from the same place, so the hash alone proves nothing here. | TB6 → TB1 → TB5 | H | L | Every version is signed (owner, 2026-12-02): its Ed25519 signature over `tern-plugin-v1 <id> <version> <sha256>` must be valid under the registry's public key, which is compiled into Tern for the official registry and given by the user for any other, never fetched from the registry. So taking over the site alone installs nothing; it takes the private key or a pipeline that can use it (TM-reg-19). A newly installed plugin is listed disabled; nothing from it runs until spec 0016's enable confirmation, which shows its command line. Nothing in a zip is run while installing: no scripts, no hooks. An update comes only from the registry the plugin was installed from and only under the key the plugin remembers (TM-reg-21). A new version whose `run` changed isn't started until confirmed again, and rights it adds stay off (TM-plug-12). **Left open:** a registry that is hostile itself, or whose key holder is; its update of an enabled plugin with an unchanged `run` runs after the next start (TM-reg-22). | mitigated against everyone but the key's holder (T-124); that residual accepted (OQ-045) |
| TM-reg-05 | Tampering | Rollback or freeze: a registry offers an older version with a known hole as "the update", or hides a fix. | TB1 | M | L | Update is offered only for a version higher than the installed manifest's; Tern never installs a lower one over a plugin from the same registry. An old zip's signature names its own version, and the manifest inside must carry it too, so an old zip can't be offered as a new version. The index as a whole isn't signed, so a hidden fix can't be told from no fix. | rollback mitigated (T-124, T-126); freeze accepted (OQ-045) |
| TM-reg-06 | Elevation of privilege | A second registry pushes its code into another registry's plugin: it lists the same ID with a higher version and the user clicks Update. With an unchanged `run`, an enabled plugin would start the foreign code. | TB1 → TB3 → TB5 | H | M | Tern records the registry a plugin was installed from and offers Update only from it. The same ID elsewhere reads Replace, which asks first and names both registries. A plugin copied in by hand has no origin, so every registry offers Replace for it, never Update (spec 0024). | mitigated (T-124, T-125) |
| TM-reg-07 | Tampering | A zip writes outside its folder or over another file: `../../.bashrc`, an absolute path, `C:\…`, `a\..\..\x` (a backslash is a separator on Windows), a symbolic link followed by a file through it, a Windows device name (`NUL`, `CON.txt`), an alternate data stream (`plugin.yaml:x`), or two names that differ only in case. | TB2 | H | M | One rule for every entry on every OS, so a zip is valid everywhere or nowhere: the name is split at `/` and `\`; each part is non-empty, not `.` or `..`, has no `:` and no control character, doesn't end in a dot or a space, and isn't a Windows device name with or without an extension; an entry is a plain file or a folder, never a link or anything else; two entries equal ignoring case refuse the zip. Files are created new inside the fresh `.new` folder, never over an existing one, and one bad entry refuses the whole zip. | mitigated (T-124) |
| TM-reg-08 | Denial of service | Oversized or endless input: a zip bomb, a 10 GB "zip", an index with a YAML alias bomb, a server that sends one byte a minute, or a full disk halfway through. | TB1, TB2 | M | M | An index over 1 MiB isn't parsed, and `serde-saphyr`'s alias budget ends a bomb with a reason. A download stops at the index's `size`, itself at most 64 MiB. Unpacking counts the bytes it actually writes and stops at 256 MiB or 2,000 entries, whatever the zip's headers claim. Requests time out after 10 s without data, and a download shows Cancel. Everything runs on background threads; any failure deletes the `.new` folder and the downloaded file and leaves the installed plugin as it was. | mitigated (T-123, T-124) |
| TM-reg-09 | Tampering | The unpacked manifest isn't what the index promised: another `id` (to land in, or pass as, another plugin's folder) or another `version` (to look up to date). | TB2 → TB5 | M | L | The folder's name comes from the index's ID, which passed spec 0016's ID rule before any request. The manifest must pass spec 0016's checks and carry the same `id` and `version`, or the install fails. | mitigated (T-124) |
| TM-reg-10 | Elevation of privilege | Unpacked files get more rights than a plugin needs: a set-user-ID bit, a world-writable program another local user then swaps. | TB2 | M | L | On Linux a file is created as `0644`, or `0755` if the zip marks it executable; a folder as `0755`; no other mode bit from the zip is used. Windows has no modes to take from a zip. | mitigated (T-124) |
| TM-reg-11 | Denial of service | A crash or power cut during the swap leaves the plugin missing: the old folder already moved to `.<id>.old`, the new one not yet in place. | TB2 | L | L | Before any install, and whenever the Plugins tab looks at the folders again: a `.<id>.old` without `<id>` beside it is moved back; with `<id>` beside it, it is deleted, and so is any `.<id>.new`. | mitigated (T-124) |
| TM-reg-12 | Spoofing | Text from an index misleads: control characters or direction overrides in a name, a description that reads like Tern's own notice, a plugin named `Dосker` with Cyrillic letters next to the real one, or the same ID listed twice with different contents. | TB1 → TB3 | M | M | Every text renders by spec 0016's untrusted-text rules, capped (64 characters, description 200), inside the entry's own box. Every entry shows its registry's label, which is the anchor for telling two "Docker"s apart. An ID listed twice in one index leaves that plugin out; a version with a malformed `sha256` or `size`, or listed twice, is left out. A look-alike name inside one registry is that registry's doing (TM-reg-04). An index's text is not signed: whoever controls the site or a trusted TLS proxy can change a name or a description, but what installs is still only what the key's holder signed, under the ID and version shown. | mitigated (T-123, T-125); look-alike names and unsigned index text accepted (OQ-045) |
| TM-reg-13 | Information disclosure | The registry's host learns about the user: their IP address and Tern version whenever they open the browser, and which plugins they download. | TB1 | M | H | Asked first: the official registry's question names GitHub, the IP address, the version and the daily check; adding a URL shows its host and says the same. The daily check (spec 0025) goes only to a registry that is on and has a plugin installed from it, never before the first frame, and `plugin_updates: manual` ends it. Requests carry `User-Agent: tern/<version>` and nothing else: no cookie, no conditional header, no list of installed plugins, no OS. Nothing is sent to a registry that is off. Redirects stay on the same host (TM-reg-03), so no third host learns it. That a host sees what is downloaded from it can't be avoided. | mitigated by design (T-123, T-125); the rest accepted (OQ-045) |
| TM-reg-14 | Information disclosure | A registry URL with a password or token in it (`https://user:token@host/`, `?token=…`) lands in `config.yaml` in plain text, which roams on Windows (ground rule 3). | TB3 → TB4 | M | L | A URL with a user part, a query or a fragment is refused (TM-reg-02). Registries behind a login are *Later*, with the secret in the keychain. | mitigated (T-123) |
| TM-reg-15 | Elevation of privilege | `config.yaml` is changed behind the user's back: a sync tool or an enabled plugin adds a registry, turns one on, or rewrites `plugins.<id>.registry` so another registry's Update is offered. | TB4 | M | L | Whoever can write `config.yaml` runs as the user and could replace the plugin's files directly (TM-plug-22, OQ-031). A changed registry list still downloads nothing by itself: every fetch needs the user to open the browser, every install a click. | accepted (OQ-031) |
| TM-reg-16 | Spoofing | An abandoned registry address is taken by someone else: a domain lapses, or a GitHub user is renamed or deleted and the name `<user>.github.io` is registered anew. The URL in the user's config now serves a stranger's index, and Update is offered from the "same" registry. | TB6 → TB1 | H | L | The stranger doesn't have the registry's private key, so nothing they publish passes the signature check under the key in the user's config or in Tern. They can show a misleading index (TM-reg-12) and learn who still asks (TM-reg-13), no more. | mitigated (T-124) |
| TM-reg-17 | Tampering | The official registry's pipeline is the way in: a pull request changes the workflow or a plugin's source, a third-party action is replaced under its tag, or a published version's zip is quietly rebuilt with other contents. | TB6 | H | L | In T-122: actions pinned to commit SHAs; the publishing workflow runs only on pushes to `main`, never on pull requests, with only the permissions it needs; compiled plugins are built by the workflow from source in the repository, never committed as binaries; a version's zip is a release asset that is never rebuilt, and the workflow fails if an existing asset's hash would change; the owner's account has two-factor sign-in and `main` takes changes only from the owner. Other people's registries are theirs to secure. | mitigated (T-122) |
| TM-reg-18 | Repudiation | A harmful plugin is on the machine and the user can't tell where it came from or what changed it. | TB4, TB5 | L | L | `plugins.<id>.registry` records the registry of the last install, and the Plugins tab shows it with the manifest's version. Tern keeps no install log; a notice says what each install, update, replace and remove did when it happened. | mitigated by design (T-124, T-125) |
| TM-reg-19 | Elevation of privilege | The official registry's private key leaks or is used by the wrong hands: it sits in the repository, in a workflow's log, or as a CI secret that a changed workflow can sign anything with. Every Tern then accepts the attacker's zips as official, until a release with a new key. | TB6 | H | L | The private key is never in git and never printed. Where it lives is the owner's choice (OQ-045): as a secret of a protected CI environment that only the publishing job on `main` can use, which keeps publishing automatic but lets whoever takes over the account sign; or offline with the owner, who signs each new version by hand, which survives an account takeover. The owner chose the CI secret (OQ-045). A version is signed once, when first published, and its signature is kept with its zip, so the key isn't needed to rebuild the site. Tern can carry more than one official public key, so a release can add the next key before the old one is dropped; a leaked key is revoked by a release without it. | mitigated as far as a CI secret goes (T-122); an account takeover accepted (OQ-045) |
| TM-reg-20 | Spoofing | The user is given a wrong public key: a page or a chat message offers a registry's URL together with the attacker's key, or the user pastes the key of another registry. | TB3 → TB4 | M | L | A key belongs to one registry entry and checks only that registry's zips, so a wrong key makes that registry's installs fail; it can't affect another registry. Someone who supplies both the URL and the key is simply a registry the user chose to add (TM-reg-04), and the confirmation before saving says its plugins are programs. The official key can't be changed in the config. | mitigated by design (T-123, T-125) |
| TM-reg-21 | Elevation of privilege | A registry's key is swapped under an installed plugin: the user is talked into "our key changed, paste the new one", `config.yaml` is edited, or an address changed hands and its new owner hands out a key. Updates signed by the new key would replace a plugin the user enabled under the old one. | TB3, TB4 → TB5 | H | L | Each plugin remembers the public key its zip was checked with (`plugins.<id>.key`; owner, 2026-12-02). An update is downloaded and applied only under that key. When the registry's key differs, the plugin's updates are paused, one notice says so, and its entry offers Trust new key, which shows both keys and asks before it writes the new one. Whoever can edit `plugins.<id>.key` in `config.yaml` runs as the user (TM-reg-15). | mitigated (T-126, T-127) |
| TM-reg-22 | Elevation of privilege | Updates no one clicked: under `plugin_updates: automatic`, the default, a new version is downloaded by the daily check and runs after the next start. Whoever holds a registry's signing key, or can use it through its pipeline (TM-reg-19), gets code running as the user on every machine with that plugin enabled, without any act of the user. A broken update also breaks the plugin for everyone at once, and there is no way back to the old version. | TB6 → TB1 → TB5 | H | L | The owner's design (2026-12-02; spec 0025). Limits: only signed versions, only under the remembered key (TM-reg-21), only from the plugin's own registry (TM-reg-06), only higher versions (TM-reg-05); a changed `run` isn't started until confirmed and added rights stay off (TM-plug-12), though the program itself runs as the user either way; a running plugin is never replaced, so the change happens at a start or a restart the user made, and a notice names what was updated; `manual` turns it off. A waiting period (owner, 2026-12-03): a version is downloaded without a click only 72 h after this Tern first saw it, on the user's clock, and only if the index still lists it; a waiting update that left the index is deleted. That gives a registry's owner three days to pull a bad or forged version, as long as they still control the site. It does not help once the attacker holds the site and the key for longer than that, e.g. a GitHub account that isn't recovered in three days. For the official registry the pipeline's hardening (TM-reg-17) is what stands between an attacker and every user. | partly mitigated (T-126, T-127); residual accepted (OQ-046) |
| TM-reg-23 | Tampering | A waiting update is changed on disk between its download and the start that applies it, or a leftover folder under `.updates` is applied that no check ever produced. | TB2 → TB5 | M | L | `.updates` lies in the plugins folder, writable only by the user; whoever can write there can change the installed plugin just as well (TM-reg-15). Before applying, the waiting manifest must still pass spec 0016's checks and carry the ID and version of its folder, be higher than the installed version, and belong to a plugin whose registry is on and whose remembered key hasn't been put in question; anything else is deleted, not applied. | mitigated (T-126) |

Every boundary of the sketch appears: TB1 in -01, -03, -04, -05, -06,
-08, -12, -13, -16; TB2 in -07 to -11; TB3 in -01, -02, -06, -12, -14,
-20; TB4 in -02, -14, -15, -18, -20, -21; TB5 in -04, -06, -09, -18, -21 to
-23; TB6 in -04, -16, -17, -19, -22.

## 4. Mitigation tasks

- [x] T-122: the official registry's pipeline (TM-reg-17), and signing
  each version with the registry's key (TM-reg-04, -19)
- [ ] T-123: URLs, keys and indexes (TM-reg-02's and -14's URL rules,
  -03, -08's index limits, -12's index rules, -13's request, -20's key
  per registry)
- [ ] T-124: install (TM-reg-04's signature check and "nothing runs",
  -05, -06's origin record, -07 to -11, -16, -18's record)
- [ ] T-125: the browser (TM-reg-01, -02's confirmation, -06's Replace
  question, -12's rendering, -13's question, -18's notices)
- [ ] T-126: waiting updates and applying them (TM-reg-05, -21's check
  of the remembered key, -22's limits, -23)
- [ ] T-127: the daily check and what the user is told (TM-reg-13's
  schedule, -21's notice and Trust new key, -22's notice)

## 5. Accepted risks

Accepted by the owner (2026-12-03, [OQ-046](../open-questions.md)):

- TM-reg-22: with automatic updates, whoever holds or can use a
  registry's signing key gets code running on every machine with that
  plugin enabled, without a click, 72 h after Tern first saw the
  version, unless the registry's owner pulled it in that time.

Accepted by the owner (2026-12-02, [OQ-045](../open-questions.md)):

- TM-reg-04: a registry that is hostile itself, or whoever holds its
  signing key, can serve a harmful update, which starts on the user's
  Update click when the plugin is enabled and its `run` is unchanged.
- TM-reg-05: a registry, or whoever controls its site, can hide a newer
  version.
- TM-reg-12: a registry can list a plugin whose name looks like
  another's, and an index's names and descriptions aren't signed.
- TM-reg-13: a registry's host sees the user's IP address, Tern's version
  and what they download from it.
- TM-reg-19: the official registry's private key is a CI secret, so
  whoever takes over the account can sign.

No longer a risk since the owner asked for signatures (2026-12-02):
TM-reg-16, an abandoned registry address taken over by someone else.

Accepted earlier in [OQ-031](../open-questions.md): TM-reg-15, and
everything an installed plugin does once the user enabled it.
