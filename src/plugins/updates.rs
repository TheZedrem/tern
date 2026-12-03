//! Downloaded plugin updates (spec 0025): a checked version waits in
//! `<plugins>/.updates/<id>/<version>/` until its plugin isn't running,
//! and is put in place by `install::swap`. The download itself is
//! `install::stage`'s; when an update may be applied is the host's.
//!
//! Everything here reads and moves folders: call it off the UI thread.

use super::install::{self, UPDATES};
use super::manifest;
use super::registry::Version;
use std::fs;
use std::path::{Path, PathBuf};

/// One plugin's downloaded update.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Waiting {
    pub id: String,
    pub version: Version,
    folder: PathBuf,
}

/// Every waiting update in `root`. A plugin's folder under `.updates`
/// holds one version; a stray second one is ignored here and deleted by
/// [`prune`].
pub fn waiting(root: &Path) -> Vec<Waiting> {
    let mut found = Vec::new();
    for plugin in fs::read_dir(root.join(UPDATES))
        .into_iter()
        .flatten()
        .flatten()
    {
        let Ok(id) = plugin.file_name().into_string() else {
            continue;
        };
        if !manifest::is_id(&id) {
            continue;
        }
        let highest = fs::read_dir(plugin.path())
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let version = Version::parse(entry.file_name().to_str()?)?;
                Some((version, entry.path()))
            })
            .max_by(|a, b| a.0.cmp(&b.0));
        if let Some((version, folder)) = highest {
            found.push(Waiting {
                id,
                version,
                folder,
            });
        }
    }
    found.sort_by(|a, b| a.id.cmp(&b.id));
    found
}

/// Deletes the waiting updates that are no longer wanted (flow 1): of a
/// plugin that isn't installed, not higher than the installed version, or
/// one `wanted` turns down (its registry is off or gone). Returns the
/// ones that are left.
pub fn prune(root: &Path, wanted: impl Fn(&str) -> bool) -> Vec<Waiting> {
    let mut left = Vec::new();
    for update in waiting(root) {
        let installed = manifest::check(&root.join(&update.id), &update.id)
            .ok()
            .and_then(|manifest| Version::parse(&manifest.version));
        let keep = match installed {
            Some(installed) => update.version > installed && wanted(&update.id),
            // An installed plugin whose version Tern can't read, or whose
            // manifest is broken, may well be fixed by the update.
            None => root.join(&update.id).is_dir() && wanted(&update.id),
        };
        if keep {
            for entry in fs::read_dir(root.join(UPDATES).join(&update.id))
                .into_iter()
                .flatten()
                .flatten()
                .filter(|entry| entry.path() != update.folder)
            {
                let _ = fs::remove_dir_all(entry.path()).or_else(|_| fs::remove_file(entry.path()));
            }
            left.push(update);
        } else {
            discard(root, &update.id);
        }
    }
    left
}

/// Puts plugin `id`'s waiting update in place. The caller made sure no
/// process of it runs. `Ok(None)`: there was none. On a failure the
/// installed version stays and the update keeps waiting.
pub fn apply(id: &str, root: &Path) -> Result<Option<Version>, String> {
    let Some(update) = waiting(root).into_iter().find(|update| update.id == id) else {
        return Ok(None);
    };
    install::swap_from(id, root, &update.folder)?;
    discard(root, id);
    Ok(Some(update.version))
}

/// Deletes plugin `id`'s waiting update.
pub fn discard(root: &Path, id: &str) {
    let _ = fs::remove_dir_all(root.join(UPDATES).join(id));
}

/// Spec 0025, §Model "A waiting update" and flow 1: what waits, what is
/// deleted at start, and how one is put in place.
#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::config::tests::TempDir;

    /// A `plugin.yaml` that passes spec 0016's checks.
    fn manifest(id: &str, version: &str) -> String {
        format!("api: 1\nid: {id}\nname: Name of {id}\nversion: \"{version}\"\nrun: [./tool]\n")
    }

    /// Plugin `id` in `version` at `folder`, with a file only that
    /// version has.
    fn plugin_at(folder: &Path, id: &str, version: &str) {
        fs::create_dir_all(folder).expect("create the plugin's folder");
        fs::write(folder.join("plugin.yaml"), manifest(id, version)).expect("write plugin.yaml");
        fs::write(folder.join(format!("only-in-{version}.txt")), version).expect("write a file");
    }

    fn installed(root: &Path, id: &str, version: &str) {
        plugin_at(&root.join(id), id, version);
    }

    /// `id` in `version`, downloaded to wait.
    fn downloaded(root: &Path, id: &str, version: &str) {
        plugin_at(&root.join(UPDATES).join(id).join(version), id, version);
    }

    fn names(folder: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(folder)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn listed(updates: &[Waiting]) -> Vec<(&str, &str)> {
        let pairs = updates
            .iter()
            .map(|update| (update.id.as_str(), update.version.as_str()));
        pairs.collect()
    }

    fn installed_yaml(root: &Path, id: &str) -> String {
        fs::read_to_string(root.join(id).join("plugin.yaml")).expect("read plugin.yaml")
    }

    /// Keeps the next swap of plugin `id` in `root` from going through,
    /// as something holding its files does: on Windows a file held open
    /// in the installed folder, on Unix a waiting update whose folder may
    /// not be changed. `None` where this machine can't be made to fail
    /// (Unix as root).
    pub(crate) fn block_swap(root: &Path, id: &str) -> Option<Blocked> {
        Blocked::new(root, id)
    }

    pub(crate) struct Blocked {
        #[cfg(windows)]
        _held: fs::File,
        #[cfg(unix)]
        folder: PathBuf,
    }

    impl Blocked {
        #[cfg(windows)]
        fn new(root: &Path, id: &str) -> Option<Self> {
            use std::os::windows::fs::OpenOptionsExt;
            let held = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .share_mode(0)
                .open(root.join(id).join("held.txt"))
                .expect("hold a file in the installed folder");
            Some(Self { _held: held })
        }

        #[cfg(unix)]
        fn new(root: &Path, id: &str) -> Option<Self> {
            use std::os::unix::fs::PermissionsExt;
            let folder = root.join(UPDATES).join(id);
            fs::set_permissions(&folder, fs::Permissions::from_mode(0o555))
                .expect("make the update's folder read-only");
            let blocked = Self { folder };
            // Root may change a read-only folder anyway.
            let probe = blocked.folder.join("probe");
            if fs::write(&probe, "").is_ok() {
                let _ = fs::remove_file(probe);
                return None;
            }
            Some(blocked)
        }
    }

    #[cfg(unix)]
    impl Drop for Blocked {
        fn drop(&mut self) {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&self.folder, fs::Permissions::from_mode(0o755));
        }
    }

    /// "One per plugin": each plugin's folder under `.updates` yields
    /// one update, the highest version if there are two, compared as
    /// versions (1.10 above 1.2). A folder that isn't a plugin ID, a
    /// version folder that isn't a version, an empty plugin folder and a
    /// stray file are no updates.
    #[test]
    fn waiting_lists_the_highest_version_of_each_plugin_and_skips_what_is_no_update() {
        let dir = TempDir::new("plugins-updates-waiting");
        let root = dir.path();
        assert!(waiting(root).is_empty(), "no `.updates` folder");

        downloaded(root, "demo", "1.2");
        downloaded(root, "demo", "1.10");
        downloaded(root, "demo", "1.9.9");
        downloaded(root, "other", "2.0");
        downloaded(root, "Upper", "1.0");
        downloaded(root, "with space", "1.0");
        downloaded(root, "nameless", "latest");
        fs::create_dir_all(root.join(UPDATES).join("empty")).expect("create a folder");
        fs::write(root.join(UPDATES).join("notes.txt"), "stray").expect("write a file");
        installed(root, "demo", "1.0");

        assert_eq!(listed(&waiting(root)), [("demo", "1.10"), ("other", "2.0")]);
    }

    /// Flow 1: at start the updates no longer wanted are deleted: one of
    /// a plugin that isn't installed, one not higher than the installed
    /// version (lower, equal, and `1.4.0` against `1.4`), and one whose
    /// registry is off or gone. The rest are kept and returned, and the
    /// installed plugins are not touched.
    #[test]
    fn prune_deletes_the_updates_no_longer_wanted_and_keeps_the_rest() {
        let dir = TempDir::new("plugins-updates-prune");
        let root = dir.path();
        downloaded(root, "removed", "2.0");
        for (id, from, to) in [
            ("older", "1.0", "0.9"),
            ("equal", "1.0", "1.0"),
            ("padded", "1.4", "1.4.0"),
            ("refused", "1.0", "2.0"),
            ("kept", "1.0", "1.1"),
            ("also-kept", "1.9", "1.10"),
        ] {
            installed(root, id, from);
            downloaded(root, id, to);
        }

        let left = prune(root, |id| id != "refused");

        assert_eq!(listed(&left), [("also-kept", "1.10"), ("kept", "1.1")]);
        assert_eq!(names(&root.join(UPDATES)), ["also-kept", "kept"]);
        let kept = root.join(UPDATES).join("kept").join("1.1");
        assert!(kept.join("only-in-1.1.txt").is_file());
        for (id, version) in [
            ("older", "1.0"),
            ("equal", "1.0"),
            ("padded", "1.4"),
            ("refused", "1.0"),
            ("kept", "1.0"),
        ] {
            assert_eq!(installed_yaml(root, id), manifest(id, version), "{id}");
        }
        assert!(
            !root.join("removed").exists(),
            "a pruned update was installed"
        );

        // Nothing left to delete: a second prune changes nothing.
        let again = prune(root, |id| id != "refused");
        assert_eq!(listed(&again), [("also-kept", "1.10"), ("kept", "1.1")]);
    }

    /// "One per plugin: a higher version replaces a waiting lower one",
    /// and [`waiting`]'s doc says a stray lower one is deleted by
    /// [`prune`].
    #[test]
    fn prune_leaves_one_version_per_plugin() {
        let dir = TempDir::new("plugins-updates-prune-stray");
        let root = dir.path();
        installed(root, "demo", "1.0");
        downloaded(root, "demo", "1.1");
        downloaded(root, "demo", "1.2");

        assert_eq!(listed(&prune(root, |_| true)), [("demo", "1.2")]);
        assert_eq!(names(&root.join(UPDATES).join("demo")), ["1.2"]);
    }

    /// Flows 1 and 3: `apply` puts the waiting version in place of the
    /// installed one, leaves no trace of the old one or of the update,
    /// and touches no other plugin's update.
    #[test]
    fn apply_puts_the_waiting_version_in_place_and_removes_its_update() {
        let dir = TempDir::new("plugins-updates-apply");
        let root = dir.path();
        installed(root, "demo", "1.0");
        downloaded(root, "demo", "1.1");
        installed(root, "other", "2.0");
        downloaded(root, "other", "2.1");

        let applied = apply("demo", root).expect("the swap goes through");
        assert_eq!(applied.as_ref().map(Version::as_str), Some("1.1"));

        assert_eq!(
            names(&root.join("demo")),
            ["only-in-1.1.txt", "plugin.yaml"]
        );
        assert_eq!(installed_yaml(root, "demo"), manifest("demo", "1.1"));
        assert_eq!(names(root), [".updates", "demo", "other"], "a leftover");
        assert_eq!(names(&root.join(UPDATES)), ["other"]);
        assert_eq!(installed_yaml(root, "other"), manifest("other", "2.0"));
        assert_eq!(listed(&waiting(root)), [("other", "2.1")]);
    }

    /// `Ok(None)` when the plugin has no waiting update; nothing moves.
    #[test]
    fn apply_without_a_waiting_update_does_nothing() {
        let dir = TempDir::new("plugins-updates-apply-none");
        let root = dir.path();
        installed(root, "demo", "1.0");
        assert_eq!(apply("demo", root), Ok(None), "no `.updates` folder");

        downloaded(root, "other", "2.0");
        assert_eq!(apply("demo", root), Ok(None));
        assert_eq!(names(root), [".updates", "demo"]);
        assert_eq!(
            names(&root.join("demo")),
            ["only-in-1.0.txt", "plugin.yaml"]
        );
        assert_eq!(listed(&waiting(root)), [("other", "2.0")]);
    }

    /// Flow 1: "A swap that fails leaves the installed version in place,
    /// keeps the update waiting". Once nothing is in the way any more,
    /// the next `apply` goes through.
    #[test]
    fn a_failed_apply_keeps_the_installed_version_and_the_update_waiting() {
        let dir = TempDir::new("plugins-updates-apply-fails");
        let root = dir.path();
        installed(root, "demo", "1.0");
        downloaded(root, "demo", "1.1");
        let Some(blocked) = block_swap(root, "demo") else {
            eprintln!("skipped: a folder can't be made to refuse a move here");
            return;
        };

        let failed = apply("demo", root);
        assert!(
            matches!(&failed, Err(reason) if !reason.is_empty()),
            "{failed:?}"
        );
        assert_eq!(installed_yaml(root, "demo"), manifest("demo", "1.0"));
        assert!(root.join("demo").join("only-in-1.0.txt").is_file());
        assert_eq!(listed(&waiting(root)), [("demo", "1.1")]);
        let update = root.join(UPDATES).join("demo").join("1.1");
        assert!(update.join("only-in-1.1.txt").is_file());
        assert!(!root.join(".demo.old").exists());

        drop(blocked);
        let applied = apply("demo", root).expect("nothing is in the way");
        assert_eq!(applied.as_ref().map(Version::as_str), Some("1.1"));
        assert!(root.join("demo").join("only-in-1.1.txt").is_file());
        assert!(waiting(root).is_empty());
    }
}
