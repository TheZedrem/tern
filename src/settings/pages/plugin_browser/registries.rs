//! The browser's registries (spec 0024, flows 2 and 6): the question that
//! turns the official one on, every registry with its switch and key, and
//! adding or removing one. Each change writes `plugin_registries:` whole.

use super::*;

impl PluginBrowser {
    fn write_registries(&self, registries: PluginRegistries, cx: &mut Context<Self>) {
        cx.emit(BrowserEvent::Change(Change::Registries(registries)));
    }

    fn set_official(&self, on: bool, cx: &mut Context<Self>) {
        let mut registries = self.config.plugin_registries.clone();
        registries.official = Some(if on { OnOff::On } else { OnOff::Off });
        self.write_registries(registries, cx);
    }

    /// The config entry a source stands for.
    fn entry_of(&self, base: &str) -> Option<usize> {
        self.config
            .plugin_registries
            .others
            .iter()
            .position(|entry| {
                registry::base_url(&entry.url).as_deref() == Ok(base) || entry.url == base
            })
    }

    fn set_enabled(&self, base: &str, on: bool, cx: &mut Context<Self>) {
        let mut registries = self.config.plugin_registries.clone();
        if let Some(ix) = self.entry_of(base) {
            registries.others[ix].enabled = on;
            self.write_registries(registries, cx);
        }
    }

    fn remove_registry(&self, base: &str, cx: &mut Context<Self>) {
        let mut registries = self.config.plugin_registries.clone();
        if let Some(ix) = self.entry_of(base) {
            registries.others.remove(ix);
            self.write_registries(registries, cx);
        }
    }

    /// Flow 6's Add: checks what was typed and, if it holds, shows the
    /// confirmation. Nothing is saved or contacted yet.
    fn check_added(&mut self, cx: &mut Context<Self>) {
        let (url, key) = (
            self.url.read(cx).value().trim().to_owned(),
            self.key.read(cx).value().trim().to_lowercase(),
        );
        self.adding = None;
        self.refused = match Registry::added(&url, &key) {
            Err(reason) => Some(reason),
            Ok(registry)
                if self
                    .sources
                    .iter()
                    .any(|source| source.base == registry.base) =>
            {
                Some("this registry is already listed".to_owned())
            }
            Ok(registry) => {
                self.adding = Some(RegistryEntry {
                    url: registry.base,
                    key,
                    enabled: true,
                });
                None
            }
        };
        cx.notify();
    }

    fn save_added(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.adding.take() else {
            return;
        };
        let mut registries = self.config.plugin_registries.clone();
        registries.others.push(entry);
        self.write_registries(registries, cx);
        for input in [&self.url, &self.key] {
            input.update(cx, |input, cx| input.set_value("", window, cx));
        }
        cx.notify();
    }

    /// Flow 6: every registry with its switch and key, and the two
    /// fields that add one.
    pub(super) fn registries(&self, cx: &mut Context<Self>) -> gpui::Div {
        let muted = cx.theme().muted_foreground;
        let mut panel = boxed(cx).child(
            div()
                .text_sm()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child("Registries"),
        );
        for (ix, source) in self.sources.iter().enumerate() {
            let base = source.base.clone();
            let official = source.official;
            let toggle = Switch::new(("plugin-registry-on", ix))
                .checked(source.enabled)
                .on_click(cx.listener(move |this, on: &bool, _, cx| {
                    if official {
                        this.set_official(*on, cx);
                    } else {
                        this.set_enabled(&base, *on, cx);
                    }
                }));
            let mut line = div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(toggle)
                .child(div().text_sm().child(source.label.clone()));
            if !source.official {
                let base = source.base.clone();
                line = line.child(
                    Button::new(("plugin-registry-remove", ix))
                        .label("Remove")
                        .xsmall()
                        .ghost()
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.remove_registry(&base, cx)),
                        ),
                );
            }
            let detail = match &source.registry {
                Ok(_) => format!("Key {}", source.key),
                Err(reason) => format!("Unusable: {reason}"),
            };
            panel = panel.child(line).child(
                div()
                    .pl(px(44.))
                    .text_xs()
                    .text_color(muted)
                    .font_family(MONOSPACE)
                    .child(detail),
            );
        }
        panel =
            panel
                .child(div().pt(px(6.)).text_xs().text_color(muted).child(
                    "Add a registry with its address and the public key its owner publishes.",
                ))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(div().w(px(260.)).child(Input::new(&self.url).small()))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Input::new(&self.key).small()),
                        )
                        .child(
                            Button::new("plugin-registry-add")
                                .label("Add")
                                .small()
                                .outline()
                                .on_click(cx.listener(|this, _, _, cx| this.check_added(cx))),
                        ),
                );
        if let Some(reason) = &self.refused {
            panel = panel.child(div().text_sm().child(format!("Not added: {reason}.")));
        }
        if let Some(entry) = &self.adding {
            let host = registry::label(&entry.url);
            let host = host.split('/').next().unwrap_or_default().to_owned();
            panel = panel
                .child(div().text_sm().font_family(MONOSPACE).child(host.clone()))
                .child(div().text_sm().child(format!(
                    "Tern will contact {host} each time you open this page, and once a day \
                     for updates to the plugins you install from it. Its plugins are \
                     programs: add only a registry you trust."
                )))
                .child(
                    div()
                        .flex()
                        .gap(px(6.))
                        .child(
                            Button::new("plugin-registry-save")
                                .label("Add this registry")
                                .small()
                                .primary()
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.save_added(window, cx);
                                })),
                        )
                        .child(
                            Button::new("plugin-registry-cancel")
                                .label("Cancel")
                                .small()
                                .ghost()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.adding = None;
                                    cx.notify();
                                })),
                        ),
                );
        }
        panel
    }

    /// Flow 2: the question, or the line that the official registry is
    /// off.
    pub(super) fn official_state(&self, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let answer = |id: &'static str, label: &'static str, on: bool, cx: &mut Context<Self>| {
            Button::new(id)
                .label(label)
                .small()
                .when(on, |button| button.primary())
                .when(!on, |button| button.outline())
                .on_click(cx.listener(move |this, _, _, cx| this.set_official(on, cx)))
        };
        match self.config.plugin_registries.official {
            Some(OnOff::On) => None,
            Some(OnOff::Off) => Some(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().text_sm().child("The official registry is off."))
                    .child(answer("plugin-official-enable", "Enable", true, cx)),
            ),
            None => Some(
                boxed(cx)
                    .child(div().text_sm().whitespace_normal().child(QUESTION))
                    .child(
                        div()
                            .flex()
                            .gap(px(6.))
                            .child(answer("plugin-official-enable", "Enable", true, cx))
                            .child(answer("plugin-official-not-now", "Not now", false, cx)),
                    ),
            ),
        }
    }
}

/// Spec 0024, flows 2 and 6, AC1 and AC7: what the question's answers and
/// the registries list write. Every registry here is off, and a write
/// only reaches the test, so nothing is contacted.
#[cfg(test)]
mod tests {
    use super::super::tests::{
        KEY, config_with, nothing_fetched, open_browser, switched_off, written,
    };
    use super::*;
    use crate::settings::tests::Screen;
    use gpui::TestAppContext;

    /// Types `url` and `key` into the two fields and clicks Add. Returns
    /// why it was refused, and the registry that waits for its
    /// confirmation.
    fn add(
        screen: &mut Screen,
        browser: &Entity<PluginBrowser>,
        url: &str,
        key: &str,
    ) -> (Option<String>, Option<RegistryEntry>) {
        browser.update_in(screen.cx, |browser, window, cx| {
            let typed = [(&browser.url, url), (&browser.key, key)];
            for (input, text) in typed {
                input.update(cx, |input, cx| input.set_value(text, window, cx));
            }
            browser.check_added(cx);
            (browser.refused.clone(), browser.adding.clone())
        })
    }

    /// Flow 2 and AC1: "Not now writes `official: off`", and nothing
    /// else; "no request is sent".
    #[gpui::test]
    fn not_now_writes_official_off_and_sends_nothing(cx: &mut TestAppContext) {
        let (mut screen, browser) = open_browser(Config::default(), cx);
        browser.update(screen.cx, |browser, cx| browser.set_official(false, cx));
        assert!(nothing_fetched(&mut screen, &browser));
        let off = PluginRegistries {
            official: Some(OnOff::Off),
            others: Vec::new(),
        };
        assert_eq!(written(&screen), [off]);
    }

    /// Flow 2 and AC1: "Enable writes `official: on`", from the question
    /// and from the line "The official registry is off"; the registries
    /// the user added stay as they are.
    #[gpui::test]
    fn enable_writes_official_on_and_keeps_the_added_registries(cx: &mut TestAppContext) {
        let others = vec![switched_off("https://example.org/b")];
        for answered in [None, Some(OnOff::Off)] {
            let config = config_with(answered, others.clone());
            let (screen, browser) = open_browser(config, cx);
            let offers = browser.update(screen.cx, |browser, cx| {
                let offers = browser.official_state(cx).is_some();
                browser.set_official(true, cx);
                offers
            });
            assert!(offers, "{answered:?}: nothing offers Enable");
            let on = PluginRegistries {
                official: Some(OnOff::On),
                others: others.clone(),
            };
            assert_eq!(written(&screen), [on], "{answered:?}");
        }
    }

    /// Flow 2: with `official: on` there is nothing left to ask.
    #[gpui::test]
    fn a_browser_whose_official_registry_is_answered_asks_nothing(cx: &mut TestAppContext) {
        // `on` would fetch: the state is asked of a browser that never
        // had it as its config's.
        let (screen, browser) = open_browser(config_with(Some(OnOff::Off), Vec::new()), cx);
        let asks = browser.update(screen.cx, |browser, cx| {
            browser.config.plugin_registries.official = Some(OnOff::On);
            browser.official_state(cx).is_some()
        });
        assert!(!asks);
        assert!(screen.changes.borrow().is_empty());
    }

    /// Flow 6 and AC7: "Adding `https://example.org/reg/index.yaml` and
    /// `https://example.org/reg` both save `https://example.org/reg`",
    /// with its key and switched on. Nothing is saved before the
    /// confirmation, and saving contacts nothing by itself.
    #[gpui::test]
    fn adding_a_registry_saves_its_base_url_and_key_after_the_confirmation(
        cx: &mut TestAppContext,
    ) {
        let existing = switched_off("https://example.org/b");
        for url in [
            "https://example.org/reg/index.yaml",
            "https://example.org/reg",
        ] {
            let config = config_with(Some(OnOff::Off), vec![existing.clone()]);
            let (mut screen, browser) = open_browser(config, cx);
            let (refused, adding) = add(&mut screen, &browser, url, KEY);
            assert_eq!(refused, None, "{url}");
            let added = RegistryEntry {
                url: "https://example.org/reg".into(),
                key: KEY.into(),
                enabled: true,
            };
            assert_eq!(adding, Some(added.clone()), "{url}");
            assert!(written(&screen).is_empty(), "{url}: saved unconfirmed");

            browser.update_in(screen.cx, |browser, window, cx| {
                browser.save_added(window, cx);
            });
            let saved = PluginRegistries {
                official: Some(OnOff::Off),
                others: vec![existing.clone(), added],
            };
            assert_eq!(written(&screen), [saved], "{url}");
            assert!(nothing_fetched(&mut screen, &browser), "{url}");
        }
    }

    /// Flow 6 and AC7: "Add refuses a URL that isn't `https`, breaks the
    /// URL rules or is already listed, and a key that isn't 64 hex
    /// characters", "each ... with the reason"; nothing waits to be saved
    /// and nothing is written.
    #[gpui::test]
    fn add_refuses_a_bad_url_a_bad_key_and_a_listed_registry(cx: &mut TestAppContext) {
        let existing = switched_off("https://example.org/b");
        let config = config_with(Some(OnOff::Off), vec![existing]);
        let (mut screen, browser) = open_browser(config, cx);
        let short = &KEY[1..];
        let not_hex = KEY.replace('3', "x");
        for (url, key) in [
            ("http://example.org/reg", KEY),
            ("example.org/reg", KEY),
            ("https://user@example.org/reg", KEY),
            ("https://user:secret@example.org/reg", KEY),
            ("https://example.org/reg?token=secret", KEY),
            ("https://example.org/reg#top", KEY),
            ("https://ex\u{e4}mple.org/reg", KEY),
            ("", KEY),
            ("https://example.org/reg", ""),
            ("https://example.org/reg", short),
            ("https://example.org/reg", not_hex.as_str()),
            // Already listed, in either spelling, and the built-in one.
            ("https://example.org/b", KEY),
            ("https://example.org/b/index.yaml", KEY),
            ("https://thezedrem.github.io/tern-plugins/", KEY),
            ("https://thezedrem.github.io/tern-plugins/index.yaml", KEY),
        ] {
            let (refused, adding) = add(&mut screen, &browser, url, key);
            let reason = refused.unwrap_or_else(|| panic!("{url} with {key:?} isn't refused"));
            assert!(!reason.is_empty(), "{url}: no reason");
            assert_eq!(adding, None, "{url} with {key:?} waits to be saved");
            // Add this registry, were it still offered, would save nothing.
            browser.update_in(screen.cx, |browser, window, cx| {
                browser.save_added(window, cx);
            });
        }
        assert!(written(&screen).is_empty());
        assert!(nothing_fetched(&mut screen, &browser));

        // A refusal doesn't stay once what is typed holds.
        let (refused, adding) = add(&mut screen, &browser, "https://example.org/reg", KEY);
        assert_eq!(refused, None);
        assert!(adding.is_some());
    }

    /// Flow 6: each registry has "an on/off switch", each added one
    /// "Remove too"; "Removing or switching off a registry touches no
    /// installed plugin": only `plugin_registries` is written, with that
    /// one entry changed.
    #[gpui::test]
    fn switching_and_removing_a_registry_write_only_that_entry(cx: &mut TestAppContext) {
        let (b, c) = ("https://example.org/b", "https://example.org/c");
        // `c` as a hand-edited file may write it.
        let written_c = switched_off("https://example.org/c/index.yaml");
        let others = vec![switched_off(b), written_c.clone()];
        let mut config = config_with(Some(OnOff::Off), others.clone());
        let installed = crate::config::PluginSettings {
            enabled: true,
            registry: Some(b.into()),
            key: Some(KEY.into()),
            ..Default::default()
        };
        config.plugins.insert("demo".into(), installed);
        let (mut screen, browser) = open_browser(config, cx);

        browser.update(screen.cx, |browser, cx| browser.set_enabled(b, true, cx));
        browser.update(screen.cx, |browser, cx| browser.remove_registry(b, cx));
        browser.update(screen.cx, |browser, cx| browser.remove_registry(c, cx));
        let on = RegistryEntry {
            enabled: true,
            ..switched_off(b)
        };
        let state = |others: Vec<RegistryEntry>| PluginRegistries {
            official: Some(OnOff::Off),
            others,
        };
        // `written` fails on any change that isn't `plugin_registries`.
        assert_eq!(
            written(&screen),
            [
                state(vec![on, written_c.clone()]),
                state(vec![written_c]),
                state(vec![switched_off(b)]),
            ]
        );
        assert!(nothing_fetched(&mut screen, &browser));
    }
}
