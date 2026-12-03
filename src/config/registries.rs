//! `plugin_registries:` (spec 0024, Model): which plugin registries Tern
//! may contact. What a URL and a key must look like is
//! `plugins::registry`'s; this only holds what the file says.

use serde::Deserialize;

/// The user's registries. Nothing here is contacted before the plugin
/// browser is opened.
#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct PluginRegistries {
    /// The built-in official registry. `None`: not chosen yet, so the
    /// browser asks; nothing ever writes that as a value.
    pub official: Option<Switch>,
    /// The registries the user added.
    pub others: Vec<RegistryEntry>,
}

impl PluginRegistries {
    pub fn official_on(&self) -> bool {
        self.official == Some(Switch::On)
    }
}

/// `on` or `off`. YAML 1.1 readers take those words for truth values, so
/// both spellings are read.
#[derive(Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(try_from = "Written")]
pub enum Switch {
    On,
    Off,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Written {
    Truth(bool),
    Word(String),
}

impl TryFrom<Written> for Switch {
    type Error = &'static str;

    fn try_from(written: Written) -> Result<Self, Self::Error> {
        match written {
            Written::Truth(true) => Ok(Switch::On),
            Written::Truth(false) => Ok(Switch::Off),
            Written::Word(word) if word == "on" => Ok(Switch::On),
            Written::Word(word) if word == "off" => Ok(Switch::Off),
            Written::Word(_) => Err("expected `on` or `off`"),
        }
    }
}

/// A registry the user added. An entry whose `url` or `key` isn't valid
/// stays listed as unusable and is never contacted.
#[derive(Deserialize, Clone, Debug, PartialEq)]
pub struct RegistryEntry {
    pub url: String,
    /// Its Ed25519 public key, 64 hex characters.
    #[serde(default)]
    pub key: String,
    #[serde(default = "enabled")]
    pub enabled: bool,
}

fn enabled() -> bool {
    true
}
