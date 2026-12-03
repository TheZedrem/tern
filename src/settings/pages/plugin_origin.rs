//! What the Plugins tab knows of a plugin's registry (spec 0024): the
//! browser behind **Get new**, the line that says where an installed
//! plugin came from, and Remove.

use super::plugin_browser::{BrowserEvent, PluginBrowser};
use crate::layout::answers::{Answer, Answers};
use crate::layout::show_notice;
use crate::plugins::registry::{self, OFFICIAL};
use crate::plugins::{self, ListedPlugin, install};
use crate::settings::{Page, SettingsEvent, SettingsView};
use gpui::{
    AnyElement, AppContext, Context, InteractiveElement, IntoElement, ParentElement, Styled, Window,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::{Sizable, WindowExt};
use std::rc::Rc;

impl SettingsView {
    /// Shows the plugin browser in place of the plugin list (flow 1).
    /// Opening it is what lets Tern contact the registries that are on.
    pub fn browse_plugins(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.page = Page::Plugins;
        self.form = None;
        if self.plugins.browser.is_none() {
            let (config, host) = (self.config.clone(), self.host.clone());
            let browser = cx.new(|cx| PluginBrowser::new(config, host, window, cx));
            let events = cx.subscribe(&browser, |this, _, event: &BrowserEvent, cx| match event {
                BrowserEvent::Change(change) => cx.emit(SettingsEvent::Change(change.clone())),
                BrowserEvent::Back => {
                    this.plugins.browser = None;
                    this.look_at_plugins(cx);
                    cx.notify();
                }
            });
            self.plugins.browser = Some((browser, events));
        }
        cx.notify();
    }

    /// The browser, while it is open and the Plugins tab is what shows.
    pub(in crate::settings) fn plugin_browser(&self, searching: bool) -> Option<AnyElement> {
        let (browser, _) = self.plugins.browser.as_ref()?;
        (self.page == Page::Plugins && !searching).then(|| browser.clone().into_any_element())
    }

    /// Hands a reloaded config on to the browser.
    pub(in crate::settings) fn sync_plugin_browser(&self, cx: &mut Context<Self>) {
        if let Some((browser, _)) = &self.plugins.browser {
            let config = self.config.clone();
            browser.update(cx, |browser, cx| browser.set_config(config, cx));
        }
    }

    /// Where plugin `id` was installed from, and whether that registry
    /// still gives it updates. `None` for one copied in by hand.
    pub(super) fn plugin_origin(&self, id: &str) -> Option<String> {
        let base = self.config.plugins.get(id)?.registry.as_deref()?;
        let registries = &self.config.plugin_registries;
        if base == OFFICIAL {
            return Some(match registries.official_on() {
                true => "From Official".to_owned(),
                false => "From Official, which is off: no updates".to_owned(),
            });
        }
        let entry = registries
            .others
            .iter()
            .find(|entry| registry::base_url(&entry.url).as_deref() == Ok(base));
        let label = registry::label(base);
        Some(match entry {
            Some(entry) if entry.enabled => format!("From {label}"),
            Some(_) => format!("From {label}, which is off: no updates"),
            None => format!("From {base}, which was removed: no updates"),
        })
    }

    /// Remove on a plugin's entry, for any installed plugin (flow 5).
    pub(super) fn remove_button(
        &self,
        ix: usize,
        plugin: &ListedPlugin,
        cx: &mut Context<Self>,
    ) -> Button {
        let (id, name) = (plugin.id.clone(), plugin.name.clone());
        Button::new(("plugin-remove", ix))
            .debug_selector(move || format!("plugin-remove-{ix}"))
            .label("Remove")
            .xsmall()
            .ghost()
            .on_click(cx.listener(move |this, _, window, cx| {
                this.confirm_remove(id.clone(), name.clone(), window, cx);
            }))
    }

    /// Asks, naming the plugin; Cancel is what Enter means.
    fn confirm_remove(
        &mut self,
        id: String,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = cx.entity().downgrade();
        let title = format!("Remove {name}?");
        let said = format!(
            "This deletes the plugin's folder `{id}` from the plugins folder. What you \
             granted it stays in config.yaml."
        );
        let remove = Rc::new(move |window: &mut Window, cx: &mut gpui::App| {
            let (id, name) = (id.clone(), name.clone());
            let _ = view.update(cx, |this, cx| this.remove_plugin(id, name, window, cx));
        });
        let answers = Answers::new(
            vec![
                Answer {
                    label: "Cancel".into(),
                    style: |button| button,
                    act: Rc::new(|_, _| {}),
                },
                Answer {
                    label: "Remove".into(),
                    style: |button| button.danger(),
                    act: remove,
                },
            ],
            0,
            cx,
        );
        answers.focus_safe(window);
        window.open_dialog(cx, move |dialog, _, _| {
            answers.apply(dialog).title(title.clone()).child(
                gpui::div()
                    .w_full()
                    .whitespace_normal()
                    .text_sm()
                    .child(said.clone()),
            )
        });
    }

    /// Ends the plugin's process, deletes its folder off the UI thread
    /// and looks at the folders again.
    fn remove_plugin(
        &mut self,
        id: String,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(host), Some(root)) = (self.host.clone(), plugins::root()) else {
            return;
        };
        let halted = host.update(cx, |host, cx| host.halt(&id, cx));
        cx.spawn_in(window, async move |_, cx| {
            halted.await;
            let removed = cx
                .background_spawn(async move { install::remove(&id, &root) })
                .await;
            let _ = cx.update(|window, cx| {
                host.update(cx, |host, cx| host.discover(cx));
                let notice = match removed {
                    Ok(()) => format!("{name} is removed."),
                    Err(reason) => format!("{name} wasn't removed: {reason}"),
                };
                show_notice(notice, window, cx);
            });
        })
        .detach();
    }
}

/// Spec 0024, Model, Installed plugins name their registry, and AC8.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, PluginRegistries, PluginSettings, RegistryEntry, Switch};
    use crate::settings::tests::{Screen, open_screen_with};
    use gpui::TestAppContext;

    const KEY: &str = "3b6a27bcceb6a42d62a3a8d02a6f0d73653215771de243a63ac048a18b59da29";
    const B: &str = "https://example.org/reg";

    fn added(url: &str, enabled: bool) -> RegistryEntry {
        RegistryEntry {
            url: url.into(),
            key: KEY.into(),
            enabled,
        }
    }

    /// The line under `demo` on the Plugins tab, with `demo` installed
    /// from `from` and the config's registries as given. The browser
    /// isn't open, so no registry is contacted, whatever is on.
    fn origin(
        screen: &mut Screen,
        from: Option<&str>,
        official: Option<Switch>,
        others: &[RegistryEntry],
    ) -> Option<String> {
        let mut config = Config {
            plugin_registries: PluginRegistries {
                official,
                others: others.to_vec(),
            },
            ..Config::default()
        };
        let entry = PluginSettings {
            enabled: true,
            registry: from.map(str::to_owned),
            key: from.map(|_| KEY.to_owned()),
            ..PluginSettings::default()
        };
        config.plugins.insert("demo".into(), entry);
        screen.view.update_in(screen.cx, |view, window, cx| {
            assert!(view.plugins.browser.is_none(), "the browser is open");
            view.set_config(config, window, cx);
            view.plugin_origin("demo")
        })
    }

    /// Model and AC8: "a plugin with a `registry` shows \"From <label>\".
    /// When that registry is off it reads \"From <label>, which is off:
    /// no updates\"; when it is no longer in the config, \"From <URL>,
    /// which was removed: no updates\". Switching the registry on, or
    /// adding the URL again, clears the mark."
    #[gpui::test]
    fn a_plugin_names_the_registry_it_came_from_and_whether_it_still_updates(
        cx: &mut TestAppContext,
    ) {
        let mut screen = open_screen_with(Config::default(), cx);
        let on = Some(Switch::On);
        let mut origin = |others: &[RegistryEntry]| {
            let line = origin(&mut screen, Some(B), on, others);
            line.expect("a plugin from a registry says so")
        };

        assert_eq!(origin(&[added(B, true)]), "From example.org/reg");
        assert_eq!(
            origin(&[added(B, false)]),
            "From example.org/reg, which is off: no updates"
        );
        assert_eq!(origin(&[added(B, true)]), "From example.org/reg");
        assert_eq!(
            origin(&[]),
            "From https://example.org/reg, which was removed: no updates"
        );
        // Another registry of the same host is not this one.
        assert_eq!(
            origin(&[added("https://example.org/other", true)]),
            "From https://example.org/reg, which was removed: no updates"
        );
        // Added again, in the spelling with `/index.yaml` too.
        let again = added("https://example.org/reg/index.yaml", true);
        assert_eq!(origin(&[again]), "From example.org/reg");
        let beside = [added("https://example.com/first", false), added(B, true)];
        assert_eq!(origin(&beside), "From example.org/reg");
    }

    /// Model, Naming registries: "only the built-in URL is labelled
    /// \"Official\"", and it has the same mark while it is off.
    #[gpui::test]
    fn a_plugin_from_the_official_registry_says_official(cx: &mut TestAppContext) {
        let mut screen = open_screen_with(Config::default(), cx);
        let official = Some(OFFICIAL);
        let others = [added(B, true)];
        assert_eq!(
            origin(&mut screen, official, Some(Switch::On), &others).as_deref(),
            Some("From Official")
        );
        assert_eq!(
            origin(&mut screen, official, Some(Switch::Off), &others).as_deref(),
            Some("From Official, which is off: no updates")
        );
        assert_eq!(
            origin(&mut screen, official, Some(Switch::On), &[]).as_deref(),
            Some("From Official")
        );
        // A registry the user added is never "Official", whatever its
        // address says.
        let named = "https://example.org/Official";
        let line = origin(
            &mut screen,
            Some(named),
            Some(Switch::On),
            &[added(named, true)],
        );
        assert_eq!(line.as_deref(), Some("From example.org/Official"));
    }

    /// Model: "A plugin copied in by hand has no `registry`": it has no
    /// such line, and neither has a plugin the config doesn't name.
    #[gpui::test]
    fn a_plugin_copied_in_by_hand_names_no_registry(cx: &mut TestAppContext) {
        let mut screen = open_screen_with(Config::default(), cx);
        let others = [added(B, true)];
        assert_eq!(origin(&mut screen, None, Some(Switch::On), &others), None);
        let unnamed = screen
            .view
            .update(screen.cx, |view, _| view.plugin_origin("never-installed"));
        assert_eq!(unnamed, None);
        assert!(screen.changes.borrow().is_empty());
    }
}
