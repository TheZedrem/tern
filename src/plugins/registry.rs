//! Plugin registries (spec 0024): a static `https` site with an
//! `index.yaml` and one zip per plugin version. This module owns what a
//! registry is: its address and key, the rules for both, reading an index
//! under the spec's limits, and the requests. An index is untrusted input
//! (threat model 0006): capped, shown as plain text, and never a source
//! of URLs or paths.

use super::manifest::{self, shown};
use serde::Deserialize;
use std::cmp::Ordering;
use std::fmt;

/// The official registry's address, built in [load-bearing].
pub const OFFICIAL: &str = "https://thezedrem.github.io/tern-plugins";

/// The keys the official registry may sign with. More than one while a
/// release moves it to its next key (TM-reg-19).
const OFFICIAL_KEYS: &[&str] =
    &["32b3078c09f6276ab8a74f45acfb96af3bb6a08ef32221d07a6853001cdaf375"];

/// An index over this isn't parsed.
pub const MAX_INDEX: u64 = 1024 * 1024;
/// A zip over this isn't downloaded, whatever its index says.
pub const MAX_ZIP: u64 = 64 * 1024 * 1024;

/// How many redirects to the same host are followed.
const REDIRECTS: usize = 5;

const NAME_CHARS: usize = 64;
const DESCRIPTION_CHARS: usize = 200;

/// A registry's Ed25519 public key.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct PublicKey([u8; 32]);

impl PublicKey {
    /// A key as registries publish it: 64 hex characters.
    pub fn parse(text: &str) -> Result<Self, String> {
        hex(text.trim())
            .map(Self)
            .ok_or_else(|| "a registry's public key is 64 hex characters".to_owned())
    }

    pub fn bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Display for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

impl fmt::Debug for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PublicKey({self})")
    }
}

/// `N` bytes from `2 * N` hex characters.
fn hex<const N: usize>(text: &str) -> Option<[u8; N]> {
    let digits = text.as_bytes();
    if digits.len() != 2 * N {
        return None;
    }
    let mut bytes = [0; N];
    for (byte, pair) in bytes.iter_mut().zip(digits.chunks(2)) {
        let high = (pair[0] as char).to_digit(16)?;
        let low = (pair[1] as char).to_digit(16)?;
        *byte = (high * 16 + low) as u8;
    }
    Some(bytes)
}

/// A registry Tern may contact: where it is and what its zips must be
/// signed with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Registry {
    /// `https://host/path`, without a slash at its end.
    pub base: String,
    pub keys: Vec<PublicKey>,
    pub official: bool,
}

impl Registry {
    pub fn official() -> Self {
        Registry {
            base: OFFICIAL.to_owned(),
            keys: OFFICIAL_KEYS
                .iter()
                .filter_map(|key| PublicKey::parse(key).ok())
                .collect(),
            official: true,
        }
    }

    /// A registry the user added, from its config entry, or why it can't
    /// be used. The official address can't be added a second time: its
    /// key is Tern's, not the config's (TM-reg-20).
    pub fn added(url: &str, key: &str) -> Result<Self, String> {
        let base = base_url(url)?;
        if base == OFFICIAL {
            return Err("this is the official registry, which is built in".into());
        }
        Ok(Registry {
            base,
            keys: vec![PublicKey::parse(key)?],
            official: false,
        })
    }

    /// How the registry is named everywhere: only the built-in one is
    /// "Official"; any other is its host and path as the config has them,
    /// never a name from its own index (TM-reg-01).
    pub fn label(&self) -> String {
        if self.official {
            "Official".to_owned()
        } else {
            label(&self.base)
        }
    }

    pub fn host(&self) -> &str {
        host(&self.base)
    }

    /// Fetches and reads the registry's index. Blocks for up to the
    /// client's timeout: call it on a background thread.
    pub fn fetch(&self) -> Result<Index, String> {
        let mut body = Vec::new();
        let read = std::io::Read::read_to_end(
            &mut std::io::Read::take(self.open("index.yaml", true)?, MAX_INDEX + 1),
            &mut body,
        );
        if read.is_err() {
            return Err(format!("{}'s index couldn't be read", self.host()));
        }
        let text = String::from_utf8(body).map_err(|_| "its index isn't text".to_owned())?;
        parse_index(&text)
    }

    /// Opens `<base>/<path>` for reading. A redirect is followed only to
    /// the same host over `https`; any other fails and names where it
    /// pointed (TM-reg-03). `timed` bounds the whole request, which a
    /// large download can't keep to: that one only bounds the connect.
    pub fn open(&self, path: &str, timed: bool) -> Result<impl std::io::Read + use<>, String> {
        let host = self.host().to_owned();
        let agent = crate::http::agent(0, timed.then_some(crate::http::TIMEOUT));
        let mut url = format!("{}/{path}", self.base);
        for _ in 0..=REDIRECTS {
            let response = agent.get(&url).call().map_err(|error| match error {
                ureq::Error::StatusCode(code) => format!("{host} answered with HTTP {code}"),
                ureq::Error::Timeout(_) => format!("{host} didn't answer in time"),
                error => format!("{host} couldn't be reached: {error}"),
            })?;
            let status = response.status().as_u16();
            if status == 200 {
                return Ok(response.into_body().into_reader());
            }
            if !(300..400).contains(&status) {
                return Err(format!("{host} answered with HTTP {status}"));
            }
            let location = response
                .headers()
                .get("location")
                .and_then(|value| value.to_str().ok())
                .ok_or_else(|| format!("{host} redirects without saying where"))?;
            url = redirected(&host, location)?;
        }
        Err(format!("{host} redirects too often"))
    }
}

/// Where a redirect from `host` to `location` leads, if Tern follows it.
fn redirected(host: &str, location: &str) -> Result<String, String> {
    if location.starts_with('/') && !location.starts_with("//") {
        return Ok(format!("https://{host}{location}"));
    }
    let refused = |to: &str| format!("{host} redirects to {to}, which Tern doesn't follow");
    let target = shown(location, 200);
    let rest = location
        .strip_prefix("https://")
        .ok_or_else(|| refused(&target))?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    if !authority.eq_ignore_ascii_case(host) {
        return Err(refused(&shown(authority, 200)));
    }
    Ok(location.to_owned())
}

/// The base a registry URL stands for, or why it can't be one. ASCII
/// only, `https` only, and no user part, query or fragment, so no
/// look-alike host and no token ends up in the config (TM-reg-02, -14).
/// A URL ending in `/index.yaml` has that cut off.
pub fn base_url(url: &str) -> Result<String, String> {
    let url = url.trim();
    if !url.is_ascii() {
        return Err("a registry's URL has only ASCII characters".into());
    }
    let rest = url
        .strip_prefix("https://")
        .ok_or("a registry's URL starts with https://")?;
    if rest.contains(['?', '#']) {
        return Err("a registry's URL has no query and no fragment".into());
    }
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    if authority.contains('@') {
        return Err("a registry's URL has no user name or password".into());
    }
    let (name, port) = authority.split_once(':').unwrap_or((authority, ""));
    let plain = |part: &str| {
        !part.is_empty()
            && !part.starts_with('-')
            && !part.ends_with('-')
            && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    };
    let valid_host = name.split('.').all(plain) && name.contains('.');
    let valid_port = !authority.contains(':')
        || (!port.is_empty() && port.len() <= 5 && port.bytes().all(|b| b.is_ascii_digit()));
    if !valid_host || !valid_port {
        return Err("a registry's URL names a host like example.org".into());
    }
    let path = match path {
        "index.yaml" => "",
        path => path.strip_suffix("/index.yaml").unwrap_or(path),
    };
    let path = path.trim_end_matches('/');
    let allowed = |b: u8| b.is_ascii_alphanumeric() || b"-._~/".contains(&b);
    if !path.bytes().all(allowed) || path.split('/').any(|part| part == "." || part == "..") {
        return Err("a registry's URL has a plain path".into());
    }
    let authority = authority.to_ascii_lowercase();
    Ok(if path.is_empty() {
        format!("https://{authority}")
    } else {
        format!("https://{authority}/{path}")
    })
}

/// A base URL's host, with its port if it names one.
fn host(base: &str) -> &str {
    let rest = base.strip_prefix("https://").unwrap_or(base);
    rest.split('/').next().unwrap_or(rest)
}

/// A base URL as a registry is labelled: host and path.
pub fn label(base: &str) -> String {
    shown(base.strip_prefix("https://").unwrap_or(base), 200)
}

/// The base URLs of the registries that are on, the ones a plugin may be
/// updated from (spec 0025). An added registry whose entry isn't valid
/// is never one.
pub fn sources(registries: &crate::config::PluginRegistries) -> Vec<String> {
    let official = registries.official_on().then(|| OFFICIAL.to_owned());
    let others = registries
        .others
        .iter()
        .filter(|entry| entry.enabled)
        .filter_map(|entry| Registry::added(&entry.url, &entry.key).ok())
        .map(|registry| registry.base);
    official.into_iter().chain(others).collect()
}

/// The systems a version may name in `os`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    Linux,
    Windows,
    Macos,
}

impl Os {
    pub fn current() -> Self {
        if cfg!(windows) {
            Os::Windows
        } else if cfg!(target_os = "macos") {
            Os::Macos
        } else {
            Os::Linux
        }
    }

    fn named(name: &str) -> Option<Self> {
        match name {
            "linux" => Some(Os::Linux),
            "windows" => Some(Os::Windows),
            "macos" => Some(Os::Macos),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Os::Linux => "Linux",
            Os::Windows => "Windows",
            Os::Macos => "macOS",
        }
    }
}

/// A plugin version: one to three numbers joined by dots, compared number
/// by number, so `1.10` is higher than `1.9` and `1.4` equals `1.4.0`.
/// The text is kept as written, because a zip's address and its signature
/// use it.
#[derive(Clone, Debug)]
pub struct Version {
    numbers: [u32; 3],
    text: String,
}

impl Version {
    pub fn parse(text: &str) -> Option<Self> {
        let mut numbers = [0; 3];
        let mut parts = text.split('.');
        for (ix, number) in numbers.iter_mut().enumerate() {
            let Some(part) = parts.next() else {
                if ix == 0 {
                    return None;
                }
                break;
            };
            // `u32::from_str` takes a leading `+`; a version doesn't.
            if part.is_empty() || part.len() > 9 || !part.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            *number = part.parse().ok()?;
        }
        parts.next().is_none().then(|| Version {
            numbers,
            text: text.to_owned(),
        })
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }
}

impl PartialEq for Version {
    fn eq(&self, other: &Self) -> bool {
        self.numbers == other.numbers
    }
}

impl Eq for Version {}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        self.numbers.cmp(&other.numbers)
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

/// One version of a plugin as its registry offers it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offered {
    pub version: Version,
    pub api: u32,
    /// `None`: every OS.
    pub os: Option<Vec<Os>>,
    pub sha256: [u8; 32],
    pub size: u64,
    pub signature: [u8; 64],
}

/// Why none of a plugin's versions can be installed here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unoffered {
    NewerTern,
    OtherOs,
}

impl Unoffered {
    pub fn reason(self, os: Os) -> String {
        match self {
            Unoffered::NewerTern => "needs a newer Tern".to_owned(),
            Unoffered::OtherOs => format!("not for {}", os.name()),
        }
    }
}

/// A plugin in a registry's index. Its texts are cleaned for showing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    pub id: String,
    pub name: String,
    pub description: String,
    pub author: String,
    pub versions: Vec<Offered>,
}

impl Listed {
    /// The version to install: the highest one whose `api` Tern speaks
    /// and whose `os` includes this one.
    pub fn offered(&self, os: Os, api: u32) -> Result<&Offered, Unoffered> {
        let here = |version: &&Offered| version.os.as_ref().is_none_or(|list| list.contains(&os));
        self.versions
            .iter()
            .filter(here)
            .filter(|version| version.api == api)
            .max_by(|a, b| a.version.cmp(&b.version))
            .ok_or(if self.versions.iter().any(|version| here(&version)) {
                Unoffered::NewerTern
            } else {
                Unoffered::OtherOs
            })
    }
}

/// A registry's index, read and checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Index {
    /// The registry's own name for itself: shown beside its label, never
    /// in its place.
    pub name: String,
    pub plugins: Vec<Listed>,
}

/// YAML may read a text as a number or a truth value.
#[derive(Deserialize)]
#[serde(untagged)]
enum Text {
    Words(String),
    Integer(i64),
    Float(f64),
    Bool(bool),
}

impl Text {
    fn shown(self, max: usize) -> String {
        match self {
            Text::Words(text) => shown(&text, max),
            Text::Integer(number) => number.to_string(),
            Text::Float(number) => number.to_string(),
            Text::Bool(value) => value.to_string(),
        }
    }
}

/// A version must be written as text or a whole number: YAML reads an
/// unquoted `1.10` as the number 1.1, which names another zip.
#[derive(Deserialize)]
#[serde(untagged)]
enum VersionText {
    Quoted(String),
    Whole(u32),
}

#[derive(Deserialize)]
struct RawIndex {
    #[serde(default)]
    name: Option<Text>,
    #[serde(default)]
    plugins: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
struct RawPlugin {
    id: String,
    name: Text,
    #[serde(default)]
    description: Option<Text>,
    #[serde(default)]
    author: Option<Text>,
    #[serde(default)]
    versions: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
struct RawVersion {
    version: VersionText,
    api: u32,
    #[serde(default)]
    os: Option<Vec<String>>,
    sha256: String,
    size: u64,
    signature: String,
}

/// The index in `text`, or why the whole registry is unusable. An entry
/// that breaks a rule is left out and the rest still lists: a plugin
/// whose ID isn't one or is listed twice, and a version that isn't one,
/// is listed twice, or lacks a well-formed `sha256`, `size` or
/// `signature` (TM-reg-12).
pub fn parse_index(text: &str) -> Result<Index, String> {
    if text.len() as u64 > MAX_INDEX {
        return Err("its index is larger than 1 MiB".into());
    }
    #[derive(Deserialize)]
    struct Numbered {
        registry: u32,
    }
    let invalid = |_| "its index can't be read".to_owned();
    let Numbered { registry } = serde_saphyr::from_str(text).map_err(invalid)?;
    if registry != 1 {
        return Err(format!(
            "it is a registry of format {registry}; this Tern reads format 1"
        ));
    }
    let raw: RawIndex = serde_saphyr::from_str(text).map_err(invalid)?;

    let mut plugins: Vec<Listed> = Vec::new();
    let mut twice: Vec<String> = Vec::new();
    for entry in raw.plugins {
        let Ok(plugin) = serde_json::from_value::<RawPlugin>(entry) else {
            continue;
        };
        if !manifest::is_id(&plugin.id) {
            continue;
        }
        if plugins.iter().any(|listed| listed.id == plugin.id) {
            twice.push(plugin.id);
            continue;
        }
        let name = plugin.name.shown(NAME_CHARS);
        let versions = versions(plugin.versions);
        if name.is_empty() || versions.is_empty() {
            continue;
        }
        let optional =
            |text: Option<Text>, max| text.map(|text| text.shown(max)).unwrap_or_default();
        plugins.push(Listed {
            id: plugin.id,
            name,
            description: optional(plugin.description, DESCRIPTION_CHARS),
            author: optional(plugin.author, NAME_CHARS),
            versions,
        });
    }
    plugins.retain(|plugin| !twice.contains(&plugin.id));
    Ok(Index {
        name: raw
            .name
            .map(|name| name.shown(NAME_CHARS))
            .unwrap_or_default(),
        plugins,
    })
}

/// The well-formed versions among `entries`, none of them twice.
fn versions(entries: Vec<serde_json::Value>) -> Vec<Offered> {
    let mut versions: Vec<Offered> = Vec::new();
    let mut twice: Vec<Version> = Vec::new();
    for entry in entries {
        let Ok(raw) = serde_json::from_value::<RawVersion>(entry) else {
            continue;
        };
        let text = match raw.version {
            VersionText::Quoted(text) => text,
            VersionText::Whole(number) => number.to_string(),
        };
        let (Some(version), Some(sha256), Some(signature)) =
            (Version::parse(&text), hex(&raw.sha256), hex(&raw.signature))
        else {
            continue;
        };
        if raw.size == 0 || raw.size > MAX_ZIP {
            continue;
        }
        if versions.iter().any(|listed| listed.version == version) {
            twice.push(version);
            continue;
        }
        versions.push(Offered {
            version,
            api: raw.api,
            os: raw
                .os
                .map(|names| names.iter().filter_map(|name| Os::named(name)).collect()),
            sha256,
            size: raw.size,
            signature,
        });
    }
    versions.retain(|offered| !twice.contains(&offered.version));
    versions
}

/// Spec 0024, Model, and AC6, AC7 and AC9: what a registry's address, an
/// index and a version must look like, and which version is offered. No
/// test here contacts anything.
#[cfg(test)]
mod tests {
    use super::*;

    /// 64 and 128 hex characters, as an index writes a hash and a
    /// signature.
    const SHA: &str = "9f2c1e0b7a6d5c4b3a29181706f5e4d3c2b1a0998877665544332211ffeeddcc";
    const SIGNATURE: &str = "5d0e9f2c1e0b7a6d5c4b3a29181706f5e4d3c2b1a0998877665544332211ffee\
                             00112233445566778899aabbccddeeff0123456789abcdef0123456789abcdef";

    /// A well-formed version entry, with `more` as further keys.
    fn version(version: &str, more: &str) -> String {
        format!(
            "      - {{ version: \"{version}\", sha256: {SHA}, size: 18231, \
             signature: {SIGNATURE}, {more} }}\n"
        )
    }

    /// Version `version` for API 1 and every OS.
    fn plain(version: &str) -> String {
        self::version(version, "api: 1")
    }

    /// Plugin `id` with `versions` as its version entries.
    fn plugin(id: &str, versions: &str) -> String {
        format!("  - id: \"{id}\"\n    name: Name of plugin\n    versions:\n{versions}")
    }

    fn index(plugins: &str) -> String {
        format!("registry: 1\nname: Test registry\nplugins:\n{plugins}")
    }

    fn parsed(text: &str) -> Index {
        parse_index(text).unwrap_or_else(|reason| panic!("{reason}:\n{text}"))
    }

    /// The IDs an index lists, in its order.
    fn ids(index: &Index) -> Vec<&str> {
        index
            .plugins
            .iter()
            .map(|plugin| plugin.id.as_str())
            .collect()
    }

    /// The versions of the index's first plugin, as written.
    fn versions(index: &Index) -> Vec<&str> {
        let plugin = index.plugins.first().expect("a plugin is listed");
        let versions = plugin.versions.iter();
        versions.map(|offered| offered.version.as_str()).collect()
    }

    /// The one plugin of an index with these version entries.
    fn listed(versions: &str) -> Listed {
        let index = parsed(&index(&plugin("demo", versions)));
        index.plugins.into_iter().next().expect("demo is listed")
    }

    fn v(text: &str) -> Version {
        Version::parse(text).unwrap_or_else(|| panic!("{text} is a version"))
    }

    /// Model, the index: the spec's sketch, with whole hashes, lists
    /// what it says.
    #[test]
    fn the_specs_index_lists_what_it_says() {
        let text = format!(
            "registry: 1\n\
             name: Tern plugins\n\
             plugins:\n  \
               - id: docker\n    \
                 name: Docker\n    \
                 description: Containers and Compose projects in the sidebar\n    \
                 author: TheZedrem\n    \
                 versions:\n      \
                   - version: \"1.4\"\n        \
                     api: 1\n        \
                     os: [linux, windows]        # missing: every OS\n        \
                     sha256: {SHA}\n        \
                     size: 18231\n        \
                     signature: {SIGNATURE}\n"
        );
        let index = parsed(&text);
        assert_eq!(index.name, "Tern plugins");
        assert_eq!(ids(&index), ["docker"]);
        let docker = &index.plugins[0];
        assert_eq!(docker.name, "Docker");
        assert_eq!(
            docker.description,
            "Containers and Compose projects in the sidebar"
        );
        assert_eq!(docker.author, "TheZedrem");
        assert_eq!(docker.versions.len(), 1);
        let offered = &docker.versions[0];
        assert_eq!(offered.version.as_str(), "1.4");
        assert_eq!(offered.api, 1);
        assert_eq!(offered.os, Some(vec![Os::Linux, Os::Windows]));
        assert_eq!(offered.size, 18231);
        let hex = |bytes: &[u8]| -> String { bytes.iter().map(|b| format!("{b:02x}")).collect() };
        assert_eq!(hex(&offered.sha256), SHA);
        assert_eq!(hex(&offered.signature), SIGNATURE);

        // "missing: every OS"; description and author are optional.
        let bare = listed(&plain("1.4"));
        assert_eq!(bare.versions[0].os, None);
        assert_eq!((bare.description.as_str(), bare.author.as_str()), ("", ""));
    }

    /// Model and AC6: "An unknown `registry` number makes the whole
    /// registry unusable, with the reason", whatever else it holds: a
    /// later format may have any shape.
    #[test]
    fn an_unknown_registry_number_makes_the_registry_unusable() {
        let good = index(&plugin("demo", &plain("1.0")));
        assert!(parse_index(&good).is_ok());
        for number in ["2", "0", "99"] {
            let same_shape = good.replace("registry: 1", &format!("registry: {number}"));
            let reason = parse_index(&same_shape).expect_err(number);
            assert!(reason.contains(number), "{number}: {reason}");
        }
        let other_shape = "registry: 2\nplugins: { docker: { latest: 1.4 } }\n";
        assert!(parse_index(other_shape).is_err());
        let unnumbered = good.replace("registry: 1\n", "");
        assert!(parse_index(&unnumbered).is_err());
    }

    /// Flow 1: a registry whose index is "unreadable" shows the reason;
    /// it never panics.
    #[test]
    fn an_unreadable_index_is_a_reason() {
        for text in [
            "",
            "just text",
            "registry: 1\nplugins: {oops\n",
            "- registry: 1\n",
            "<!DOCTYPE html><html><body>404</body></html>",
            "registry: 1\nplugins: docker\n",
        ] {
            let reason = parse_index(text).expect_err(text);
            assert!(!reason.is_empty(), "no reason for {text:?}");
        }
        // An index that lists nothing is no failure.
        assert_eq!(ids(&parsed("registry: 1\n")), [""; 0]);
        assert_eq!(ids(&parsed("registry: 1\nplugins: []\n")), [""; 0]);
    }

    /// Model and AC6: "An index over 1 MiB is not parsed"; one of
    /// exactly 1 MiB isn't over.
    #[test]
    fn an_index_over_1_mib_is_not_parsed() {
        let padded = |bytes: usize| {
            let mut text = index(&plugin("demo", &plain("1.0")));
            text.push('#');
            text.push_str(&"x".repeat(bytes - text.len() - 1));
            text.push('\n');
            assert_eq!(text.len(), bytes);
            text
        };
        assert_eq!(ids(&parsed(&padded(1024 * 1024))), ["demo"]);
        let reason = parse_index(&padded(1024 * 1024 + 1)).expect_err("over 1 MiB");
        assert!(reason.contains("1 MiB"), "{reason}");
        // Far over, and no YAML at all: still only that reason.
        let reason = parse_index(&"{".repeat(4 * 1024 * 1024)).expect_err("over 1 MiB");
        assert!(reason.contains("1 MiB"), "{reason}");
    }

    /// Model and AC9: "IDs follow spec 0016's rule ... an entry that
    /// breaks either rule is left out": "an entry with the ID `../x` ...
    /// isn't listed", and the rest still is.
    #[test]
    fn a_plugin_whose_id_breaks_the_rule_is_left_out() {
        let long = "x".repeat(65);
        let bad = [
            "../x",
            "..",
            "a/b",
            "a\\\\b",
            "Docker",
            "a b",
            "a.b",
            "",
            ".hidden",
            "d\u{f6}cker",
            long.as_str(),
        ];
        let mut plugins = plugin("first", &plain("1.0"));
        for id in bad {
            plugins.push_str(&plugin(id, &plain("1.0")));
        }
        plugins.push_str(&plugin("my-plugin_2", &plain("1.0")));
        plugins.push_str(&plugin(&"x".repeat(64), &plain("1.0")));
        let index = parsed(&index(&plugins));
        assert_eq!(ids(&index), ["first", "my-plugin_2", &"x".repeat(64)]);
    }

    /// Model and AC9: "a version is one to three numbers joined by dots
    /// ... an entry that breaks either rule is left out": "the version
    /// `1.0-beta` isn't listed", beside a good one or alone.
    #[test]
    fn a_version_that_is_not_one_to_three_numbers_is_left_out() {
        let bad = [
            "1.0-beta", "1.2.3.4", "v1", "1..2", ".1", "1.", "", "-1", "+1", "1.0 ", " 1.0", "1,0",
            "1.x", "1e3", "0x10", "1.0.0.0", "latest", "../x", "1/2",
        ];
        for version in bad {
            let beside = listed(&(plain(version) + &plain("2.0")));
            let kept: Vec<&str> = beside.versions.iter().map(|v| v.version.as_str()).collect();
            assert_eq!(kept, ["2.0"], "{version:?} beside a good version");

            let alone = parsed(&index(&plugin("demo", &plain(version))));
            let offered = alone.plugins.iter().flat_map(|plugin| &plugin.versions);
            assert_eq!(offered.count(), 0, "{version:?} alone is listed");
        }
        let good = ["1", "1.4", "1.4.2", "0.0.1", "10.20.30", "0"];
        let entries: String = good.iter().map(|version| plain(version)).collect();
        assert_eq!(versions(&parsed(&index(&plugin("demo", &entries)))), good);
    }

    /// Model (TM-reg-12): "a version listed twice, and a plugin whose ID
    /// is listed twice" are left out: neither listing is the real one.
    #[test]
    fn a_version_or_an_id_listed_twice_is_left_out() {
        let twice = plain("1.0") + &plain("1.1") + &plain("1.0");
        assert_eq!(versions(&parsed(&index(&plugin("demo", &twice)))), ["1.1"]);

        let plugins = plugin("twin", &plain("1.0"))
            + &plugin("single", &plain("1.0"))
            + &plugin("twin", &plain("9.0"))
            + &plugin("last", &plain("1.0"));
        assert_eq!(ids(&parsed(&index(&plugins))), ["single", "last"]);
    }

    /// Model: "a version whose `sha256`, `size` or `signature` is missing
    /// or malformed" is left out; the version beside it still lists.
    #[test]
    fn a_version_without_a_well_formed_hash_size_or_signature_is_left_out() {
        let entry = |sha256: &str, size: &str, signature: &str| {
            format!("      - {{ version: \"1.0\", api: 1, {sha256} {size} {signature} }}\n")
        };
        let sha256 = format!("sha256: {SHA},");
        let size = "size: 18231,";
        let signature = format!("signature: {SIGNATURE},");
        let good = entry(&sha256, size, &signature);
        assert_eq!(versions(&parsed(&index(&plugin("demo", &good)))), ["1.0"]);

        let with_sha = |sha: &str| entry(&format!("sha256: \"{sha}\","), size, &signature);
        let with_size = |written: &str| entry(&sha256, &format!("size: {written},"), &signature);
        let with_signature =
            |written: &str| entry(&sha256, size, &format!("signature: \"{written}\","));
        let bad = [
            ("no sha256", entry("", size, &signature)),
            ("a short sha256", with_sha(&SHA[1..])),
            ("a long sha256", with_sha(&format!("{SHA}0"))),
            ("a sha256 that isn't hex", with_sha(&SHA.replace('9', "g"))),
            ("an empty sha256", with_sha("")),
            ("a sha256 with 0x", with_sha(&format!("0x{}", &SHA[2..]))),
            ("no size", entry(&sha256, "", &signature)),
            ("a negative size", with_size("-1")),
            ("a size that is text", with_size("large")),
            ("a size with a fraction", with_size("1.5")),
            ("a size over 64 MiB", with_size("67108865")),
            ("no signature", entry(&sha256, size, "")),
            ("a short signature", with_signature(&SIGNATURE[1..])),
            ("a long signature", with_signature(&format!("{SIGNATURE}0"))),
            (
                "a signature that isn't hex",
                with_signature(&SIGNATURE.replace('5', "z")),
            ),
            ("a hash as the signature", with_signature(SHA)),
        ];
        for (case, entry) in bad {
            let entries = entry + &plain("2.0");
            let index = parsed(&index(&plugin("demo", &entries)));
            assert_eq!(versions(&index), ["2.0"], "{case}");
        }
        // 64 MiB itself is the most a zip may be (flow 4, step 1).
        let most = with_size("67108864");
        assert_eq!(versions(&parsed(&index(&plugin("demo", &most)))), ["1.0"]);
    }

    /// One entry that can't be read doesn't take the rest of the index
    /// with it (TM-reg-12).
    #[test]
    fn an_entry_of_another_shape_is_left_out_alone() {
        let plugins = "  - just text\n  - [a, list]\n  - { name: No ID }\n".to_owned()
            + "  - { id: unnamed, versions: [] }\n"
            + &plugin("demo", &("      - text\n".to_owned() + &plain("1.0")));
        let index = parsed(&index(&plugins));
        assert_eq!(ids(&index), ["demo"]);
        assert_eq!(versions(&index), ["1.0"]);
    }

    /// Model and AC9: "Every text is shown by spec 0016's untrusted-text
    /// rules, capped at 64 characters (description: 200)": escape
    /// sequences and control characters never reach the screen.
    #[test]
    fn an_indexs_texts_are_plain_and_capped() {
        let long = "x".repeat(300);
        let text = format!(
            "registry: 1\n\
             name: \"Reg\\e[31mistry\\a {long}\"\n\
             plugins:\n  \
               - id: demo\n    \
                 name: \"De\\e[2Jmo\\b\\u202E {long}\"\n    \
                 description: \"\\e]0;spoof\\a line one\\nline two\\r\\n\\t{long}\"\n    \
                 author: \"\\u009b31mSome\\u0000one\\u200B {long}\"\n    \
                 versions:\n{}",
            plain("1.0")
        );
        let index = parsed(&text);
        let demo = &index.plugins[0];
        for (text, cap) in [
            (&index.name, 64),
            (&demo.name, 64),
            (&demo.description, 200),
            (&demo.author, 64),
        ] {
            assert_eq!(text.chars().count(), cap, "{text:?}");
            assert!(
                !text
                    .chars()
                    .any(|c| c.is_control() || c == '\u{202E}' || c == '\u{200B}'),
                "{text:?} isn't plain"
            );
        }
        assert!(demo.description.contains("line one line two"), "{demo:?}");

        // A text of exactly the cap is whole.
        let exact = format!(
            "registry: 1\nplugins:\n  - id: demo\n    name: {}\n    description: {}\n    \
             versions:\n{}",
            "n".repeat(64),
            "d".repeat(200),
            plain("1.0")
        );
        let index = parsed(&exact);
        assert_eq!(index.plugins[0].name, "n".repeat(64));
        assert_eq!(index.plugins[0].description, "d".repeat(200));
    }

    /// Model: a version "is compared number by number", so `1.10` is
    /// higher than `1.9`; its text stays as written, since the zip's
    /// address and the signature use it.
    #[test]
    fn versions_compare_number_by_number() {
        let ascending = [
            "0.9", "1", "1.0.1", "1.2", "1.9", "1.10", "1.10.1", "2", "10.0",
        ];
        for pair in ascending.windows(2) {
            assert!(v(pair[0]) < v(pair[1]), "{} < {}", pair[0], pair[1]);
            assert!(v(pair[1]) > v(pair[0]), "{} > {}", pair[1], pair[0]);
        }
        assert!(v("1.2.10") > v("1.2.9"));
        assert!(v("2.0") > v("1.99.99"));
        for text in ["1.10", "1.4.0", "01.2"] {
            assert_eq!(v(text).as_str(), text);
            assert_eq!(v(text).to_string(), text);
        }
    }

    /// Model, the offered version, and AC6: "its highest one whose `api`
    /// Tern speaks and whose `os` includes this OS", wherever the index
    /// lists it.
    #[test]
    fn the_offered_version_is_the_highest_for_this_api_and_os() {
        let offered = |plugin: &Listed, os| {
            let offered = plugin.offered(os, 1);
            offered.map(|offered| offered.version.as_str().to_owned())
        };
        let every_os = [Os::Linux, Os::Windows, Os::Macos];

        let unordered = listed(&(plain("1.9") + &plain("1.10") + &plain("1.2")));
        for os in every_os {
            assert_eq!(offered(&unordered, os), Ok("1.10".to_owned()));
        }

        // AC6: "A version with `api: 2` ... is never offered".
        let newer_api = listed(&(plain("1.4") + &version("2.0", "api: 2")));
        for os in every_os {
            assert_eq!(offered(&newer_api, os), Ok("1.4".to_owned()));
        }

        // AC6: a version "without this OS in `os` is never offered".
        let per_os = listed(
            &(version("1.4", "api: 1, os: [linux]")
                + &version("1.5", "api: 1, os: [windows]")
                + &version("1.3", "api: 1, os: [linux, windows]")),
        );
        assert_eq!(offered(&per_os, Os::Linux), Ok("1.4".to_owned()));
        assert_eq!(offered(&per_os, Os::Windows), Ok("1.5".to_owned()));
        assert!(offered(&per_os, Os::Macos).is_err());

        // Both rules at once: the highest version fails one, the next
        // the other.
        let mixed = listed(
            &(version("3.0", "api: 2")
                + &version("2.0", "api: 1, os: [windows]")
                + &version("1.0", "api: 1, os: [linux, macos]")
                + &version("0.9", "api: 1")),
        );
        assert_eq!(offered(&mixed, Os::Linux), Ok("1.0".to_owned()));
        assert_eq!(offered(&mixed, Os::Macos), Ok("1.0".to_owned()));
        assert_eq!(offered(&mixed, Os::Windows), Ok("2.0".to_owned()));

        // An OS Tern doesn't know is not this OS.
        let elsewhere = listed(&version("1.0", "api: 1, os: [plan9]"));
        for os in every_os {
            assert!(offered(&elsewhere, os).is_err(), "{os:?}");
        }
    }

    /// Model and AC6: "A plugin with none is listed greyed out with the
    /// reason (\"needs a newer Tern\", \"not for Windows\")".
    #[test]
    fn a_plugin_with_no_version_for_here_says_why() {
        // `listed` panics if the plugin isn't in the index at all.
        let newer = listed(&(version("2.0", "api: 2") + &version("3.0", "api: 3")));
        let why = newer.offered(Os::Windows, 1).expect_err("no version");
        assert_eq!(why.reason(Os::Windows), "needs a newer Tern");

        let linux_only = listed(&version("1.0", "api: 1, os: [linux]"));
        assert!(linux_only.offered(Os::Linux, 1).is_ok());
        let why = linux_only.offered(Os::Windows, 1).expect_err("no version");
        assert_eq!(why.reason(Os::Windows), "not for Windows");
        let why = linux_only.offered(Os::Macos, 1).expect_err("no version");
        assert_eq!(why.reason(Os::Macos), "not for macOS");

        // A newer Tern wouldn't help where no version is for this OS.
        let neither = listed(&version("2.0", "api: 2, os: [linux]"));
        let why = neither.offered(Os::Windows, 1).expect_err("no version");
        assert_eq!(why.reason(Os::Windows), "not for Windows");
        let why = neither.offered(Os::Linux, 1).expect_err("no version");
        assert_eq!(why.reason(Os::Linux), "needs a newer Tern");
    }

    /// Model and AC7: "One ending in `/index.yaml` has that cut off;
    /// anything else is taken as the base": "Adding
    /// `https://example.org/reg/index.yaml` and `https://example.org/reg`
    /// both save `https://example.org/reg`".
    #[test]
    fn both_spellings_of_a_registry_url_are_the_same_base() {
        for (url, base) in [
            (
                "https://example.org/reg/index.yaml",
                "https://example.org/reg",
            ),
            ("https://example.org/reg", "https://example.org/reg"),
            ("https://example.org/reg/", "https://example.org/reg"),
            ("  https://example.org/reg\n", "https://example.org/reg"),
            ("https://example.org/index.yaml", "https://example.org"),
            ("https://example.org", "https://example.org"),
            (
                "https://example.org/a/b-c/d_e",
                "https://example.org/a/b-c/d_e",
            ),
            (
                "https://thezedrem.github.io/tern-plugins/",
                "https://thezedrem.github.io/tern-plugins",
            ),
        ] {
            assert_eq!(base_url(url), Ok(base.to_owned()), "{url}");
        }
    }

    /// Model: only a URL "ending in `/index.yaml`" has that cut off;
    /// "anything else is taken as the base", also a last part that only
    /// ends in those letters.
    #[test]
    fn only_a_last_part_that_is_index_yaml_is_cut_off() {
        for url in [
            "https://example.org/reg/myindex.yaml",
            "https://example.org/reg/old-index.yaml",
            "https://example.org/reg.index.yaml",
        ] {
            assert_eq!(base_url(url), Ok(url.to_owned()));
        }
    }

    /// Model and AC7 (TM-reg-02, -14): "`https` only", "ASCII only, with
    /// no user part, query or fragment": "an `http://` URL, one with a
    /// user part or a query, one with a non-ASCII host ... are each
    /// refused with the reason".
    #[test]
    fn a_registry_url_that_breaks_the_rules_is_refused_with_the_reason() {
        for url in [
            "http://example.org/reg",
            "HTTP://example.org/reg",
            "ftp://example.org/reg",
            "file:///etc/passwd",
            "example.org/reg",
            "//example.org/reg",
            "",
            "https://",
            "https:///reg",
            "https://user@example.org/reg",
            "https://user:secret@example.org/reg",
            "https://example.org@evil.example/reg",
            "https://example.org/reg?token=secret",
            "https://example.org/reg/index.yaml?v=2",
            "https://example.org?x",
            "https://example.org/reg#top",
            "https://ex\u{e4}mple.org/reg",
            // Cyrillic letters that look like Latin ones.
            "https://\u{435}\u{445}\u{430}mple.org/reg",
            "https://example.org/r\u{e9}g",
            "https://example.org/reg/../other",
            "https://example.org/a b",
        ] {
            let reason = base_url(url).expect_err(url);
            assert!(!reason.is_empty(), "no reason for {url:?}");
        }
    }

    /// Model and AC7: a registry the user adds needs its public key, "64
    /// hex characters": "a key that isn't 64 hex characters" is "refused
    /// with the reason". The official registry is "built in and not in
    /// `others`".
    #[test]
    fn an_added_registry_needs_a_url_and_a_key_of_64_hex_characters() {
        let key = SHA;
        let added = Registry::added("https://example.org/reg/index.yaml", key).expect("usable");
        assert_eq!(added.base, "https://example.org/reg");
        assert!(!added.official);
        assert_eq!(added.keys.len(), 1);
        assert_eq!(added.keys[0].to_string(), key);

        let not_hex = key.replace('9', "g");
        for bad in [
            "",
            &key[1..],
            &format!("{key}0"),
            not_hex.as_str(),
            SIGNATURE,
            "3b6a\u{2026}",
        ] {
            let reason = Registry::added("https://example.org/reg", bad).expect_err(bad);
            assert!(!reason.is_empty(), "no reason for the key {bad:?}");
            assert!(PublicKey::parse(bad).is_err(), "{bad:?}");
        }
        assert!(Registry::added("http://example.org/reg", key).is_err());

        for official in [
            "https://thezedrem.github.io/tern-plugins/",
            "https://thezedrem.github.io/tern-plugins",
            "https://thezedrem.github.io/tern-plugins/index.yaml",
            "https://TheZedrem.GitHub.io/tern-plugins",
        ] {
            assert!(Registry::added(official, key).is_err(), "{official}");
        }
    }

    /// Model, Naming registries (TM-reg-01): "only the built-in URL is
    /// labelled \"Official\". A registry the user added is labelled by
    /// its host and path". The official one is the spec's URL and has a
    /// key to check with.
    #[test]
    fn only_the_built_in_registry_is_labelled_official() {
        let official = Registry::official();
        assert!(official.official);
        assert_eq!(official.label(), "Official");
        assert_eq!(
            base_url("https://thezedrem.github.io/tern-plugins/"),
            Ok(official.base.clone())
        );
        assert_eq!(official.host(), "thezedrem.github.io");
        assert!(!official.keys.is_empty(), "nothing could be checked");

        let added = Registry::added("https://example.org/tern/Official/index.yaml", SHA);
        let added = added.expect("usable");
        assert_eq!(added.label(), "example.org/tern/Official");
        assert_eq!(added.host(), "example.org");
        assert_eq!(label("https://example.org"), "example.org");
    }

    /// Model and AC7 (TM-reg-03): "A redirect is followed only to the
    /// same host over `https`".
    #[test]
    fn a_redirect_to_the_same_host_over_https_is_followed() {
        for (location, url) in [
            (
                "https://example.org/moved/index.yaml",
                "https://example.org/moved/index.yaml",
            ),
            ("/moved/index.yaml", "https://example.org/moved/index.yaml"),
            ("https://EXAMPLE.org/moved", "https://EXAMPLE.org/moved"),
        ] {
            assert_eq!(redirected("example.org", location), Ok(url.to_owned()));
        }
    }

    /// Model and AC7 (TM-reg-03): "any other fails and names the host it
    /// pointed to": "A redirect to another host fails and names that
    /// host".
    #[test]
    fn a_redirect_elsewhere_fails_and_names_where_it_pointed() {
        for (location, named) in [
            ("https://evil.example/index.yaml", "evil.example"),
            ("https://evil.example", "evil.example"),
            ("//evil.example/index.yaml", "evil.example"),
            (
                "https://example.org@evil.example/index.yaml",
                "evil.example",
            ),
            (
                "https://example.org.evil.example/x",
                "example.org.evil.example",
            ),
            ("https://evil.example?https://example.org/", "evil.example"),
            ("https://evil.example#example.org", "evil.example"),
            ("https://example.org:8443/index.yaml", "example.org:8443"),
            // The same host without TLS is elsewhere too.
            ("http://example.org/index.yaml", "http://example.org"),
            ("ftp://example.org/index.yaml", "ftp://example.org"),
        ] {
            let reason = redirected("example.org", location).expect_err(location);
            assert!(reason.contains(named), "{location}: {reason}");
        }
    }
}
