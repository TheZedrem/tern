//! Putting a plugin from a registry into the plugins folder, and taking
//! one out (spec 0024, flows 4 and 5). Everything here blocks and touches
//! only the plugins folder: call it off the UI thread, with the plugin's
//! process ended before [`swap`] and [`remove`].
//!
//! A zip is untrusted until its signature checked, and its entries stay
//! untrusted after that (threat model 0006): nothing in it names where it
//! lands, and nothing from it is ever run here.

use super::manifest;
use super::registry::{MAX_ZIP, Offered, PublicKey, Registry, Version};
use ring::{digest, signature};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// How many entries a zip may have, and how much they may unpack to,
/// counted as written whatever its headers say (TM-reg-08).
const MAX_ENTRIES: usize = 2000;
const MAX_UNPACKED: u64 = 256 * 1024 * 1024;

/// How long a folder move is tried again: a virus scanner may still hold
/// a fresh file on Windows.
const MOVE_PATIENCE: Duration = Duration::from_secs(2);

/// Where waiting updates are kept (spec 0025).
pub const UPDATES: &str = ".updates";

/// What the user sees when they cancelled a download themselves.
pub const CANCELLED: &str = "cancelled";

/// Installs in flight. While there is one, [`clear_up`] leaves the
/// folder alone: what looks like a crashed swap is one at work.
static IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);

/// Held from an install's first step to its last.
pub struct InFlight(());

impl InFlight {
    pub fn begin() -> Self {
        IN_FLIGHT.fetch_add(1, Ordering::SeqCst);
        InFlight(())
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        IN_FLIGHT.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A download as its entry shows it, and its Cancel.
#[derive(Default)]
pub struct Transfer {
    pub done: AtomicU64,
    pub cancelled: AtomicBool,
}

/// Where a checked version is unpacked to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// `.<id>.new`, for [`swap`] to put in place: Install and Replace.
    Install,
    /// `.updates/<id>/<version>/`, to wait there: Update (spec 0025).
    Update,
}

fn new_folder(root: &Path, id: &str) -> PathBuf {
    root.join(format!(".{id}.new"))
}

fn old_folder(root: &Path, id: &str) -> PathBuf {
    root.join(format!(".{id}.old"))
}

fn download_file(root: &Path, id: &str) -> PathBuf {
    root.join(format!(".{id}.download"))
}

/// What a version's signature signs: the plugin, the version and the
/// zip's hash, so it can't be moved to another plugin or version.
fn signed_line(id: &str, version: &str, sha256: &[u8]) -> String {
    let hash: String = sha256.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("tern-plugin-v1 {id} {version} {hash}")
}

/// Flow 4, steps 1 to 4: downloads `offered`, checks its size, hash and
/// signature, unpacks it beside the plugins and checks its manifest. On
/// any failure the plugins folder holds what it held before. Returns the
/// key the signature checked under.
pub fn stage(
    registry: &Registry,
    id: &str,
    offered: &Offered,
    root: &Path,
    target: Target,
    transfer: &Transfer,
) -> Result<PublicKey, String> {
    let path = format!("plugins/{id}/{}.zip", offered.version);
    let body = registry.open(&path, false)?;
    stage_from(body, registry, id, offered, root, target, transfer)
}

/// [`stage`] from the zip's bytes as they arrive, wherever they come
/// from.
fn stage_from(
    body: impl Read,
    registry: &Registry,
    id: &str,
    offered: &Offered,
    root: &Path,
    target: Target,
    transfer: &Transfer,
) -> Result<PublicKey, String> {
    fs::create_dir_all(root).map_err(|error| format!("the plugins folder: {error}"))?;
    let download = download_file(root, id);
    let unpacked = new_folder(root, id);
    let staged = (|| {
        let key = fetch(body, &download, registry, id, offered, transfer)?;
        let _ = fs::remove_dir_all(&unpacked);
        let zip = File::open(&download).map_err(|error| format!("the download: {error}"))?;
        unpack(zip, &unpacked)?;
        let manifest = manifest::check(&unpacked, id)?;
        // Compared as versions: YAML reads an unquoted `version: 1.0` as
        // the number 1, which is the same version.
        if Version::parse(&manifest.version).as_ref() != Some(&offered.version) {
            return Err("its plugin.yaml names another version than its registry".into());
        }
        if target == Target::Update {
            let waiting = root.join(UPDATES).join(id);
            let _ = fs::remove_dir_all(&waiting);
            fs::create_dir_all(&waiting).map_err(|error| format!("the updates folder: {error}"))?;
            patiently(|| fs::rename(&unpacked, waiting.join(offered.version.as_str())))
                .map_err(|error| format!("the update couldn't be kept: {error}"))?;
        }
        Ok(key)
    })();
    let _ = fs::remove_file(&download);
    if staged.is_err() {
        let _ = fs::remove_dir_all(&unpacked);
    }
    staged
}

/// Steps 1 and 2: `body` into `file`, at most the index's `size`, then
/// its hash and signature. Nothing is unpacked before both hold.
fn fetch(
    mut body: impl Read,
    file: &Path,
    registry: &Registry,
    id: &str,
    offered: &Offered,
    transfer: &Transfer,
) -> Result<PublicKey, String> {
    let limit = offered.size.min(MAX_ZIP);
    let mut out = File::create(file).map_err(|error| format!("the download: {error}"))?;
    let mut hash = digest::Context::new(&digest::SHA256);
    let mut buffer = vec![0; 64 * 1024];
    let mut total = 0u64;
    loop {
        if transfer.cancelled.load(Ordering::Relaxed) {
            return Err(CANCELLED.into());
        }
        let read = body
            .read(&mut buffer)
            .map_err(|_| format!("the download from {} broke off", registry.host()))?;
        if read == 0 {
            break;
        }
        total += read as u64;
        if total > limit {
            return Err("the zip is larger than its registry says".into());
        }
        hash.update(&buffer[..read]);
        out.write_all(&buffer[..read])
            .map_err(|error| format!("the download: {error}"))?;
        transfer.done.store(total, Ordering::Relaxed);
    }
    out.sync_all()
        .map_err(|error| format!("the download: {error}"))?;
    let hash = hash.finish();
    if total != offered.size || hash.as_ref() != offered.sha256 {
        return Err("the zip isn't the one its registry lists: its hash differs".into());
    }
    let line = signed_line(id, offered.version.as_str(), &offered.sha256);
    registry
        .keys
        .iter()
        .find(|key| {
            signature::UnparsedPublicKey::new(&signature::ED25519, key.bytes())
                .verify(line.as_bytes(), &offered.signature)
                .is_ok()
        })
        .copied()
        .ok_or_else(|| "the zip's signature doesn't match its registry's key".to_owned())
}

/// Step 3: every entry of `zip` into the new folder `target`. One bad
/// entry refuses the whole zip (TM-reg-07 to -10).
fn unpack(zip: File, target: &Path) -> Result<(), String> {
    let unreadable = |_| "the zip can't be read".to_owned();
    let mut archive = zip::ZipArchive::new(zip).map_err(unreadable)?;
    if archive.len() > MAX_ENTRIES {
        return Err(format!("the zip has more than {MAX_ENTRIES} entries"));
    }
    fs::create_dir(target).map_err(|error| format!("the plugins folder: {error}"))?;
    // Every folder and file so far, in lowercase, with its exact spelling.
    let mut seen: HashMap<String, String> = HashMap::new();
    let mut budget = MAX_UNPACKED;
    for ix in 0..archive.len() {
        let mut entry = archive.by_index(ix).map_err(unreadable)?;
        let name = entry.name().map_err(unreadable)?.into_owned();
        let kind = entry.unix_mode().map_or(0, |mode| mode & 0o170000);
        let folder = entry.is_dir();
        if entry.is_symlink() || !matches!(kind, 0 | 0o100000 | 0o040000) {
            return Err(format!("the zip's `{}` is a link", shown(&name)));
        }
        let parts = parts(&name, folder)?;
        let mut path = target.to_path_buf();
        let mut spelled = String::new();
        for (depth, part) in parts.iter().enumerate() {
            path.push(part);
            spelled.push('/');
            spelled.push_str(part);
            let last = depth + 1 == parts.len();
            let known = seen.insert(spelled.to_lowercase(), spelled.clone());
            match known {
                // A folder named again, spelled the same, is the one
                // folder; anything else is two names for one place.
                Some(before) if before == spelled && (!last || folder) => {}
                Some(_) => {
                    return Err(format!("the zip has `{}` twice", shown(&name)));
                }
                None if !last || folder => {
                    fs::create_dir(&path).map_err(|_| "the zip can't be unpacked".to_owned())?;
                }
                None => {}
            }
        }
        if folder {
            continue;
        }
        let executable = entry.unix_mode().is_some_and(|mode| mode & 0o111 != 0);
        let mut file = create_new(&path, executable)
            .map_err(|_| format!("the zip's `{}` can't be written", shown(&name)))?;
        let written = io::copy(&mut (&mut entry).take(budget + 1), &mut file)
            .map_err(|_| "the zip can't be unpacked".to_owned())?;
        if written > budget {
            return Err("the zip unpacks to more than 256 MiB".into());
        }
        budget -= written;
    }
    Ok(())
}

/// A file that didn't exist, `0755` if executable and `0644` otherwise;
/// no other mode bit is taken from a zip.
fn create_new(path: &Path, executable: bool) -> io::Result<File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(if executable { 0o755 } else { 0o644 });
    }
    #[cfg(not(unix))]
    let _ = executable;
    options.open(path)
}

/// An entry name as a path below the plugin's folder, by one rule on
/// every OS (TM-reg-07), or why the zip is refused.
fn parts(name: &str, folder: bool) -> Result<Vec<&str>, String> {
    let refused = |why: &str| Err(format!("the zip's `{}` {why}", shown(name)));
    let trimmed = if folder {
        name.strip_suffix(['/', '\\']).unwrap_or(name)
    } else {
        name
    };
    let parts: Vec<&str> = trimmed.split(['/', '\\']).collect();
    for part in &parts {
        if part.is_empty() || *part == "." || *part == ".." {
            return refused("isn't a path inside the plugin's folder");
        }
        if part.contains(':') || part.chars().any(char::is_control) {
            return refused("has a `:` or a control character");
        }
        if part.ends_with(['.', ' ']) {
            return refused("ends in a dot or a space");
        }
        let stem = part.split('.').next().unwrap_or(part).trim_end();
        if is_device(stem) {
            return refused("is a Windows device name");
        }
    }
    Ok(parts)
}

/// `NUL`, `CON`, `COM1` and the like, which Windows opens as devices
/// whatever follows the first dot.
fn is_device(stem: &str) -> bool {
    let stem = stem.to_ascii_lowercase();
    let numbered = |prefix: &str| {
        stem.strip_prefix(prefix)
            .is_some_and(|rest| matches!(rest.as_bytes(), [b'1'..=b'9']))
    };
    matches!(stem.as_str(), "con" | "prn" | "aux" | "nul") || numbered("com") || numbered("lpt")
}

fn shown(name: &str) -> String {
    manifest::shown(name, 80)
}

/// Tries a folder move again for [`MOVE_PATIENCE`].
fn patiently(mut step: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    let deadline = Instant::now() + MOVE_PATIENCE;
    loop {
        match step() {
            Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(100)),
            done => return done,
        }
    }
}

/// Step 5's moves: the old folder aside, the staged one in its place,
/// the old one gone. On a failure the old folder is back and nothing is
/// left staged.
pub fn swap(id: &str, root: &Path) -> Result<(), String> {
    let new = new_folder(root, id);
    let swapped = swap_from(id, root, &new);
    match swapped {
        Err(_) => {
            let _ = fs::remove_dir_all(&new);
        }
        // An update downloaded for what was there before is not one for
        // this version, which may come from another registry.
        Ok(()) => {
            let _ = fs::remove_dir_all(root.join(UPDATES).join(id));
        }
    }
    swapped
}

/// [`swap`] with the new version taken from `new`, which stays where it
/// is if the swap fails. A rename over an existing folder fails on
/// Windows, hence the detour through `.<id>.old`.
pub(super) fn swap_from(id: &str, root: &Path, new: &Path) -> Result<(), String> {
    let (installed, old) = (root.join(id), old_folder(root, id));
    let had = installed.exists();
    if had {
        let _ = fs::remove_dir_all(&old);
        patiently(|| fs::rename(&installed, &old))
            .map_err(|error| format!("the installed version couldn't be moved away: {error}"))?;
    }
    if let Err(error) = patiently(|| fs::rename(new, &installed)) {
        if had {
            let _ = patiently(|| fs::rename(&old, &installed));
        }
        return Err(format!("the new version couldn't be put in place: {error}"));
    }
    let _ = patiently(|| match fs::remove_dir_all(&old) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    });
    Ok(())
}

/// Flow 5: the plugin's folder and its waiting update are deleted.
pub fn remove(id: &str, root: &Path) -> Result<(), String> {
    let _ = fs::remove_dir_all(root.join(UPDATES).join(id));
    patiently(|| match fs::remove_dir_all(root.join(id)) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    })
    .map_err(|error| format!("its folder couldn't be deleted: {error}"))
}

/// Clears up after a swap that a crash cut short (TM-reg-11): an old
/// folder without its plugin beside it is moved back, and every other
/// leftover of an install is deleted. Does nothing while an install runs.
pub fn clear_up(root: &Path) {
    if IN_FLIGHT.load(Ordering::SeqCst) > 0 {
        return;
    }
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let leftover = |suffix: &str| {
            name.strip_prefix('.')
                .and_then(|rest| rest.strip_suffix(suffix))
                .filter(|id| manifest::is_id(id))
        };
        if let Some(id) = leftover(".old") {
            if root.join(id).exists() {
                let _ = fs::remove_dir_all(entry.path());
            } else {
                let _ = fs::rename(entry.path(), root.join(id));
            }
        } else if leftover(".new").is_some() {
            let _ = fs::remove_dir_all(entry.path());
        } else if leftover(".download").is_some() {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Spec 0024, flow 4 (steps 1 to 5 and the clearing up), flow 5 and AC3:
/// real zips, signed with a test key, through the same steps a download
/// takes. No test here contacts anything.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::tests::TempDir;
    use crate::plugins::registry::Version;
    use ring::signature::{Ed25519KeyPair, KeyPair};
    use std::collections::BTreeMap;
    use std::io::Cursor;
    use zip::write::SimpleFileOptions;

    /// One entry of a test zip, with its Unix mode as the zip records it.
    enum Entry<'a> {
        File(&'a str, &'a [u8], u32),
        Folder(&'a str, u32),
        Link(&'a str, &'a str),
    }

    /// A plain file, not executable.
    fn file<'a>(name: &'a str, text: &'a str) -> Entry<'a> {
        Entry::File(name, text.as_bytes(), 0o644)
    }

    /// A zip of `entries`, in their order, as a Unix zip tool writes it.
    fn zip_of(entries: &[Entry]) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored)
            .system(zip::System::Unix);
        for entry in entries {
            match entry {
                Entry::File(name, bytes, mode) => {
                    let options = options.external_attributes((0o100000 | mode) << 16);
                    zip.start_file(*name, options).expect("start a file");
                    zip.write_all(bytes).expect("write a file");
                }
                Entry::Folder(name, mode) => {
                    let options = options.external_attributes((0o040000 | mode) << 16);
                    zip.add_directory(*name, options).expect("add a folder");
                }
                Entry::Link(name, target) => {
                    zip.add_symlink(*name, *target, options)
                        .expect("add a link");
                }
            }
        }
        zip.finish().expect("finish the zip").into_inner()
    }

    /// A `plugin.yaml` that passes spec 0016's checks.
    fn manifest(id: &str, version: &str) -> String {
        format!("api: 1\nid: {id}\nname: Name of {id}\nversion: \"{version}\"\nrun: [./tool]\n")
    }

    /// A good zip of plugin `id` in `version`: its manifest, a program in
    /// a folder and a file at the top.
    fn plugin_zip(id: &str, version: &str) -> Vec<u8> {
        zip_of(&[
            file("plugin.yaml", &manifest(id, version)),
            Entry::Folder("bin/", 0o755),
            Entry::File("bin/tool", b"#!/bin/sh\n", 0o755),
            file("README.md", "read me\n"),
        ])
    }

    /// A registry's key pair. Only the tests ever hold a private key.
    struct Signer(Ed25519KeyPair);

    fn signer(seed: u8) -> Signer {
        Signer(Ed25519KeyPair::from_seed_unchecked(&[seed; 32]).expect("a test key"))
    }

    fn lower_hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    impl Signer {
        fn key(&self) -> PublicKey {
            PublicKey::parse(&lower_hex(self.0.public_key().as_ref())).expect("a public key")
        }

        /// The registry this key signs for.
        fn registry(&self) -> Registry {
            Registry {
                base: "https://example.org/reg".to_owned(),
                keys: vec![self.key()],
                official: false,
            }
        }

        /// What the registry's index lists for `zip` as `id` in
        /// `version`: its size, its hash, and the signature over the
        /// spec's line `tern-plugin-v1 <id> <version> <sha256>`.
        fn offers(&self, id: &str, version: &str, zip: &[u8]) -> Offered {
            let hash = digest::digest(&digest::SHA256, zip);
            let line = format!("tern-plugin-v1 {id} {version} {}", lower_hex(hash.as_ref()));
            let signature = self.0.sign(line.as_bytes());
            Offered {
                version: Version::parse(version).expect("a version"),
                api: 1,
                os: None,
                sha256: hash.as_ref().try_into().expect("32 bytes"),
                size: zip.len() as u64,
                signature: signature.as_ref().try_into().expect("64 bytes"),
            }
        }
    }

    /// Everything below `folder`: each file's bytes, `None` for a folder.
    fn held(folder: &Path) -> BTreeMap<String, Option<Vec<u8>>> {
        fn walk(folder: &Path, prefix: &str, all: &mut BTreeMap<String, Option<Vec<u8>>>) {
            for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let name = format!("{prefix}{name}");
                if entry.path().is_dir() {
                    walk(&entry.path(), &format!("{name}/"), all);
                    all.insert(name, None);
                } else {
                    all.insert(name, Some(fs::read(entry.path()).expect("read a file")));
                }
            }
        }
        let mut all = BTreeMap::new();
        walk(folder, "", &mut all);
        all
    }

    /// The names directly in `folder`, sorted.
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

    /// Plugin `id` in `version` as an earlier install left it, with a
    /// file only that version has.
    fn installed(root: &Path, id: &str, version: &str) {
        let folder = root.join(id);
        fs::create_dir_all(&folder).expect("create the plugin's folder");
        fs::write(folder.join("plugin.yaml"), manifest(id, version)).expect("write plugin.yaml");
        fs::write(folder.join(format!("only-in-{version}.txt")), version).expect("write a file");
    }

    fn text(path: PathBuf) -> String {
        fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
    }

    /// Stages `body` as `demo` from `signer`'s registry.
    fn stage_demo(
        body: &[u8],
        signer: &Signer,
        offered: &Offered,
        root: &Path,
        target: Target,
    ) -> Result<PublicKey, String> {
        let transfer = Transfer::default();
        stage_from(
            Cursor::new(body),
            &signer.registry(),
            "demo",
            offered,
            root,
            target,
            &transfer,
        )
    }

    /// A plugins folder holding `demo` 1.0 and another plugin, inside a
    /// temp dir of its own, so a write beside the plugins folder shows
    /// too.
    struct Plugins {
        dir: TempDir,
        root: PathBuf,
        before: BTreeMap<String, Option<Vec<u8>>>,
    }

    impl Plugins {
        fn new(name: &str) -> Self {
            let dir = TempDir::new(&format!("plugins-install-{name}"));
            let root = dir.path().join("plugins");
            installed(&root, "demo", "1.0");
            installed(&root, "other", "3.2");
            let before = held(dir.path());
            Self { dir, root, before }
        }

        /// AC3: "the plugins folder holds exactly what it held before,
        /// including a previously installed version of that plugin".
        #[track_caller]
        fn assert_untouched(&self, case: &str) {
            let now = held(self.dir.path());
            let paths = |held: &BTreeMap<String, Option<Vec<u8>>>| -> Vec<String> {
                held.keys().cloned().collect()
            };
            assert_eq!(
                paths(&now),
                paths(&self.before),
                "{case}: the folder holds something else"
            );
            assert!(now == self.before, "{case}: a file's contents changed");
        }

        /// A zip that must be refused as `demo` 1.1, correctly listed
        /// and signed, so only what is in it can be the reason.
        #[track_caller]
        fn refuses(&self, case: &str, zip: &[u8]) {
            let signer = signer(1);
            let offered = signer.offers("demo", "1.1", zip);
            for target in [Target::Install, Target::Update] {
                let refused = stage_demo(zip, &signer, &offered, &self.root, target);
                let reason = match refused {
                    Err(reason) => reason,
                    Ok(_) => panic!("{case} was staged for {target:?}"),
                };
                assert!(!reason.is_empty(), "{case}: no reason");
                self.assert_untouched(case);
            }
        }
    }

    /// Flow 4, steps 1 to 4 and AC2: a zip that is what its index says
    /// is unpacked to `.<id>.new`, with nothing else left beside the
    /// plugins, and the key it checked under comes back. Step 5: `swap`
    /// puts it in place.
    #[test]
    fn a_good_zip_is_staged_beside_the_plugins_and_swapped_in() {
        let dir = TempDir::new("plugins-install-fresh");
        let root = dir.path().join("plugins");
        let signer = signer(1);
        let zip = plugin_zip("demo", "1.0");
        let offered = signer.offers("demo", "1.0", &zip);

        let key = stage_demo(&zip, &signer, &offered, &root, Target::Install);
        assert_eq!(key, Ok(signer.key()));
        assert_eq!(names(&root), [".demo.new"], "what staging leaves");
        assert_eq!(names(dir.path()), ["plugins"], "nothing beside the folder");

        swap("demo", &root).expect("the swap");
        assert_eq!(names(&root), ["demo"]);
        let demo = root.join("demo");
        assert_eq!(text(demo.join("plugin.yaml")), manifest("demo", "1.0"));
        assert_eq!(text(demo.join("bin").join("tool")), "#!/bin/sh\n");
        assert_eq!(text(demo.join("README.md")), "read me\n");
        assert_eq!(names(&demo), ["README.md", "bin", "plugin.yaml"]);
    }

    /// Flow 4, step 5: until the swap the installed version is as it
    /// was; after it the new version is in place and the old one is gone,
    /// with no `.<id>.old` left. The other plugins aren't touched.
    #[test]
    fn swapping_replaces_the_installed_version_whole() {
        let plugins = Plugins::new("replace");
        let signer = signer(1);
        let zip = plugin_zip("demo", "1.1");
        let offered = signer.offers("demo", "1.1", &zip);
        let other = held(&plugins.root.join("other"));
        let demo = plugins.root.join("demo");
        let old = held(&demo);

        stage_demo(&zip, &signer, &offered, &plugins.root, Target::Install).expect("staged");
        assert_eq!(names(&plugins.root), [".demo.new", "demo", "other"]);
        assert!(held(&demo) == old, "staging touched the installed version");

        swap("demo", &plugins.root).expect("the swap");
        assert_eq!(names(&plugins.root), ["demo", "other"]);
        assert_eq!(text(demo.join("plugin.yaml")), manifest("demo", "1.1"));
        assert_eq!(names(&demo), ["README.md", "bin", "plugin.yaml"]);
        assert!(held(&plugins.root.join("other")) == other);
    }

    /// Flow 4: "each failure ending the flow ... and leaving the plugins
    /// folder as it was": a swap with nothing staged fails, and the
    /// installed version is back in its place.
    #[test]
    fn a_swap_that_fails_leaves_the_installed_version_in_place() {
        let plugins = Plugins::new("swap-fails");
        let reason = swap("demo", &plugins.root).expect_err("nothing was staged");
        assert!(!reason.is_empty());
        plugins.assert_untouched("a failed swap");
    }

    /// What an install that crashed left in `.<id>.new` is no part of
    /// the next one (flow 4, step 3: "Files are created new").
    #[test]
    fn a_stale_new_folder_is_no_part_of_the_next_install() {
        let dir = TempDir::new("plugins-install-stale");
        let root = dir.path().join("plugins");
        let stale = root.join(".demo.new");
        fs::create_dir_all(&stale).expect("create the stale folder");
        fs::write(stale.join("stale.txt"), "left behind").expect("write a file");
        fs::write(stale.join("plugin.yaml"), "left behind").expect("write a file");

        let signer = signer(1);
        let zip = plugin_zip("demo", "1.0");
        let offered = signer.offers("demo", "1.0", &zip);
        stage_demo(&zip, &signer, &offered, &root, Target::Install).expect("staged");
        assert_eq!(names(&stale), ["README.md", "bin", "plugin.yaml"]);
        assert_eq!(text(stale.join("plugin.yaml")), manifest("demo", "1.0"));
    }

    /// Flow 4 and AC4: Update "runs steps 1 to 4 only, into
    /// `<plugins>/.updates/<id>/<version>/`": the installed version is
    /// untouched, and nothing else is left behind.
    #[test]
    fn an_update_waits_in_the_updates_folder_and_leaves_the_installed_version() {
        let plugins = Plugins::new("update");
        let signer = signer(1);
        let zip = plugin_zip("demo", "1.1");
        let offered = signer.offers("demo", "1.1", &zip);

        let key = stage_demo(&zip, &signer, &offered, &plugins.root, Target::Update);
        assert_eq!(key, Ok(signer.key()));
        assert_eq!(names(&plugins.root), [".updates", "demo", "other"]);
        let waiting = plugins.root.join(UPDATES).join("demo");
        assert_eq!(names(&waiting), ["1.1"]);
        let update = waiting.join("1.1");
        assert_eq!(text(update.join("plugin.yaml")), manifest("demo", "1.1"));
        assert_eq!(text(update.join("bin").join("tool")), "#!/bin/sh\n");

        // Everything but the waiting update is as it was.
        fs::remove_dir_all(plugins.root.join(UPDATES)).expect("remove the update");
        plugins.assert_untouched("an update");
    }

    /// Model, Signatures: with more than one key for a registry (the
    /// official one, while a release moves it to its next key), the key
    /// that comes back is the one the signature checked under (AC2).
    #[test]
    fn the_key_that_comes_back_is_the_one_the_signature_checked_under() {
        let dir = TempDir::new("plugins-install-two-keys");
        let (old, new) = (signer(1), signer(2));
        let registry = Registry {
            keys: vec![old.key(), new.key()],
            ..old.registry()
        };
        let zip = plugin_zip("demo", "1.0");
        for signer in [&old, &new] {
            let offered = signer.offers("demo", "1.0", &zip);
            let key = stage_from(
                Cursor::new(&zip),
                &registry,
                "demo",
                &offered,
                dir.path(),
                Target::Install,
                &Transfer::default(),
            );
            assert_eq!(key, Ok(signer.key()));
        }
    }

    /// AC3, flow 4 step 2: "A zip whose SHA-256 differs from the
    /// index's" is refused, also when it is a perfectly good plugin.
    #[test]
    fn a_zip_whose_hash_differs_from_the_indexs_is_refused() {
        let plugins = Plugins::new("hash");
        let signer = signer(1);
        let listed = plugin_zip("demo", "1.1");
        let offered = signer.offers("demo", "1.1", &listed);
        // The same plugin with one letter of its README changed: as long
        // as the listed zip, and a zip that would unpack.
        let served = zip_of(&[
            file("plugin.yaml", &manifest("demo", "1.1")),
            Entry::Folder("bin/", 0o755),
            Entry::File("bin/tool", b"#!/bin/sh\n", 0o755),
            file("README.md", "read mE\n"),
        ]);
        assert_eq!(served.len(), listed.len());
        assert_ne!(served, listed);
        for target in [Target::Install, Target::Update] {
            let refused = stage_demo(&served, &signer, &offered, &plugins.root, target);
            assert!(refused.is_err(), "{target:?}: {refused:?}");
            plugins.assert_untouched("another hash");
        }
    }

    /// AC3, Model Signatures: a zip "whose signature was made with
    /// another key or for another ID or version" is refused, though its
    /// hash and size are the index's: the signature "can't be moved to
    /// another plugin or version".
    #[test]
    fn a_signature_by_another_key_or_for_another_id_or_version_is_refused() {
        let plugins = Plugins::new("signature");
        let (signer, stranger) = (signer(1), signer(2));
        let zip = plugin_zip("demo", "1.1");
        let good = signer.offers("demo", "1.1", &zip);
        let signed_as = |signer: &Signer, id: &str, version: &str| Offered {
            signature: signer.offers(id, version, &zip).signature,
            ..good.clone()
        };
        let other_zip = plugin_zip("demo", "1.2");
        let cases = [
            ("another key", signed_as(&stranger, "demo", "1.1")),
            ("another id", signed_as(&signer, "other", "1.1")),
            ("another version", signed_as(&signer, "demo", "1.2")),
            (
                "a version equal as a number",
                signed_as(&signer, "demo", "1.1.0"),
            ),
            (
                "another zip's hash",
                Offered {
                    signature: signer.offers("demo", "1.1", &other_zip).signature,
                    ..good.clone()
                },
            ),
            (
                "no signature",
                Offered {
                    signature: [0; 64],
                    ..good.clone()
                },
            ),
        ];
        for (case, offered) in cases {
            for target in [Target::Install, Target::Update] {
                let refused = stage_demo(&zip, &signer, &offered, &plugins.root, target);
                assert!(refused.is_err(), "{case}, {target:?}: {refused:?}");
                plugins.assert_untouched(case);
            }
        }
        // The same zip under its own signature installs: only the
        // signature was the reason.
        stage_demo(&zip, &signer, &good, &plugins.root, Target::Install).expect("staged");
    }

    /// AC3, flow 4 step 1: a zip "larger than its `size`" is refused,
    /// and a download is "at most the index's `size`": one that never
    /// ends is cut off there, not read on.
    #[test]
    fn a_download_longer_than_the_indexs_size_is_refused() {
        let plugins = Plugins::new("size");
        let signer = signer(1);
        let zip = plugin_zip("demo", "1.1");
        let good = signer.offers("demo", "1.1", &zip);

        // What is served is the listed zip with more behind it.
        let mut longer = zip.clone();
        longer.extend_from_slice(b"more");
        let refused = stage_demo(&longer, &signer, &good, &plugins.root, Target::Install);
        assert!(refused.is_err(), "{refused:?}");
        plugins.assert_untouched("more than the listed zip");

        // The index lists the served zip's own hash, and a smaller size.
        let smaller = Offered {
            size: zip.len() as u64 - 1,
            ..good.clone()
        };
        let refused = stage_demo(&zip, &signer, &smaller, &plugins.root, Target::Install);
        assert!(refused.is_err(), "{refused:?}");
        plugins.assert_untouched("a smaller size listed");

        // A body without an end: read to `size` and no further.
        struct Counted(u64);
        impl Read for Counted {
            fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
                self.0 += buffer.len() as u64;
                buffer.fill(0);
                Ok(buffer.len())
            }
        }
        let mut endless = Counted(0);
        let transfer = Transfer::default();
        let refused = stage_from(
            &mut endless,
            &signer.registry(),
            "demo",
            &good,
            &plugins.root,
            Target::Install,
            &transfer,
        );
        assert!(refused.is_err(), "{refused:?}");
        assert!(
            endless.0 <= good.size + 1024 * 1024,
            "{} bytes were read of a zip listed with {}",
            endless.0,
            good.size
        );
        plugins.assert_untouched("a download without an end");
    }

    /// Flow 4: "each failure ending the flow ... leaving the plugins
    /// folder as it was": a download that breaks off or ends early.
    #[test]
    fn a_download_that_breaks_off_or_ends_early_is_refused() {
        let plugins = Plugins::new("broken");
        let signer = signer(1);
        let zip = plugin_zip("demo", "1.1");
        let good = signer.offers("demo", "1.1", &zip);

        let half = &zip[..zip.len() / 2];
        let refused = stage_demo(half, &signer, &good, &plugins.root, Target::Install);
        assert!(refused.is_err(), "{refused:?}");
        plugins.assert_untouched("half a zip");

        struct Breaking<'a>(&'a [u8]);
        impl Read for Breaking<'_> {
            fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
                if self.0.is_empty() {
                    return Err(io::ErrorKind::ConnectionReset.into());
                }
                self.0.read(buffer)
            }
        }
        let refused = stage_from(
            Breaking(half),
            &signer.registry(),
            "demo",
            &good,
            &plugins.root,
            Target::Install,
            &Transfer::default(),
        );
        assert!(refused.is_err(), "{refused:?}");
        plugins.assert_untouched("a connection that broke");
    }

    /// Flow 4, step 1: "progress and Cancel show on the entry". A
    /// cancelled download ends the install with [`CANCELLED`] and leaves
    /// the folder as it was; a finished one counted every byte.
    #[test]
    fn cancel_ends_a_download_and_leaves_the_folder_as_it_was() {
        let plugins = Plugins::new("cancel");
        let signer = signer(1);
        let zip = plugin_zip("demo", "1.1");
        let good = signer.offers("demo", "1.1", &zip);
        let stage = |body: &mut dyn Read, transfer: &Transfer| {
            let (registry, root) = (signer.registry(), &plugins.root);
            stage_from(
                body,
                &registry,
                "demo",
                &good,
                root,
                Target::Install,
                transfer,
            )
        };

        // Cancelled before the first byte.
        let transfer = Transfer::default();
        transfer.cancelled.store(true, Ordering::Relaxed);
        let cancelled = stage(&mut Cursor::new(&zip), &transfer);
        assert_eq!(cancelled, Err(CANCELLED.to_owned()));
        plugins.assert_untouched("cancelled at once");

        // Cancelled while the zip arrives in small pieces.
        struct Slow<'a>(&'a [u8], &'a Transfer);
        impl Read for Slow<'_> {
            fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
                let piece = buffer.len().min(16);
                let read = self.0.read(&mut buffer[..piece])?;
                self.1.cancelled.store(true, Ordering::Relaxed);
                Ok(read)
            }
        }
        let transfer = Transfer::default();
        let cancelled = stage(&mut Slow(&zip, &transfer), &transfer);
        assert_eq!(cancelled, Err(CANCELLED.to_owned()));
        assert!(transfer.done.load(Ordering::Relaxed) < good.size);
        plugins.assert_untouched("cancelled halfway");

        // Not cancelled: every byte is counted.
        let transfer = Transfer::default();
        stage(&mut Cursor::new(&zip), &transfer).expect("staged");
        assert_eq!(transfer.done.load(Ordering::Relaxed), good.size);
    }

    /// AC3 and flow 4, step 3 (TM-reg-07): one rule for entry names on
    /// every OS. A zip with one such entry is refused whole, and nothing
    /// of it is written inside or outside the plugins folder.
    #[test]
    fn a_zip_with_an_entry_name_that_breaks_the_rule_is_refused() {
        let plugins = Plugins::new("names");
        let outside = plugins.dir.path().join("escaped.txt");
        let absolute = outside.to_str().expect("a UTF-8 temp dir").to_owned();
        let slashed = absolute.replace('\\', "/");
        let text = manifest("demo", "1.1");
        let names = [
            // AC3's own.
            "../x",
            "a\\..\\x",
            "NUL",
            "CON.txt",
            "/x",
            "/etc/tern-test-x",
            absolute.as_str(),
            slashed.as_str(),
            // "each part is non-empty, not `.` or `..`".
            "..\\x",
            "a/../../x",
            "a/..",
            "./x",
            "a/./x",
            "a//x",
            "\\x",
            "\\\\server\\share\\x",
            // "has no `:` and no control character".
            "C:\\x",
            "C:x",
            "a/x:stream",
            "a\u{1}b",
            "a\nb",
            "a\u{7f}b",
            // "doesn't end in a dot or a space".
            "x.",
            "x ",
            "a./x",
            "a /x",
            "...",
            // "isn't a Windows device name".
            "nul",
            "Nul.txt",
            "a/NUL",
            "con",
            "PRN",
            "aux.c",
            "COM1",
            "lpt9.log",
            "NUL.tar.gz",
        ];
        for name in names {
            let zip = zip_of(&[file("plugin.yaml", &text), file(name, "escaped")]);
            plugins.refuses(&format!("an entry {name:?}"), &zip);
            // The bad entry first: nothing after it rescues the zip.
            let zip = zip_of(&[file(name, "escaped"), file("plugin.yaml", &text)]);
            plugins.refuses(&format!("a first entry {name:?}"), &zip);
        }
        // A folder is named by the same rule.
        for name in ["../x/", "a/../", "NUL/", "x./", "C:/"] {
            let zip = zip_of(&[file("plugin.yaml", &text), Entry::Folder(name, 0o755)]);
            plugins.refuses(&format!("a folder {name:?}"), &zip);
        }
    }

    /// The rule refuses nothing a plugin needs: names with dots, dashes,
    /// spaces inside, device-like stems, and either slash.
    #[test]
    fn plain_entry_names_unpack_where_they_say() {
        let dir = TempDir::new("plugins-install-plain-names");
        let signer = signer(1);
        let zip = zip_of(&[
            file("plugin.yaml", &manifest("demo", "1.0")),
            file("a/b/c.txt", "deep"),
            file("win\\tool.exe", "backslash"),
            file(".hidden", "dot first"),
            file("two words.txt", "space inside"),
            file("console.log", "not a device"),
            file("com10.txt", "not a device"),
            file("nulls", "not a device"),
            file("v1.2..3", "dots inside"),
        ]);
        let offered = signer.offers("demo", "1.0", &zip);
        stage_demo(&zip, &signer, &offered, dir.path(), Target::Install).expect("staged");
        let new = dir.path().join(".demo.new");
        assert_eq!(text(new.join("a").join("b").join("c.txt")), "deep");
        assert_eq!(text(new.join("win").join("tool.exe")), "backslash");
        for name in [
            ".hidden",
            "two words.txt",
            "console.log",
            "com10.txt",
            "nulls",
            "v1.2..3",
        ] {
            assert!(new.join(name).is_file(), "{name} wasn't unpacked");
        }
    }

    /// AC3, flow 4 step 3: "an entry is a plain file or a folder, never
    /// a link", wherever the link points.
    #[test]
    fn a_zip_with_a_link_is_refused() {
        let plugins = Plugins::new("link");
        let text = manifest("demo", "1.1");
        for target in ["plugin.yaml", "../demo/plugin.yaml", "/etc/passwd"] {
            let zip = zip_of(&[file("plugin.yaml", &text), Entry::Link("link", target)]);
            plugins.refuses(&format!("a link to {target}"), &zip);
        }
        // A link as the folder a later file would land in.
        let zip = zip_of(&[
            file("plugin.yaml", &text),
            Entry::Link("bin", "../other"),
            file("bin/planted.txt", "through the link"),
        ]);
        plugins.refuses("a file through a link", &zip);
    }

    /// AC3, flow 4 step 3: "two names equal ignoring case refuse the
    /// zip": on Windows and macOS they are one file.
    #[test]
    fn a_zip_with_two_names_differing_only_in_case_is_refused() {
        let plugins = Plugins::new("case");
        let text = manifest("demo", "1.1");
        for (first, second) in [
            ("README.md", "readme.md"),
            ("bin/tool", "bin/Tool"),
            ("bin/tool", "BIN/tool"),
        ] {
            let zip = zip_of(&[
                file("plugin.yaml", &text),
                file(first, "one"),
                file(second, "two"),
            ]);
            plugins.refuses(&format!("{first} and {second}"), &zip);
        }
        let zip = zip_of(&[file("plugin.yaml", &text), file("Plugin.yaml", &text)]);
        plugins.refuses("plugin.yaml and Plugin.yaml", &zip);
        // A file where a folder is.
        let zip = zip_of(&[
            file("plugin.yaml", &text),
            file("bin", "a file"),
            file("BIN/tool", "in a folder"),
        ]);
        plugins.refuses("a file and a folder of one name", &zip);
    }

    /// AC3, flow 4 step 4: a zip "without `plugin.yaml`" at its top
    /// level, and "one whose manifest `id` or `version` differs from the
    /// index"; a manifest that fails spec 0016's checks is no better.
    #[test]
    fn a_zip_whose_manifest_is_missing_or_names_something_else_is_refused() {
        let plugins = Plugins::new("manifest");
        let good = manifest("demo", "1.1");
        let (other, older, newer) = (
            manifest("other", "1.1"),
            manifest("demo", "1.0"),
            manifest("demo", "1.2"),
        );
        let unversioned = "api: 1\nid: demo\nname: Demo\nrun: [./tool]\n";
        let future = "api: 2\nid: demo\nname: Demo\nversion: \"1.1\"\nrun: [./tool]\n";
        let cases = [
            ("no plugin.yaml", vec![file("README.md", "read me\n")]),
            ("an empty zip", vec![]),
            (
                "plugin.yaml in a folder only",
                vec![file("demo/plugin.yaml", &good)],
            ),
            (
                "plugin.yaml as a folder",
                vec![Entry::Folder("plugin.yaml/", 0o755)],
            ),
            ("another id", vec![file("plugin.yaml", &other)]),
            ("an older version", vec![file("plugin.yaml", &older)]),
            ("a newer version", vec![file("plugin.yaml", &newer)]),
            ("no version", vec![file("plugin.yaml", unversioned)]),
            ("another api", vec![file("plugin.yaml", future)]),
        ];
        for (case, entries) in &cases {
            plugins.refuses(case, &zip_of(entries));
        }
        // Not a zip at all, though listed and signed.
        plugins.refuses("no zip", b"api: 1\nid: demo\nversion: \"1.1\"\n");
    }

    /// Flow 4, step 4: the manifest's `version` must equal the index's.
    /// A `plugin.yaml` that writes its version without quotes, as spec
    /// 0016's sketch does (`version: 0.1.0`), names that version too:
    #[test]
    fn a_manifest_version_without_quotes_equals_the_indexs() {
        unquoted_versions_install("plugins-install-unquoted", &["0.1.0", "2", "1.5"]);
    }

    /// As above, for the versions YAML reads as a number with a dropped
    /// zero: `version: 1.0` is 1, the same version as the index's 1.0.
    #[test]
    fn a_manifest_version_yaml_reads_as_a_number_equals_the_indexs() {
        unquoted_versions_install("plugins-install-unquoted-float", &["1.0", "2.0"]);
    }

    /// An unquoted `version: 1.10` is the number 1.1 to YAML, so it can't
    /// match an index's 1.10: the zip is refused rather than installed
    /// under a version it doesn't name. The registry's pipeline requires
    /// the quotes (T-122).
    #[test]
    fn an_unquoted_version_that_yaml_reads_as_another_is_refused() {
        let dir = TempDir::new("plugins-install-unquoted-110");
        let signer = signer(1);
        let text = "api: 1\nid: demo\nname: Demo\nversion: 1.10\nrun: [./tool]\n";
        let zip = zip_of(&[file("plugin.yaml", text)]);
        let offered = signer.offers("demo", "1.10", &zip);
        let staged = stage_demo(&zip, &signer, &offered, dir.path(), Target::Install);
        assert!(staged.is_err(), "{staged:?}");
    }

    fn unquoted_versions_install(name: &str, versions: &[&str]) {
        let dir = TempDir::new(name);
        let signer = signer(1);
        for version in versions {
            let text = format!("api: 1\nid: demo\nname: Demo\nversion: {version}\nrun: [./tool]\n");
            let zip = zip_of(&[file("plugin.yaml", &text)]);
            let offered = signer.offers("demo", version, &zip);
            let staged = stage_demo(&zip, &signer, &offered, dir.path(), Target::Install);
            assert_eq!(staged, Ok(signer.key()), "version: {version}");
        }
    }

    /// Flow 4, step 3 (TM-reg-08): "at most 2,000 entries". 2,000 unpack,
    /// one more refuses the zip.
    #[test]
    fn a_zip_with_more_than_2000_entries_is_refused() {
        let numbered: Vec<String> = (0..2000).map(|ix| format!("f{ix:04}")).collect();
        let text = manifest("demo", "1.1");
        let entries = |count: usize| {
            let mut entries = vec![file("plugin.yaml", &text)];
            entries.extend(numbered[..count - 1].iter().map(|name| file(name, "")));
            entries
        };

        let plugins = Plugins::new("entries");
        plugins.refuses("2,001 entries", &zip_of(&entries(2001)));

        let zip = zip_of(&entries(2000));
        let signer = signer(1);
        let offered = signer.offers("demo", "1.1", &zip);
        stage_demo(&zip, &signer, &offered, &plugins.root, Target::Install).expect("2,000 unpack");
        assert_eq!(names(&plugins.root.join(".demo.new")).len(), 2000);
    }

    /// Flow 4, step 3 (TM-reg-08): at most 256 MiB unpacked, "counted as
    /// written": a small zip of zeros that unpacks to more is refused,
    /// and what was written of it is gone.
    #[test]
    fn a_zip_that_unpacks_to_more_than_256_mib_is_refused() {
        let text = manifest("demo", "1.1");
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .system(zip::System::Unix);
        zip.start_file("plugin.yaml", options)
            .expect("start a file");
        zip.write_all(text.as_bytes()).expect("write a file");
        // Two files that fit each, and don't together.
        let zeros = vec![0; 1024 * 1024];
        for name in ["half-a", "half-b"] {
            zip.start_file(name, options).expect("start a file");
            for _ in 0..128 {
                zip.write_all(&zeros).expect("write a file");
            }
        }
        zip.write_all(&[0]).expect("write the byte too many");
        let zip = zip.finish().expect("finish the zip").into_inner();
        assert!(zip.len() < 2 * 1024 * 1024, "the zip itself is small");

        let plugins = Plugins::new("unpacked");
        let signer = signer(1);
        let offered = signer.offers("demo", "1.1", &zip);
        let refused = stage_demo(&zip, &signer, &offered, &plugins.root, Target::Install);
        assert!(refused.is_err(), "{refused:?}");
        plugins.assert_untouched("more than 256 MiB");
    }

    /// Flow 4, step 3 and Platform notes: "On Linux a file is `0644`, or
    /// `0755` if the zip marks it executable, and a folder `0755`; no
    /// other mode bit is taken". The process's umask may take bits away,
    /// never add one.
    #[cfg(unix)]
    #[test]
    fn the_execute_bit_follows_the_zip_and_no_other_mode_bit_is_taken() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new("plugins-install-modes");
        let signer = signer(1);
        let text = manifest("demo", "1.0");
        let zip = zip_of(&[
            file("plugin.yaml", &text),
            Entry::File("tool", b"x", 0o755),
            Entry::File("owner-only", b"x", 0o700),
            Entry::File("group-runs", b"x", 0o010),
            Entry::File("setuid", b"x", 0o4755),
            Entry::File("setgid-sticky", b"x", 0o3644),
            Entry::File("world-writable", b"x", 0o666),
            Entry::File("world-writable-tool", b"x", 0o777),
            Entry::File("unreadable", b"x", 0o000),
            Entry::Folder("open/", 0o7777),
            Entry::File("open/data", b"x", 0o600),
        ]);
        let offered = signer.offers("demo", "1.0", &zip);
        stage_demo(&zip, &signer, &offered, dir.path(), Target::Install).expect("staged");
        let new = dir.path().join(".demo.new");
        let mode = |name: &str| {
            let metadata = fs::metadata(new.join(name)).expect("the entry is unpacked");
            metadata.permissions().mode() & 0o7777
        };
        for (name, expected) in [
            ("plugin.yaml", 0o644),
            ("tool", 0o755),
            ("owner-only", 0o755),
            ("group-runs", 0o755),
            ("setuid", 0o755),
            ("setgid-sticky", 0o644),
            ("world-writable", 0o644),
            ("world-writable-tool", 0o755),
            ("unreadable", 0o644),
            ("open/data", 0o644),
        ] {
            let mode = mode(name);
            assert_eq!(mode & !expected, 0, "{name} is {mode:o}, over {expected:o}");
            assert_eq!(mode & 0o700, expected & 0o700, "{name} is {mode:o}");
        }
        let folder = mode("open");
        assert_eq!(folder & 0o7000, 0, "the folder is {folder:o}");
        assert_eq!(folder & 0o700, 0o700, "the folder is {folder:o}");
    }

    /// Flow 5: Remove deletes the plugin's folder and its waiting
    /// update, and nothing else; a plugin that is already gone is no
    /// failure.
    #[test]
    fn remove_deletes_the_plugins_folder_and_its_waiting_update_only() {
        let plugins = Plugins::new("remove");
        let updates = plugins.root.join(UPDATES);
        for id in ["demo", "other"] {
            installed(&updates.join(id), "9.0", "9.0");
        }
        let other = held(&plugins.root.join("other"));

        assert_eq!(remove("demo", &plugins.root), Ok(()));
        assert_eq!(names(&plugins.root), [".updates", "other"]);
        assert_eq!(names(&updates), ["other"]);
        assert!(held(&plugins.root.join("other")) == other);
        assert!(updates.join("other").join("9.0").is_dir());

        assert_eq!(remove("demo", &plugins.root), Ok(()), "already gone");
        assert_eq!(remove("never-there", &plugins.root), Ok(()));
        assert_eq!(names(&plugins.root), [".updates", "other"]);
    }

    /// Flow 4, the clearing up (TM-reg-11): "a `.<id>.old` without `<id>`
    /// beside it is moved back; with `<id>` beside it, it is deleted, and
    /// so is any `.<id>.new` and any leftover download". Plugins and
    /// waiting updates stay. While an install is in flight nothing is
    /// touched: what looks like a crashed swap is one at work.
    ///
    /// The only test that holds an [`InFlight`], which is process-wide.
    #[test]
    fn clear_up_undoes_a_crashed_swap_and_waits_for_a_running_install() {
        let dir = TempDir::new("plugins-install-clear-up");
        let root = dir.path();
        // `back`: the crash came between the two moves.
        installed(root, "back", "1.0");
        fs::rename(root.join("back"), root.join(".back.old")).expect("move the plugin away");
        // `done`: the crash came before the old version was deleted.
        installed(root, "done", "1.0");
        fs::rename(root.join("done"), root.join(".done.old")).expect("move the plugin away");
        installed(root, "done", "1.1");
        // `staged`: the crash came before the swap.
        installed(root, "staged", "1.0");
        installed(root, ".staged.new", "1.1");
        fs::write(root.join(".staged.download"), "half a zip").expect("write a download");
        // `fresh`: a first install that never got to the swap.
        installed(root, ".fresh.new", "1.0");
        fs::write(root.join(".fresh.download"), "half a zip").expect("write a download");
        // What is no leftover.
        installed(root, "plain", "1.0");
        installed(&root.join(UPDATES).join("plain"), "1.1", "1.1");
        fs::write(root.join("notes.txt"), "the user's").expect("write a file");
        let crashed = held(root);

        let first = InFlight::begin();
        let second = InFlight::begin();
        clear_up(root);
        assert!(held(root) == crashed, "cleared up under a running install");
        drop(first);
        clear_up(root);
        assert!(held(root) == crashed, "cleared up under a running install");
        drop(second);

        clear_up(root);
        assert_eq!(
            names(root),
            [".updates", "back", "done", "notes.txt", "plain", "staged"]
        );
        let version = |id: &str| text(root.join(id).join("plugin.yaml"));
        assert_eq!(version("back"), manifest("back", "1.0"));
        assert!(root.join("back").join("only-in-1.0.txt").is_file());
        assert_eq!(version("done"), manifest("done", "1.1"));
        assert_eq!(
            names(&root.join("done")),
            ["only-in-1.1.txt", "plugin.yaml"]
        );
        assert_eq!(version("staged"), manifest("staged", "1.0"));
        let waiting = root.join(UPDATES).join("plain").join("1.1");
        assert!(
            waiting.join("plugin.yaml").is_file(),
            "a waiting update was cleared away"
        );

        // Nothing left to clear: a second look changes nothing.
        let cleared = held(root);
        clear_up(root);
        assert!(held(root) == cleared);
    }
}
