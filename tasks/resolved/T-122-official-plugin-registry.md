---
status: next
blocked-by: []
---
# T-122: The official plugin registry: repository and pipeline

A repository of its own that holds the official plugins as
`plugins/<id>/` (source and `plugin.yaml`) and publishes spec 0024's
format on GitHub Pages: `index.yaml` and `plugins/<id>/<version>.zip` for
every version ever published. Area: meta.

- A GitHub Actions workflow, on a push to `main`: for each plugin whose
  `plugin.yaml` version has no zip yet, build it if it needs building (on
  Linux and Windows runners, into one zip for every OS), zip its folder
  with `plugin.yaml` at the top level and execute bits set, and keep the
  zip as an asset of a release tagged `<id>-<version>`. A published
  version is never rebuilt, so its hash never changes.
- Then assemble the site from every release's zip (as
  `repositories.yml` does for the packages), write `index.yaml` with each
  version's `api`, `os`, `sha256` and `size`, and deploy it with
  `actions/deploy-pages`. No binaries in git.
- Each version is signed once, when first published: an Ed25519
  signature over the line `tern-plugin-v1 <id> <version> <sha256>`, kept
  as a release asset beside the zip and written into `index.yaml`. The
  private key is a secret of a protected CI environment that only the
  publishing job on `main` can use (owner, OQ-045), never in git or in a
  log. The owner keeps a copy of it offline (a password manager), so a
  deleted secret doesn't mean a lost key.
  The public key goes into Tern (T-123) and into the registry's README.
- Hardening (TM-reg-17): actions pinned to commit SHAs; publishing runs
  only on pushes to `main`, never on pull requests, with only the
  permissions it needs; `main` takes changes only from the owner.
- The workflow fails if a manifest breaks spec 0016's checks, if `id`
  differs from the folder, or if a version already published changed.
- Move the Docker plugin (`plugins/docker` in Tern's repository) there
  as the first plugin (owner, OQ-043).
- Owner's steps: create the repository and switch its Pages source to
  "GitHub Actions". It is `TheZedrem/tern-plugins`, served at
  `https://thezedrem.github.io/tern-plugins/`, the URL built into Tern
  (spec 0024).

**Done (2026-12-03):** `tools/registry.py`, the `Publish` workflow, the
README and the Docker plugin are in `TheZedrem/tern-plugins`; the plugin
is gone from Tern's repository. The first run signed and released
`docker-1.4` and deployed the site. Checked from outside: `index.yaml`
and `plugins/docker/1.4.zip` are served, the zip's hash and size match
the index, and its signature is valid under `registry.pub`. Open on the
owner's side: `main` isn't a protected branch yet (TM-reg-17).

Not built, filed as T-128: compiled plugins and signing published
versions again after a key change. `plugin.yaml` is checked for what the
registry needs (`api`, `id`, `name`, `version`, `run`), not by all of
spec 0016's rules; Tern checks the whole manifest when it installs.

Spec: ../spec/0024-plugin-registries.md
