//! The plugin browser (spec 0024, flows 1 to 4 and 6): the plugins of
//! the user's registries behind **Get new** on the Plugins tab, with
//! Install, Update and Replace, and the registries themselves behind
//! **Registries**. It is a view of its own: `SettingsView` shows it and
//! holds none of its state.
//!
//! Nothing here contacts a registry the user didn't turn on, and nothing
//! is contacted before the browser is open [load-bearing]. An index lives
//! in this view only, so closing the browser forgets it.

use crate::config::{Config, PluginRegistries, RegistryEntry, Switch as OnOff};
use crate::layout::answers::{Answer, Answers};
use crate::layout::show_notice;
use crate::plugins::install::{self, InFlight, Target, Transfer};
use crate::plugins::registry::{self, Index, Listed, Offered, Os, PublicKey, Registry, Version};
use crate::plugins::{self, Host};
use crate::settings::change::Change;
use crate::terminal::DEFAULT_FONT_FAMILY as MONOSPACE;
use gpui::prelude::FluentBuilder;
use gpui::{
    AnyElement, AppContext, Context, Entity, EventEmitter, IntoElement, ParentElement, Render,
    Styled, Subscription, Window, div, px,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::switch::Switch;
use gpui_component::{ActiveTheme, Sizable, WindowExt};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

mod cards;
mod registries;

/// Flow 2's question, asked before the official registry is contacted.
const QUESTION: &str = "Tern's plugin registry is hosted on GitHub Pages. Loading it sends \
    your IP address and Tern's version to GitHub, and Tern then checks it once a day for \
    updates to the plugins you installed from it. Enable it?";

/// What the browser asks `SettingsView` to do.
pub enum BrowserEvent {
    Change(Change),
    Back,
}

/// A registry of the config and what is known of its index.
struct Source {
    base: String,
    label: String,
    /// The registry, or why its config entry can't be used.
    registry: Result<Registry, String>,
    key: String,
    enabled: bool,
    official: bool,
    fetch: Fetch,
}

enum Fetch {
    /// Off, unusable or not asked about yet: never contacted.
    Idle,
    Loading,
    Failed(String),
    Listed(Index),
}

/// What an entry's button offers.
enum Offer {
    Install,
    Update,
    /// The version is downloaded and waits (spec 0025).
    Waiting,
    Installed,
    /// The installed plugin came from elsewhere: `from` names where.
    Replace {
        from: String,
    },
    Downloading(u64),
}

pub struct PluginBrowser {
    config: Config,
    host: Option<Entity<Host>>,
    filter: Entity<InputState>,
    url: Entity<InputState>,
    key: Entity<InputState>,
    sources: Vec<Source>,
    registries_open: bool,
    /// Why the last Add was refused.
    refused: Option<String>,
    /// A registry that passed the checks and waits for its confirmation.
    adding: Option<RegistryEntry>,
    /// The download of each plugin being installed, by ID.
    transfers: HashMap<String, Arc<Transfer>>,
    /// The version of each plugin's downloaded update, by ID.
    waiting: HashMap<String, String>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<BrowserEvent> for PluginBrowser {}

impl PluginBrowser {
    pub fn new(
        config: Config,
        host: Option<Entity<Host>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let field = |placeholder: &'static str, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let filter = field("Filter plugins", window, cx);
        let url = field("https://example.org/tern-plugins", window, cx);
        let key = field("Public key, 64 hex characters", window, cx);
        let mut subscriptions = vec![cx.subscribe(&filter, |_, _, event: &InputEvent, cx| {
            if let InputEvent::Change = event {
                cx.notify();
            }
        })];
        if let Some(host) = &host {
            subscriptions.push(cx.observe(host, |_, _, cx| cx.notify()));
        }
        let mut browser = Self {
            config,
            host,
            filter,
            url,
            key,
            sources: Vec::new(),
            registries_open: false,
            refused: None,
            adding: None,
            transfers: HashMap::new(),
            waiting: HashMap::new(),
            _subscriptions: subscriptions,
        };
        browser.sync_sources(cx);
        browser.look_for_waiting(cx);
        browser
    }

    /// Takes a reloaded config: a registry switched on is fetched, one
    /// switched off or removed leaves the list at once (flow 6).
    pub fn set_config(&mut self, config: Config, cx: &mut Context<Self>) {
        self.config = config;
        self.sync_sources(cx);
        cx.notify();
    }

    /// The config's registries, the official one first, keeping what was
    /// fetched of those that are still on.
    fn sync_sources(&mut self, cx: &mut Context<Self>) {
        let registries = &self.config.plugin_registries;
        let mut known = std::mem::take(&mut self.sources);
        let official = Registry::official();
        let mut sources = vec![Source {
            base: official.base.clone(),
            label: official.label(),
            key: official
                .keys
                .first()
                .map(ToString::to_string)
                .unwrap_or_default(),
            registry: Ok(official),
            enabled: registries.official_on(),
            official: true,
            fetch: Fetch::Idle,
        }];
        for entry in &registries.others {
            let registry = Registry::added(&entry.url, &entry.key);
            let base = match &registry {
                Ok(registry) => registry.base.clone(),
                Err(_) => entry.url.clone(),
            };
            if sources.iter().any(|source| source.base == base) {
                continue;
            }
            sources.push(Source {
                label: registry::label(&base),
                base,
                key: entry.key.clone(),
                enabled: entry.enabled && registry.is_ok(),
                registry,
                official: false,
                fetch: Fetch::Idle,
            });
        }
        let mut fetch = Vec::new();
        for source in &mut sources {
            let before = known
                .iter()
                .position(|known| known.base == source.base && known.key == source.key)
                .map(|ix| known.swap_remove(ix));
            match before {
                Some(before) if source.enabled && !matches!(before.fetch, Fetch::Idle) => {
                    source.fetch = before.fetch;
                }
                _ if source.enabled => fetch.push(source.base.clone()),
                _ => {}
            }
        }
        self.sources = sources;
        for base in fetch {
            self.fetch(&base, cx);
        }
    }

    /// Asks one registry for its index, off the UI thread.
    fn fetch(&mut self, base: &str, cx: &mut Context<Self>) {
        let Some(source) = self.sources.iter_mut().find(|source| source.base == base) else {
            return;
        };
        let Ok(registry) = source.registry.clone() else {
            return;
        };
        if !source.enabled {
            return;
        }
        source.fetch = Fetch::Loading;
        let base = base.to_owned();
        let fetched = cx.background_spawn(async move { registry.fetch() });
        cx.spawn(async move |this, cx| {
            let fetched = fetched.await;
            let _ = this.update(cx, |this, cx| {
                // A registry switched off meanwhile stays out of the list.
                let source = this.sources.iter_mut().find(|source| source.base == base);
                if let Some(source) = source.filter(|source| source.enabled) {
                    source.fetch = match fetched {
                        Ok(index) => Fetch::Listed(index),
                        Err(reason) => Fetch::Failed(reason),
                    };
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let bases: Vec<String> = self
            .sources
            .iter()
            .map(|source| source.base.clone())
            .collect();
        for base in bases {
            self.fetch(&base, cx);
        }
    }

    /// Reads which updates are already downloaded, off the UI thread.
    fn look_for_waiting(&mut self, cx: &mut Context<Self>) {
        let Some(root) = plugins::root() else {
            return;
        };
        let found = cx.background_spawn(async move {
            let mut waiting = HashMap::new();
            for plugin in std::fs::read_dir(root.join(install::UPDATES))
                .into_iter()
                .flatten()
                .flatten()
            {
                let version = std::fs::read_dir(plugin.path())
                    .into_iter()
                    .flatten()
                    .flatten()
                    .find_map(|version| version.file_name().into_string().ok());
                if let (Ok(id), Some(version)) = (plugin.file_name().into_string(), version) {
                    waiting.insert(id, version);
                }
            }
            waiting
        });
        cx.spawn(async move |this, cx| {
            let found = found.await;
            let _ = this.update(cx, |this, cx| {
                this.waiting.extend(found);
                cx.notify();
            });
        })
        .detach();
    }

    /// The installed plugins' versions, by ID.
    fn installed(&self, cx: &gpui::App) -> HashMap<String, String> {
        self.host
            .as_ref()
            .map(|host| host.read(cx).plugins())
            .unwrap_or_default()
            .into_iter()
            .map(|plugin| (plugin.id, plugin.version))
            .collect()
    }

    /// What `source`'s entry for `plugin` offers, given what is installed.
    fn offer(
        &self,
        source: &Source,
        plugin: &Listed,
        offered: &Offered,
        installed: &HashMap<String, String>,
    ) -> Offer {
        if let Some(transfer) = self.transfers.get(&plugin.id) {
            return Offer::Downloading(transfer.done.load(Ordering::Relaxed));
        }
        let Some(version) = installed.get(&plugin.id) else {
            return Offer::Install;
        };
        let origin = self
            .config
            .plugins
            .get(&plugin.id)
            .and_then(|entry| entry.registry.clone());
        match origin {
            Some(origin) if origin == source.base => {
                // A version Tern can't read counts as older than any.
                let newer = Version::parse(version).is_none_or(|have| have < offered.version);
                let downloaded = self.waiting.get(&plugin.id).map(String::as_str);
                if !newer {
                    Offer::Installed
                } else if downloaded == Some(offered.version.as_str()) {
                    Offer::Waiting
                } else {
                    Offer::Update
                }
            }
            Some(origin) => Offer::Replace {
                from: self.label_of(&origin),
            },
            None => Offer::Replace {
                from: "the plugins folder, where it was copied in by hand".to_owned(),
            },
        }
    }

    /// How a registry's base URL is named: "Official" only for the
    /// built-in one.
    fn label_of(&self, base: &str) -> String {
        if base == registry::OFFICIAL {
            "Official".to_owned()
        } else {
            registry::label(base)
        }
    }

    /// Replace asks first and names both registries (spec 0024, Model).
    fn confirm_replace(
        &mut self,
        base: String,
        plugin: Listed,
        offered: Offered,
        from: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = cx.entity().downgrade();
        let to = self.label_of(&base);
        let title = format!("Replace {}?", plugin.name);
        let said = format!(
            "The installed plugin `{}` came from {from}. This replaces it with version {} \
             from {to}, which may be a different program. It is disabled until you enable \
             it again.",
            plugin.id, offered.version
        );
        let replace = Rc::new(move |window: &mut Window, cx: &mut gpui::App| {
            let (base, plugin, offered) = (base.clone(), plugin.clone(), offered.clone());
            let _ = view.update(cx, |this, cx| {
                this.install(&base, &plugin, &offered, Target::Install, window, cx);
            });
        });
        let answers = Answers::new(
            vec![
                Answer {
                    label: "Cancel".into(),
                    style: |button| button,
                    act: Rc::new(|_, _| {}),
                },
                Answer {
                    label: "Replace".into(),
                    style: |button| button.primary(),
                    act: replace,
                },
            ],
            0,
            cx,
        );
        answers.focus_safe(window);
        window.open_dialog(cx, move |dialog, _, _| {
            answers.apply(dialog).title(title.clone()).child(
                div()
                    .w_full()
                    .whitespace_normal()
                    .text_sm()
                    .child(said.clone()),
            )
        });
    }

    /// Flow 4: downloads and checks `offered` off the UI thread, then,
    /// for an install, ends the plugin's process and swaps the folder in.
    /// An update only waits on disk (spec 0025).
    fn install(
        &mut self,
        base: &str,
        plugin: &Listed,
        offered: &Offered,
        target: Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let registry = self
            .sources
            .iter()
            .find(|source| source.base == base)
            .and_then(|source| source.registry.clone().ok());
        let (Some(mut registry), Some(root)) = (registry, plugins::root()) else {
            return;
        };
        if self.transfers.contains_key(&plugin.id) {
            return;
        }
        if target == Target::Update {
            // An update must check under the key the plugin was installed
            // with (spec 0025, the remembered key).
            let remembered = self
                .config
                .plugins
                .get(&plugin.id)
                .and_then(|entry| entry.key.as_deref())
                .and_then(|key| PublicKey::parse(key).ok());
            registry.keys.retain(|key| Some(*key) == remembered);
            if registry.keys.is_empty() {
                let notice = format!(
                    "The registry {} now signs with a different key than {} was installed \
                     with. Updates are paused.",
                    registry.label(),
                    plugin.name
                );
                show_notice(notice, window, cx);
                return;
            }
        }
        let transfer = Arc::new(Transfer::default());
        self.transfers.insert(plugin.id.clone(), transfer.clone());
        let (id, name, version) = (
            plugin.id.clone(),
            plugin.name.clone(),
            offered.version.clone(),
        );
        let staged = cx.background_spawn({
            let (id, offered, root, base) = (id.clone(), offered.clone(), root.clone(), registry);
            async move {
                let in_flight = InFlight::begin();
                install::stage(&base, &id, &offered, &root, target, &transfer)
                    .map(|key| (key, in_flight))
            }
        });
        let base = base.to_owned();
        cx.spawn_in(window, async move |this, cx| {
            let done = match (staged.await, target) {
                (Ok((key, in_flight)), Target::Install) => {
                    let halted = this.update(cx, |this, cx| {
                        let host = this.host.as_ref()?;
                        Some(host.update(cx, |host, cx| host.halt(&id, cx)))
                    });
                    if let Ok(Some(halted)) = halted {
                        halted.await;
                    }
                    let swapped = cx.background_spawn({
                        let (id, root) = (id.clone(), root.clone());
                        async move { install::swap(&id, &root) }
                    });
                    swapped.await.map(|()| (key, in_flight))
                }
                (done, _) => done,
            };
            let result = done.map(|(key, _in_flight)| key);
            let _ = this.update_in(cx, |this, window, cx| {
                this.installed_now(&base, &id, &name, &version, target, result, window, cx);
            });
        })
        .detach();
        self.watch_transfers(cx);
        cx.notify();
    }

    /// Redraws while a download runs, so its progress moves.
    fn watch_transfers(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(150))
                    .await;
                let running = this.update(cx, |this, cx| {
                    cx.notify();
                    !this.transfers.is_empty()
                });
                if !matches!(running, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    /// An install or update ended: records where the plugin came from,
    /// looks at the folders again and says what happened.
    #[allow(clippy::too_many_arguments)]
    fn installed_now(
        &mut self,
        base: &str,
        id: &str,
        name: &str,
        version: &Version,
        target: Target,
        result: Result<PublicKey, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.transfers.remove(id);
        let notice = match (result, target) {
            (Err(reason), _) if reason == install::CANCELLED => None,
            (Err(reason), _) => Some(format!("{name} {version} wasn't installed: {reason}")),
            (Ok(_), Target::Update) => {
                self.waiting.insert(id.to_owned(), version.to_string());
                Some(format!(
                    "{name} {version} is downloaded. It is used after a restart of the plugin \
                     or of Tern."
                ))
            }
            (Ok(key), Target::Install) => {
                let mut entry = self.config.plugins.get(id).cloned().unwrap_or_default();
                // What was enabled stays enabled only for the registry it
                // came from: another registry's plugin of the same ID is
                // another program (TM-reg-06).
                entry.enabled &= entry.registry.as_deref() == Some(base);
                entry.registry = Some(base.to_owned());
                entry.key = Some(key.to_string());
                let id = id.to_owned();
                cx.emit(BrowserEvent::Change(Change::Plugin { id, entry }));
                Some(format!(
                    "{name} {version} is installed. Enable it on the Plugins tab."
                ))
            }
        };
        if let Some(host) = &self.host {
            host.update(cx, |host, cx| host.discover(cx));
        }
        if let Some(notice) = notice {
            show_notice(notice, window, cx);
        }
        cx.notify();
    }

    /// The bar above the list: Back, the filter, Refresh and Registries.
    fn bar(&self, cx: &mut Context<Self>) -> gpui::Div {
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .pt(px(12.))
            .child(
                Button::new("plugin-browser-back")
                    .label("Back")
                    .small()
                    .outline()
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(BrowserEvent::Back))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(Input::new(&self.filter).small().cleanable(true)),
            )
            .child(
                Button::new("plugin-browser-refresh")
                    .label("Refresh")
                    .small()
                    .ghost()
                    .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
            )
            .child(
                Button::new("plugin-browser-registries")
                    .label("+ Registries")
                    .small()
                    .ghost()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.registries_open = !this.registries_open;
                        cx.notify();
                    })),
            )
    }
}

/// A bordered block, as the Plugins tab draws a plugin.
fn boxed(cx: &gpui::App) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .p(px(12.))
        .gap(px(8.))
        .rounded(px(6.))
        .border_1()
        .border_color(cx.theme().border)
}

impl Render for PluginBrowser {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let filter = self.filter.read(cx).value().trim().to_lowercase();
        let installed = self.installed(cx);
        let mut body = div().flex().flex_col().gap(px(8.)).child(self.bar(cx));
        if self.registries_open {
            body = body.child(self.registries(cx));
        }
        body = body.children(self.official_state(cx));
        let mut ix = 0;
        for (at, source) in self.sources.iter().enumerate() {
            match &source.fetch {
                Fetch::Idle => {}
                Fetch::Loading => {
                    body = body.child(
                        div()
                            .text_sm()
                            .text_color(muted)
                            .child(format!("Loading {}…", source.label)),
                    );
                }
                Fetch::Failed(reason) => {
                    let base = source.base.clone();
                    body = body.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                div()
                                    .text_sm()
                                    .child(format!("{}: {reason}.", source.label)),
                            )
                            .child(
                                Button::new(("plugin-registry-retry", at))
                                    .label("Retry")
                                    .xsmall()
                                    .outline()
                                    .on_click(
                                        cx.listener(move |this, _, _, cx| this.fetch(&base, cx)),
                                    ),
                            ),
                    );
                }
                Fetch::Listed(index) => {
                    for plugin in &index.plugins {
                        let text = format!("{} {}", plugin.name, plugin.description).to_lowercase();
                        if !filter.is_empty() && !text.contains(&filter) {
                            continue;
                        }
                        body =
                            body.child(self.card(ix, source, &index.name, plugin, &installed, cx));
                        ix += 1;
                    }
                    if index.plugins.is_empty() {
                        body = body.child(
                            div()
                                .text_sm()
                                .text_color(muted)
                                .child(format!("{} lists no plugins.", source.label)),
                        );
                    }
                }
            }
        }
        body
    }
}

/// Spec 0024, flows 1 to 3 and AC1, AC4, AC5 and AC8, as far as they
/// need no registry: every config here has all its registries off, so no
/// test sends a request.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::PluginSettings;
    use crate::settings::tests::{Screen, open_screen_with};
    use gpui::TestAppContext;

    /// A registry's public key as the config writes it.
    pub(super) const KEY: &str = "3b6a27bcceb6a42d62a3a8d02a6f0d73653215771de243a63ac048a18b59da29";

    /// A registry the user added and switched off: never contacted.
    pub(super) fn switched_off(url: &str) -> RegistryEntry {
        RegistryEntry {
            url: url.into(),
            key: KEY.into(),
            enabled: false,
        }
    }

    /// A config with the official registry answered `official` and
    /// `others` added.
    pub(super) fn config_with(official: Option<OnOff>, others: Vec<RegistryEntry>) -> Config {
        Config {
            plugin_registries: PluginRegistries { official, others },
            ..Config::default()
        }
    }

    /// The browser, while the screen shows it.
    fn shown(screen: &mut Screen) -> Option<Entity<PluginBrowser>> {
        screen.cx.update(|_, cx| {
            let browser = screen.view.read(cx).plugins.browser.as_ref();
            browser.map(|(browser, _)| browser.clone())
        })
    }

    /// Clicks **Get new** on the Plugins tab (flow 1).
    fn get_new(screen: &mut Screen) -> Entity<PluginBrowser> {
        screen.click("settings-tab-Plugins");
        screen.click("plugins-get-new");
        shown(screen).expect("Get new shows the browser")
    }

    /// The settings screen on `config` with the browser open.
    pub(super) fn open_browser(
        config: Config,
        cx: &mut TestAppContext,
    ) -> (Screen<'_>, Entity<PluginBrowser>) {
        let mut screen = open_screen_with(config, cx);
        let browser = get_new(&mut screen);
        (screen, browser)
    }

    /// Whether no registry was asked for anything.
    pub(super) fn nothing_fetched(screen: &mut Screen, browser: &Entity<PluginBrowser>) -> bool {
        screen.cx.run_until_parked();
        browser.read_with(&*screen.cx, |browser, _| {
            let mut sources = browser.sources.iter();
            sources.all(|source| matches!(source.fetch, Fetch::Idle))
        })
    }

    /// The `plugin_registries` the screen asked to write, in order; any
    /// other change fails the test.
    pub(super) fn written(screen: &Screen) -> Vec<PluginRegistries> {
        let changes = screen.changes.borrow();
        let registries = changes.iter().map(|change| match change {
            Change::Registries(registries) => registries.clone(),
            other => panic!("the browser wrote {}", other.describe()),
        });
        registries.collect()
    }

    /// Flow 2: the question's wording is the spec's.
    #[test]
    fn the_question_reads_as_the_spec_words_it() {
        assert_eq!(
            QUESTION,
            "Tern's plugin registry is hosted on GitHub Pages. Loading it sends your IP \
             address and Tern's version to GitHub, and Tern then checks it once a day for \
             updates to the plugins you installed from it. Enable it?"
        );
    }

    /// AC1, flows 1 and 2: "With `plugin_registries.official` missing ...
    /// Opening it shows the question before any request", and "Closing
    /// the question writes nothing and the next open asks again".
    #[gpui::test]
    fn opening_the_browser_with_official_missing_asks_and_writes_nothing(cx: &mut TestAppContext) {
        let mut screen = open_screen_with(Config::default(), cx);
        assert!(shown(&mut screen).is_none(), "the browser is open unasked");

        for open in ["the first open", "the next open"] {
            let browser = get_new(&mut screen);
            let (asks, official_on) = browser.update(screen.cx, |browser, cx| {
                let unanswered = browser.config.plugin_registries.official.is_none();
                let asks = unanswered && browser.official_state(cx).is_some();
                let official = browser.sources.iter().find(|source| source.official);
                (asks, official.is_some_and(|official| official.enabled))
            });
            assert!(asks, "{open} doesn't ask");
            assert!(!official_on, "{open}: the official registry is on unasked");
            assert!(
                nothing_fetched(&mut screen, &browser),
                "{open} sent a request"
            );
            assert!(
                screen.changes.borrow().is_empty(),
                "{open} wrote the config"
            );

            // Back, without a choice.
            browser.update(screen.cx, |_, cx| cx.emit(BrowserEvent::Back));
            screen.cx.run_until_parked();
            assert!(shown(&mut screen).is_none(), "Back left the browser open");
            assert!(
                screen.changes.borrow().is_empty(),
                "closing wrote the config"
            );
        }
    }

    /// Model, a registry that is off, and AC8: the official one switched
    /// off, an added one with `enabled: false` and an entry "without a
    /// valid `key`" are "never contacted": not when the browser opens,
    /// and not on Refresh. Each "stays in the registries list".
    #[gpui::test]
    fn a_registry_that_is_off_or_unusable_is_never_contacted(cx: &mut TestAppContext) {
        let no_key = RegistryEntry {
            url: "https://example.net/no-key".into(),
            key: String::new(),
            enabled: true,
        };
        let no_tls = RegistryEntry {
            url: "http://example.net/no-tls".into(),
            key: KEY.into(),
            enabled: true,
        };
        let others = vec![switched_off("https://example.org/b"), no_key, no_tls];
        let config = config_with(Some(OnOff::Off), others);
        let (mut screen, browser) = open_browser(config, cx);
        assert!(
            nothing_fetched(&mut screen, &browser),
            "opening sent a request"
        );

        browser.update(screen.cx, |browser, cx| browser.refresh(cx));
        assert!(
            nothing_fetched(&mut screen, &browser),
            "Refresh sent a request"
        );

        let listed = browser.read_with(&*screen.cx, |browser, _| {
            let sources = browser.sources.iter();
            sources
                .map(|source| (source.enabled, source.registry.is_ok()))
                .collect::<Vec<_>>()
        });
        // The official one and the one switched off could be used; the
        // two others couldn't. None of the four is on.
        assert_eq!(
            listed,
            [(false, true), (false, true), (false, false), (false, false)]
        );
        let labels = browser.read_with(&*screen.cx, |browser, _| {
            let labels = browser.sources.iter().map(|source| source.label.clone());
            labels.take(2).collect::<Vec<_>>()
        });
        assert_eq!(labels, ["Official", "example.org/b"]);
        assert!(screen.changes.borrow().is_empty());
    }

    /// The registry's entry for `demo` in `version`, as its index lists
    /// it.
    fn demo(version: &str) -> Listed {
        let text = format!(
            "registry: 1\nplugins:\n  - id: tern-test-demo\n    name: Demo\n    versions:\n      \
             - {{ version: \"{version}\", api: 1, size: 100, sha256: {KEY}, signature: {KEY}{KEY} }}\n"
        );
        let index = registry::parse_index(&text).expect("an index");
        index.plugins.into_iter().next().expect("demo is listed")
    }

    /// What the entry for `demo` in `offered` of the registry at `base`
    /// offers, with `installed` as the installed version and `from` as
    /// the registry the config says it came from.
    fn offer(
        screen: &mut Screen,
        browser: &Entity<PluginBrowser>,
        base: &str,
        offered: &str,
        installed: Option<&str>,
        from: Option<&str>,
    ) -> Offer {
        let plugin = demo(offered);
        let installed: HashMap<String, String> = installed
            .map(|version| (plugin.id.clone(), version.to_owned()))
            .into_iter()
            .collect();
        browser.update(screen.cx, |browser, cx| {
            let mut config = browser.config.clone();
            config.plugins.clear();
            if installed.contains_key(&plugin.id) {
                let entry = PluginSettings {
                    enabled: true,
                    registry: from.map(str::to_owned),
                    key: from.map(|_| KEY.to_owned()),
                    ..PluginSettings::default()
                };
                config.plugins.insert(plugin.id.clone(), entry);
            }
            browser.set_config(config, cx);
            let source = browser.sources.iter().find(|source| source.base == base);
            let source = source.expect("the registry is listed");
            let offered = plugin
                .offered(Os::current(), plugins::API)
                .expect("offered");
            browser.offer(source, &plugin, offered, &installed)
        })
    }

    /// Flow 3: "**Install**; **Update to x.y** when the installed plugin
    /// came from this registry and its manifest's version is lower, or
    /// **Restart to update** once that version is downloaded;
    /// **Installed** when it is the same or higher". AC4.
    #[gpui::test]
    fn a_plugin_from_this_registry_offers_install_update_or_nothing(cx: &mut TestAppContext) {
        let a = "https://example.org/a";
        let config = config_with(Some(OnOff::Off), vec![switched_off(a)]);
        let (mut screen, browser) = open_browser(config, cx);
        let mut from_a = |offered: &str, installed: Option<&str>| {
            offer(&mut screen, &browser, a, offered, installed, Some(a))
        };

        assert!(matches!(from_a("1.1", None), Offer::Install));
        assert!(matches!(from_a("1.1", Some("1.0")), Offer::Update));
        assert!(matches!(from_a("1.10", Some("1.9")), Offer::Update));
        assert!(matches!(from_a("1.1", Some("1.1")), Offer::Installed));
        assert!(matches!(from_a("1.1", Some("1.1.0")), Offer::Installed));
        assert!(matches!(from_a("1.1", Some("2.0")), Offer::Installed));
        assert!(matches!(from_a("1.9", Some("1.10")), Offer::Installed));

        // "Restart to update" once that version is downloaded.
        browser.update(screen.cx, |browser, _| {
            let waiting = ("tern-test-demo".to_owned(), "1.1".to_owned());
            browser.waiting.extend([waiting]);
        });
        let mut from_a = |offered: &str, installed: Option<&str>| {
            offer(&mut screen, &browser, a, offered, installed, Some(a))
        };
        assert!(matches!(from_a("1.1", Some("1.0")), Offer::Waiting));
        // A newer one than the downloaded is an update again.
        assert!(matches!(from_a("1.2", Some("1.0")), Offer::Update));
        assert!(nothing_fetched(&mut screen, &browser));
    }

    /// Model, Where a plugin came from, and AC5: "**Update** is offered
    /// only from that registry. The same ID in another registry ... is
    /// listed under its own registry with **Replace**, which ... names
    /// both registries. A plugin copied in by hand has no `registry`, so
    /// every registry's entry for its ID offers Replace": never Update,
    /// whatever the versions.
    #[gpui::test]
    fn a_plugin_from_elsewhere_offers_replace_never_update(cx: &mut TestAppContext) {
        let (a, b) = ("https://example.org/a", "https://example.org/b");
        let official = registry::OFFICIAL;
        let others = vec![switched_off(a), switched_off(b)];
        let config = config_with(Some(OnOff::Off), others);
        let (mut screen, browser) = open_browser(config, cx);
        // (the entry's registry, where `demo` came from, what Replace names)
        let elsewhere = [
            (b, Some(a), "example.org/a"),
            (a, Some(b), "example.org/b"),
            (b, Some(official), "Official"),
            (official, Some(a), "example.org/a"),
            // A registry that was removed since.
            (a, Some("https://example.com/gone"), "example.com/gone"),
        ];
        for (base, from, named) in elsewhere {
            for (offered, installed) in [("9.0", "1.0"), ("1.0", "1.0"), ("1.0", "9.0")] {
                let offer = offer(&mut screen, &browser, base, offered, Some(installed), from);
                let Offer::Replace { from: said } = offer else {
                    panic!("{base} offers no Replace for a plugin from {from:?}");
                };
                assert_eq!(said, named, "{base}");
            }
        }
        for base in [a, b, official] {
            let offer = offer(&mut screen, &browser, base, "9.0", Some("1.0"), None);
            assert!(matches!(offer, Offer::Replace { .. }), "{base}: by hand");
            // Not installed at all: every registry offers Install.
            let offer = offer_install(&mut screen, &browser, base);
            assert!(matches!(offer, Offer::Install), "{base}: not installed");
        }
        assert!(nothing_fetched(&mut screen, &browser));
        assert!(screen.changes.borrow().is_empty());
    }

    fn offer_install(screen: &mut Screen, browser: &Entity<PluginBrowser>, base: &str) -> Offer {
        offer(screen, browser, base, "9.0", None, None)
    }
}
