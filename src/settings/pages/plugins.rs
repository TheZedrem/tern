//! The Plugins tab (spec 0016, flows 2, 6 and 8): every found plugin under
//! the trusted-source warning, enabled only after a confirmation that
//! repeats it with the command line and folder, its rights, events and
//! settings ticked and typed here, Restart, and its log. Every change
//! writes the plugin's whole entry under `plugins:`.

use crate::config::{PluginSettings, Setting};
use crate::layout::answers::{Answer, Answers};
use crate::plugins::{FieldKind, ListedPlugin, State};
use crate::settings::change::Change;
use crate::settings::{Page, Row, SettingsView, number};
use crate::terminal::DEFAULT_FONT_FAMILY as MONOSPACE;
use gpui::prelude::FluentBuilder;
use gpui::{
    AnyElement, AppContext, Context, Entity, Focusable, InteractiveElement, IntoElement,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, Subscription, Window, div, px,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::checkbox::Checkbox;
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::switch::Switch;
use gpui_component::{ActiveTheme, Selectable, Sizable, WindowExt};
use std::collections::HashSet;
use std::rc::Rc;

/// The warning at the top of the tab and in every enable confirmation
/// (spec 0016, Trusted sources only).
const WARNING: &str = "A plugin is a program that runs as you, with your access to \
    files and the network. Tern can't check what it does: install plugins only \
    from a source you trust.";
/// The note above a plugin's settings (TM-plug-18).
const PLAIN_TEXT: &str = "Saved in config.yaml as plain text: no place for passwords \
    or tokens.";
/// How many of a plugin's last log lines the tab shows.
const LOG_SHOWN: usize = 200;

/// The typed settings fields of the plugins, and whose log is open.
#[derive(Default)]
pub struct PluginFields {
    /// (plugin, key) and its field.
    inputs: Vec<(String, String, Entity<InputState>)>,
    logs: HashSet<String>,
    /// The plugin browser while it is open (spec 0024), in place of the
    /// list.
    pub(super) browser: Option<(Entity<super::plugin_browser::PluginBrowser>, Subscription)>,
    _subscriptions: Vec<Subscription>,
}

impl SettingsView {
    /// Reads the plugin folders again (spec 0016, flow 1, Looking
    /// again), so a swapped plugin shows its new version.
    pub(in crate::settings) fn look_at_plugins(&self, cx: &mut Context<Self>) {
        if let Some(host) = &self.host {
            host.update(cx, |host, cx| host.discover(cx));
        }
    }

    /// The plugins the host found; none before the first frame.
    fn listed_plugins(&self, cx: &gpui::App) -> Vec<ListedPlugin> {
        self.host
            .as_ref()
            .map(|host| host.read(cx).plugins())
            .unwrap_or_default()
    }

    /// What `config.yaml` holds for plugin `id`, the start of every
    /// change to it.
    fn plugin_entry(&self, id: &str) -> PluginSettings {
        self.config.plugins.get(id).cloned().unwrap_or_default()
    }

    fn write_plugin(&self, id: &str, entry: PluginSettings, cx: &mut Context<Self>) {
        let id = id.to_owned();
        self.set(Change::Plugin { id, entry }, cx);
    }

    /// Makes a field for each text and number setting, and shows what
    /// the file says in those not being typed into.
    pub(in crate::settings) fn sync_plugin_fields(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for plugin in self.listed_plugins(cx) {
            for field in &plugin.fields {
                if !matches!(field.kind, FieldKind::Text | FieldKind::Number) {
                    continue;
                }
                let value = self
                    .plugin_entry(&plugin.id)
                    .settings
                    .get(&field.key)
                    .map(setting_text)
                    .unwrap_or_default();
                let known = self
                    .plugins
                    .inputs
                    .iter()
                    .find(|(id, key, _)| *id == plugin.id && *key == field.key);
                if let Some((_, _, input)) = known {
                    let input = input.clone();
                    let typing = input.read(cx).focus_handle(cx).is_focused(window);
                    if !typing && input.read(cx).value() != value {
                        input.update(cx, |input, cx| input.set_value(value, window, cx));
                    }
                    continue;
                }
                let input = cx.new(|cx| InputState::new(window, cx).default_value(value));
                let (id, key, number) = (
                    plugin.id.clone(),
                    field.key.clone(),
                    field.kind == FieldKind::Number,
                );
                let subscription = cx.subscribe_in(
                    &input,
                    window,
                    move |this, input, event: &InputEvent, _, cx| {
                        if let InputEvent::PressEnter { .. } | InputEvent::Blur = event {
                            let typed = input.read(cx).value().trim().to_owned();
                            this.commit_plugin_setting(&id, &key, number, typed, cx);
                        }
                    },
                );
                self.plugins._subscriptions.push(subscription);
                self.plugins
                    .inputs
                    .push((plugin.id.clone(), field.key.clone(), input));
            }
        }
    }

    /// Writes a typed setting that changed; a number that isn't one is
    /// left unwritten.
    fn commit_plugin_setting(
        &mut self,
        id: &str,
        key: &str,
        number: bool,
        typed: String,
        cx: &mut Context<Self>,
    ) {
        let value = match number {
            true => match typed.parse::<f64>() {
                Ok(value) if value.is_finite() => Setting::Number(value),
                _ => return,
            },
            false => Setting::Text(typed),
        };
        self.set_plugin_setting(id, key, value, cx);
    }

    fn set_plugin_setting(&mut self, id: &str, key: &str, value: Setting, cx: &mut Context<Self>) {
        let mut entry = self.plugin_entry(id);
        if entry.settings.get(key) == Some(&value) {
            return;
        }
        entry.settings.insert(key.to_owned(), value);
        self.write_plugin(id, entry, cx);
    }

    /// The confirmation every enable asks for, with the warning, the
    /// command line and the folder; Cancel is what Enter means
    /// (spec 0016, flow 2; TM-plug-12).
    fn confirm_enable(
        &mut self,
        plugin: &ListedPlugin,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = cx.entity().downgrade();
        let (id, run) = (plugin.id.clone(), plugin.run.clone());
        let enable = Rc::new(move |_: &mut Window, cx: &mut gpui::App| {
            let (id, run) = (id.clone(), run.clone());
            let _ = view.update(cx, |this, cx| {
                let mut entry = this.plugin_entry(&id);
                entry.enabled = true;
                entry.run = run;
                this.write_plugin(&id, entry, cx);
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
                    label: "Enable".into(),
                    style: |button| button.primary(),
                    act: enable,
                },
            ],
            0,
            cx,
        );
        answers.focus_safe(window);
        let title = format!("Enable {}?", plugin.name);
        let command = plugin.run.join(" ");
        let folder = plugin.folder.display().to_string();
        window.open_dialog(cx, move |dialog, _, _| {
            answers.apply(dialog).title(title.clone()).child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .whitespace_normal()
                    .gap(px(6.))
                    .text_sm()
                    .child(WARNING)
                    .child("It runs this command line:")
                    .child(
                        div()
                            .debug_selector(|| "plugins-enable-command".into())
                            .pl(px(8.))
                            .font_family(MONOSPACE)
                            .child(command.clone()),
                    )
                    .child(format!("from {folder}")),
            )
        });
    }

    pub(in crate::settings) fn plugin_rows(&self, cx: &mut Context<Self>) -> Vec<Row> {
        let muted = cx.theme().muted_foreground;
        let intro = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .gap(px(6.))
            .child(
                div()
                    .debug_selector(|| "plugins-trust-warning".into())
                    .text_sm()
                    .child(WARNING),
            )
            .child(
                div()
                    .flex()
                    .gap(px(6.))
                    .child(
                        Button::new("plugins-get-new")
                            .debug_selector(|| "plugins-get-new".into())
                            .label("Get new")
                            .small()
                            .primary()
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.browse_plugins(window, cx);
                            })),
                    )
                    .child(
                        Button::new("plugins-open-folder")
                            .label("Open plugins folder")
                            .small()
                            .outline()
                            .w(px(160.))
                            .on_click(|_, window, cx| {
                                window.dispatch_action(
                                    Box::new(crate::commands::OpenPluginsFolder),
                                    cx,
                                )
                            }),
                    ),
            );
        let mut rows = vec![Row::new(
            Page::Plugins,
            "Plugins",
            "Trusted sources only",
            "plugins folder open install trust warning",
            intro.into_any_element(),
        )];
        let listed = self.listed_plugins(cx);
        if listed.is_empty() {
            let none = div()
                .text_sm()
                .text_color(muted)
                .child("No plugins yet: put a plugin's folder in the plugins folder.");
            rows.push(Row::new(
                Page::Plugins,
                "Found plugins",
                "None",
                "plugins",
                none.into_any_element(),
            ));
        }
        for (ix, plugin) in listed.into_iter().enumerate() {
            let keywords = format!("plugin plugins {} {}", plugin.id, plugin.run.join(" "));
            let label: SharedString = plugin.name.clone().into();
            let card = self.plugin_card(ix, plugin, cx);
            rows.push(Row {
                full_width: true,
                page: Page::Plugins,
                group: "Found plugins",
                label,
                keywords,
                control: card,
            });
        }
        rows
    }

    /// One plugin: where it is, what it runs, and everything the user
    /// decides about it.
    fn plugin_card(&self, ix: usize, plugin: ListedPlugin, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let mut header = div().flex().items_center().gap(px(8.)).child(
            div()
                .debug_selector(move || format!("plugin-name-{ix}"))
                .min_w_0()
                .text_base()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(plugin.name.clone()),
        );
        if !plugin.version.is_empty() {
            header = header.child(
                div()
                    .debug_selector(move || format!("plugin-version-{ix}"))
                    .text_xs()
                    .text_color(muted)
                    .child(format!("v{}", plugin.version)),
            );
        }
        let folder = labelled(
            "Folder",
            div()
                .debug_selector(move || format!("plugin-folder-{ix}"))
                .text_xs()
                .text_color(muted)
                .font_family(MONOSPACE)
                .child(plugin.folder.display().to_string()),
        );
        let mut card = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .p(px(12.))
            .gap(px(8.))
            .rounded(px(6.))
            .border_1()
            .border_color(cx.theme().border);
        let state = match &plugin.state {
            State::Unusable(why) => {
                return card
                    .child(header)
                    .child(div().text_sm().child(format!("Unusable: {why}")))
                    .child(folder)
                    .child(div().flex().child(self.remove_button(ix, &plugin, cx)))
                    .into_any_element();
            }
            State::Disabled => "Disabled",
            State::Idle => "Enabled, not running",
            State::Running => "Running",
            State::Stopped => "Stopped: it crashed or couldn't start; see its log",
        };
        let entry = self.plugin_entry(&plugin.id);
        let enabled = entry.enabled && !plugin.run_changed;
        let toggle = {
            let listed = plugin.clone();
            Switch::new(("plugin-enabled", ix))
                .checked(enabled)
                .on_click(cx.listener(move |this, on: &bool, window, cx| {
                    if *on {
                        this.confirm_enable(&listed, window, cx);
                    } else {
                        let mut entry = this.plugin_entry(&listed.id);
                        entry.enabled = false;
                        this.write_plugin(&listed.id, entry, cx);
                    }
                }))
        };
        let restart = {
            let id = plugin.id.clone();
            Button::new(("plugin-restart", ix))
                .debug_selector(move || format!("plugin-restart-{ix}"))
                .label("Restart")
                .xsmall()
                .ghost()
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(host) = &this.host {
                        host.update(cx, |host, cx| host.restart_plugin(&id, cx));
                    }
                }))
        };
        let log_open = self.plugins.logs.contains(&plugin.id);
        let show_log = {
            let id = plugin.id.clone();
            Button::new(("plugin-log", ix))
                .debug_selector(move || format!("plugin-log-{ix}"))
                .label(if log_open { "Hide log" } else { "Show log" })
                .xsmall()
                .ghost()
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.plugins.logs.remove(&id) {
                        this.plugins.logs.insert(id.clone());
                    }
                    cx.notify();
                }))
        };
        card = card
            .child(
                header.child(
                    div()
                        .debug_selector(move || format!("plugin-switch-{ix}"))
                        .ml_auto()
                        .flex_shrink_0()
                        .child(toggle),
                ),
            )
            .child(div().text_xs().text_color(muted).child(state))
            .children(self.plugin_origin(&plugin.id).map(|origin| {
                div()
                    .debug_selector(move || format!("plugin-origin-{ix}"))
                    .text_xs()
                    .text_color(muted)
                    .child(origin)
            }))
            .children(self.plugin_rights(ix, &plugin, &entry, cx));
        if let Some(version) = &plugin.waiting {
            let id = plugin.id.clone();
            card = card.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .debug_selector(move || format!("plugin-update-waiting-{ix}"))
                            .flex_1()
                            .min_w(px(0.))
                            .text_sm()
                            .child(format!(
                                "Version {version} is downloaded. It is used after a restart \
                                 of the plugin or of Tern."
                            )),
                    )
                    .when(enabled, |row| {
                        row.child(
                            Button::new(("plugin-update-restart", ix))
                                .debug_selector(move || format!("plugin-update-restart-{ix}"))
                                .label("Restart")
                                .xsmall()
                                .outline()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(host) = &this.host {
                                        host.update(cx, |host, cx| host.restart_plugin(&id, cx));
                                    }
                                })),
                        )
                    }),
            );
        }
        if plugin.run_changed {
            let listed = plugin.clone();
            card = card.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().flex_1().min_w(px(0.)).text_sm().child(
                        "Its command line changed since you enabled it, so it doesn't start \
                         until you confirm the new one.",
                    ))
                    .child(
                        Button::new(("plugin-reconfirm", ix))
                            .label("Confirm…")
                            .xsmall()
                            .outline()
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.confirm_enable(&listed, window, cx);
                            })),
                    ),
            );
        }
        card = card
            .children(self.plugin_events(ix, &plugin, &entry, cx))
            .children(self.plugin_settings(ix, &plugin, &entry, cx))
            .child(labelled(
                "Launch command",
                div()
                    .debug_selector(move || format!("plugin-command-{ix}"))
                    .font_family(MONOSPACE)
                    .text_xs()
                    .child(plugin.run.join(" ")),
            ))
            .child(folder)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .when(enabled, |row| row.child(restart))
                    .child(show_log)
                    .child(self.remove_button(ix, &plugin, cx)),
            );
        if log_open {
            card = card.child(self.plugin_log(ix, &plugin.id, cx));
        }
        card.into_any_element()
    }

    /// A checkbox per right the manifest declares (flow 2).
    fn plugin_rights(
        &self,
        ix: usize,
        plugin: &ListedPlugin,
        entry: &PluginSettings,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        if plugin.rights.is_empty() {
            return None;
        }
        let boxes = plugin.rights.iter().enumerate().map(|(n, &right)| {
            let id = plugin.id.clone();
            Checkbox::new(("plugin-right", ix * 16 + n))
                .label(match right {
                    crate::plugins::Right::PaneInfo => "Read pane and SSH connection details",
                    crate::plugins::Right::TerminalRead => "Request terminal output",
                    crate::plugins::Right::TerminalWrite => "Request typing or running commands",
                    crate::plugins::Right::OpenTab => "Request opening terminal tabs or splits",
                    crate::plugins::Right::EditFile => "Request editing files on the selected host",
                })
                .checked(entry.rights.contains(&right))
                .on_click(cx.listener(move |this, on: &bool, _, cx| {
                    let mut entry = this.plugin_entry(&id);
                    entry.rights.retain(|held| *held != right);
                    if *on {
                        entry.rights.push(right);
                    }
                    this.write_plugin(&id, entry, cx);
                }))
        });
        Some(labelled(
            "Permissions",
            div().flex().flex_wrap().gap(px(10.)).children(boxes),
        ))
    }

    /// A checkbox per event the manifest declares (flow 2).
    fn plugin_events(
        &self,
        ix: usize,
        plugin: &ListedPlugin,
        entry: &PluginSettings,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        if plugin.events.is_empty() {
            return None;
        }
        let boxes = plugin.events.iter().enumerate().map(|(n, &event)| {
            let id = plugin.id.clone();
            Checkbox::new(("plugin-event", ix * 16 + n))
                .label(event.name())
                .checked(entry.events.contains(&event))
                .on_click(cx.listener(move |this, on: &bool, _, cx| {
                    let mut entry = this.plugin_entry(&id);
                    entry.events.retain(|heard| *heard != event);
                    if *on {
                        entry.events.push(event);
                    }
                    this.write_plugin(&id, entry, cx);
                }))
        });
        Some(labelled(
            "Events",
            div().flex().flex_wrap().gap(px(10.)).children(boxes),
        ))
    }

    /// The manifest's settings and those of `set_settings`, under the
    /// plain-text note (flow 8, TM-plug-18).
    fn plugin_settings(
        &self,
        ix: usize,
        plugin: &ListedPlugin,
        entry: &PluginSettings,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        if plugin.fields.is_empty() {
            return None;
        }
        let muted = cx.theme().muted_foreground;
        let mut fields = div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(div().text_xs().text_color(muted).child(PLAIN_TEXT));
        for (n, field) in plugin.fields.iter().enumerate() {
            let key = field.key.clone();
            let id = plugin.id.clone();
            let element_id = ix * 256 + n;
            let control: AnyElement = match &field.kind {
                FieldKind::Bool => {
                    let on = matches!(entry.settings.get(&key), Some(Setting::Bool(true)));
                    Switch::new(("plugin-setting-bool", element_id))
                        .checked(on)
                        .on_click(cx.listener(move |this, on: &bool, _, cx| {
                            this.set_plugin_setting(&id, &key, Setting::Bool(*on), cx);
                        }))
                        .into_any_element()
                }
                FieldKind::Choice(choices) => {
                    let current = match entry.settings.get(&key) {
                        Some(Setting::Text(text)) => text.clone(),
                        _ => String::new(),
                    };
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(4.))
                        .children(choices.iter().enumerate().map(|(c, choice)| {
                            let (id, key, choice) = (id.clone(), key.clone(), choice.clone());
                            Button::new(("plugin-setting-choice", element_id * 64 + c))
                                .label(choice.clone())
                                .xsmall()
                                .ghost()
                                .selected(current == choice)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let value = Setting::Text(choice.clone());
                                    this.set_plugin_setting(&id, &key, value, cx);
                                }))
                        }))
                        .into_any_element()
                }
                FieldKind::Text | FieldKind::Number => {
                    let input = self
                        .plugins
                        .inputs
                        .iter()
                        .find(|(p, k, _)| *p == plugin.id && *k == field.key)
                        .map(|(_, _, input)| input.clone());
                    div()
                        .w(px(220.))
                        .children(input.map(|input| Input::new(&input).small()))
                        .into_any_element()
                }
            };
            fields = fields.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .w(px(140.))
                            .text_xs()
                            .truncate()
                            .child(field.label.clone()),
                    )
                    .child(control),
            );
        }
        Some(labelled("Settings", fields))
    }

    /// The plugin's last log lines: its stderr and what Tern dropped or
    /// refused (flow 6).
    fn plugin_log(&self, ix: usize, id: &str, cx: &mut Context<Self>) -> AnyElement {
        let lines: Vec<String> = self
            .host
            .as_ref()
            .map(|host| {
                let log: Vec<&str> = host.read(cx).log_of(id).collect();
                let skip = log.len().saturating_sub(LOG_SHOWN);
                log[skip..].iter().map(|line| (*line).to_owned()).collect()
            })
            .unwrap_or_default();
        let theme = cx.theme();
        let empty = lines.is_empty();
        div()
            .id(("plugin-log-lines", ix))
            .max_h(px(200.))
            .overflow_y_scroll()
            .p(px(6.))
            .rounded(px(4.))
            .border_1()
            .border_color(theme.border)
            .text_xs()
            .font_family(MONOSPACE)
            .when(empty, |log| log.child("Nothing logged yet."))
            .children(lines.into_iter().map(|line| div().child(line)))
            .into_any_element()
    }
}

/// `content` under a small heading inside a plugin's card.
fn labelled(title: &'static str, content: impl IntoElement) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .gap(px(2.))
        .child(
            div()
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(title),
        )
        .child(content)
}

/// A setting as its field shows it.
fn setting_text(setting: &Setting) -> String {
    match setting {
        Setting::Bool(on) => on.to_string(),
        Setting::Number(value) => number(*value),
        Setting::Text(text) => text.clone(),
    }
}

/// The Plugins tab against a real plugin host (spec 0016, Model, flow 2,
/// AC1; spec 0009, Plugins tab). The element tree has no text to query,
/// so what a row shows is checked through what the search finds, and the
/// enable switch, which has no selector, is stood in for by the
/// confirmation it opens.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::plugins::Host;
    use crate::plugins::tests::{Lab, pids, run, settle, wait_until};
    use crate::settings::matches;
    use crate::settings::tests::{Screen, open_screen_on};
    use gpui::TestAppContext;
    use std::collections::BTreeMap;

    /// A host that found `lab`'s plugins, none of them in the config.
    fn found(lab: &Lab, cx: &mut TestAppContext) -> Entity<Host> {
        lab.ends_with(cx);
        let host = cx.new(|cx| Host::new(Some(lab.root()), BTreeMap::new(), cx));
        host.update(cx, |host, cx| host.discover(cx));
        wait_until(cx, "the plugins to be found", |cx| {
            host.read_with(cx, |host, _| !host.plugins().is_empty())
        });
        host
    }

    /// The screen's Plugins rows: (label, what a search looks through).
    fn rows(screen: &mut Screen) -> Vec<(String, String)> {
        screen.view.update(screen.cx, |view, cx| {
            let rows = view.plugin_rows(cx);
            rows.into_iter()
                .map(|row| {
                    assert_eq!(row.page, Page::Plugins);
                    let haystack = format!(
                        "{} {} {} {}",
                        row.label,
                        row.group,
                        row.page.title(),
                        row.keywords
                    );
                    (row.label.to_string(), haystack)
                })
                .collect()
        })
    }

    /// Opens the enable confirmation for `id`, as the switch does.
    fn ask_to_enable(screen: &mut Screen, id: &str) {
        screen.view.update_in(screen.cx, |view, window, cx| {
            let listed = view.listed_plugins(cx);
            let plugin = listed
                .iter()
                .find(|plugin| plugin.id == id)
                .expect("the plugin is listed");
            view.confirm_enable(plugin, window, cx);
        });
        draw(screen);
    }

    fn draw(screen: &mut Screen) {
        screen.cx.update(|window, cx| window.draw(cx).clear(cx));
        screen.cx.run_until_parked();
    }

    /// Clicks Enable, the last answer: the bottom-right button inside the
    /// dialog's 16 px padding. The test window never asks for the frame
    /// that gives the safe answer the keyboard, so Right can't reach it.
    fn click_enable(screen: &mut Screen) {
        let dialog = screen.cx.debug_bounds("dialog-0").expect("a dialog");
        let corner = dialog.bottom_right() - gpui::point(px(16. + 6.), px(16. + 6.));
        screen.cx.simulate_click(corner, gpui::Modifiers::none());
        draw(screen);
    }

    fn dialog_open(screen: &mut Screen) -> bool {
        screen.cx.update(|window, cx| window.has_active_dialog(cx))
    }

    /// Spec 0016, Trusted sources only and Open plugins folder: the tab
    /// opens with the warning row, which a search for the plugins folder
    /// finds. A found, disabled plugin is listed under its name, and a
    /// search for its command line finds it. Listing it starts nothing.
    #[gpui::test]
    fn the_tab_warns_first_and_lists_a_found_plugin_by_its_command_line(cx: &mut TestAppContext) {
        let lab = Lab::new("settings-tab-rows");
        let docker = lab.plugin("docker", "stay", "events: [start]\n");
        let host = found(&lab, cx);
        let mut screen = open_screen_on(Config::default(), Some(host), cx);

        let rows = rows(&mut screen);
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert_eq!(rows[0].0, "Trusted sources only");
        for query in ["open plugins folder", "trust"] {
            assert!(matches(query, &rows[0].1), "{query}: {}", rows[0].1);
        }
        assert_eq!(rows[1].0, "Name of docker");
        let command = run("stay").join(" ");
        assert!(rows[1].1.contains(&command), "{}", rows[1].1);
        assert!(matches("stay", &rows[1].1), "{}", rows[1].1);

        settle(screen.cx);
        assert_eq!(pids(&docker), [""; 0], "the tab started a plugin");
        assert!(screen.changes.borrow().is_empty());
    }

    /// With no plugin found yet the tab still has the warning first.
    #[gpui::test]
    fn the_tab_warns_with_no_plugins_found(cx: &mut TestAppContext) {
        let mut screen = open_screen_on(Config::default(), None, cx);
        let rows = rows(&mut screen);
        assert_eq!(rows[0].0, "Trusted sources only");
        assert!(rows.len() == 2 && rows[1].0 == "None", "{rows:?}");
    }

    #[gpui::test]
    fn the_full_trust_warning_fits_the_plugins_page(cx: &mut TestAppContext) {
        let mut screen = open_screen_on(Config::default(), None, cx);
        let viewport = gpui::size(px(700.), px(500.));
        screen.cx.simulate_resize(viewport);
        screen.click("settings-tab-Plugins");
        draw(&mut screen);

        let warning = screen.cx.debug_bounds("plugins-trust-warning").unwrap();
        assert!(warning.right() <= viewport.width, "{warning:?}");
        assert!(WARNING.ends_with("install plugins only from a source you trust."));
        assert_wrapped_text_fits(&mut screen, warning, WARNING.into());
    }

    #[gpui::test]
    fn plugin_header_and_wrapped_details_fit_the_page_and_search(cx: &mut TestAppContext) {
        let lab = Lab::new("settings-plugin-card");
        let path = format!("assets/{}.json", "a".repeat(140));
        lab.folder(
            "docker",
            &format!("api: 1\nid: docker\nname: Docker\nversion: 1.0\nrights: [pane_info]\nrun: [docker, {path}]\n"),
        );
        let host = found(&lab, cx);
        let mut screen = open_screen_on(Config::default(), Some(host), cx);
        screen.click("settings-tab-Plugins");

        for search in [false, true] {
            if search {
                screen.click("settings-tab-General");
                let input = screen
                    .cx
                    .update(|_, cx| screen.view.read(cx).search.clone());
                screen.focus(&input);
                screen.cx.simulate_keystrokes("d o c k e r");
            }
            let mut wide_height = None;
            for width in [1050., 575.] {
                screen.cx.simulate_resize(gpui::size(px(width), px(850.)));
                draw(&mut screen);
                let mut bounds = |key| screen.cx.debug_bounds(key).expect(key);
                let tab = bounds("settings-tab-Plugins");
                let name = bounds("plugin-name-0");
                let version = bounds("plugin-version-0");
                let switch = bounds("plugin-switch-0");
                let command = bounds("plugin-command-0");
                let folder = bounds("plugin-folder-0");
                assert!(name.left() >= tab.right() && name.left() < tab.right() + px(64.));
                assert!(name.right() <= version.left() && version.right() <= switch.left());
                assert!(name.top() < switch.bottom() && switch.top() < name.bottom());
                assert!(switch.right() >= px(width - 64.) && switch.right() <= px(width));
                for detail in [command, folder] {
                    assert!(detail.top() >= name.bottom());
                    assert!(detail.left() >= tab.right() && detail.left() < name.left() + px(32.));
                    assert!(detail.right() <= px(width), "{detail:?}");
                }
                if let Some(wide_height) = wide_height {
                    assert!(command.size.height > wide_height, "{command:?}");
                }
                wide_height = Some(command.size.height);
                assert!(screen.cx.debug_bounds("plugin-restart-0").is_none());
                assert!(screen.cx.debug_bounds("plugin-log-0").is_some());
            }
        }
    }

    #[gpui::test]
    fn running_and_stopped_plugins_offer_restart_and_their_own_log(cx: &mut TestAppContext) {
        use crate::plugins::Subscription::Start;
        use crate::plugins::tests::grant;

        let lab = Lab::new("settings-plugin-actions");
        let mut config = Config::default();
        for (id, mode) in [("running", "stay"), ("stopped", "crash")] {
            lab.plugin(id, mode, "events: [start]\n");
            config.plugins.insert(id.into(), grant(mode, &[], &[Start]));
        }
        let host = found(&lab, cx);
        host.update(cx, |host, cx| host.set_granted(config.plugins.clone(), cx));
        wait_until(cx, "running and stopped plugin states", |cx| {
            host.read_with(cx, |host, _| {
                host.state("running") == Some(State::Running)
                    && host.state("stopped") == Some(State::Stopped)
            })
        });
        let mut screen = open_screen_on(config, Some(host), cx);
        screen.cx.simulate_resize(gpui::size(px(700.), px(1100.)));
        screen.click("settings-tab-Plugins");
        for (restart, log, id) in [
            ("plugin-restart-0", "plugin-log-0", "running"),
            ("plugin-restart-1", "plugin-log-1", "stopped"),
        ] {
            draw(&mut screen);
            assert!(screen.cx.debug_bounds(restart).is_some());
            screen.click(log);
            assert!(
                screen
                    .cx
                    .update(|_, cx| screen.view.read(cx).plugins.logs.contains(id))
            );
        }
    }

    #[gpui::test]
    fn the_enable_dialog_fits_a_command_with_a_long_path(cx: &mut TestAppContext) {
        let lab = Lab::new("settings-tab-long-command");
        let path = format!("assets/{}.json", "a".repeat(120));
        lab.folder(
            "example",
            &format!(
                "api: 1\nid: example\nname: Example\nrun: [example, --config, {path}, --verbose]\n"
            ),
        );
        let host = found(&lab, cx);
        let mut screen = open_screen_on(Config::default(), Some(host), cx);
        let viewport = gpui::size(px(700.), px(500.));
        screen.cx.simulate_resize(viewport);
        ask_to_enable(&mut screen, "example");

        let dialog = screen.cx.debug_bounds("dialog-0").unwrap();
        let command = screen.cx.debug_bounds("plugins-enable-command").unwrap();
        assert!(dialog.right() <= viewport.width, "{dialog:?}");
        assert!(dialog.contains(&command.origin) && dialog.contains(&command.bottom_right()));
        assert_wrapped_text_fits(
            &mut screen,
            command,
            format!("example --config {path} --verbose").into(),
        );
    }

    fn assert_wrapped_text_fits(
        screen: &mut Screen,
        bounds: gpui::Bounds<gpui::Pixels>,
        text: SharedString,
    ) {
        screen.cx.update(|window, _| {
            let style = window.text_style();
            let rem = window.rem_size();
            let font_size = gpui::rems(0.875).to_pixels(rem);
            let line_height = window.pixel_snap(style.line_height.to_pixels(font_size.into(), rem));
            let lines = window
                .text_system()
                .shape_text(
                    text.clone(),
                    font_size,
                    &[style.to_run(text.len())],
                    Some(bounds.size.width),
                    None,
                )
                .unwrap();
            let full_height = lines[0].size(line_height).height;
            assert!(full_height > line_height);
            assert!(
                bounds.size.height >= full_height,
                "{bounds:?}, expected {full_height:?}"
            );
        });
    }

    /// AC1, flow 2: enabling asks first and writes nothing until it is
    /// answered; Cancel, which Enter means, writes nothing and starts
    /// nothing.
    #[gpui::test]
    fn cancelling_the_enable_confirmation_writes_nothing(cx: &mut TestAppContext) {
        let lab = Lab::new("settings-tab-cancel");
        let docker = lab.plugin("docker", "stay", "events: [start]\n");
        let host = found(&lab, cx);
        let mut screen = open_screen_on(Config::default(), Some(host), cx);

        ask_to_enable(&mut screen, "docker");
        assert!(dialog_open(&mut screen), "enabling didn't ask");
        assert!(screen.changes.borrow().is_empty(), "written before asked");

        screen.cx.simulate_keystrokes("enter");
        draw(&mut screen);
        assert!(!dialog_open(&mut screen), "Enter left the question open");
        assert!(screen.changes.borrow().is_empty(), "Cancel wrote");

        ask_to_enable(&mut screen, "docker");
        screen.cx.simulate_keystrokes("escape");
        draw(&mut screen);
        assert!(!dialog_open(&mut screen), "Esc left the question open");
        assert!(screen.changes.borrow().is_empty(), "Esc wrote");
        settle(screen.cx);
        assert_eq!(pids(&docker), [""; 0]);
    }

    /// Flow 2, §Model: Enable writes the plugin's whole entry, enabled and
    /// with the manifest's command line, keeping what the file already
    /// ticked and set for it.
    #[gpui::test]
    fn enable_writes_enabled_and_the_manifests_command_line(cx: &mut TestAppContext) {
        use crate::config::PluginSettings;
        use crate::plugins::{Right, Subscription};
        let lab = Lab::new("settings-tab-enable");
        lab.plugin(
            "docker",
            "stay",
            "rights: [pane_info]\nevents: [pane_opened]\n",
        );
        let host = found(&lab, cx);
        let before = PluginSettings {
            enabled: false,
            run: vec!["./old-command".into()],
            rights: vec![Right::PaneInfo],
            events: vec![Subscription::PaneOpened],
            settings: BTreeMap::from([("socket".to_owned(), Setting::Text("/run/x".into()))]),
            ..PluginSettings::default()
        };
        let mut config = Config::default();
        config.plugins.insert("docker".into(), before.clone());
        let mut screen = open_screen_on(config, Some(host), cx);

        ask_to_enable(&mut screen, "docker");
        click_enable(&mut screen);
        assert!(!dialog_open(&mut screen));
        let changes = screen.changes.borrow();
        assert_eq!(changes.len(), 1, "{changes:?}");
        let Change::Plugin { id, entry } = &changes[0] else {
            panic!("not a plugin's entry: {:?}", changes[0]);
        };
        assert_eq!(id, "docker");
        let expected = PluginSettings {
            enabled: true,
            run: run("stay"),
            ..before
        };
        assert_eq!(*entry, expected);
    }

    /// Writes plugin `docker` at `version` into `lab`, as swapping its
    /// folder for that version's does.
    fn docker_at(lab: &Lab, version: &str) {
        let manifest = format!(
            "api: 1\nid: docker\nname: Docker {version}\nversion: \"{version}\"\nrun: [docker]\n"
        );
        lab.folder("docker", &manifest);
    }

    /// The name and version of each plugin the tab lists.
    fn listed(screen: &mut Screen) -> Vec<(String, String)> {
        draw(screen);
        screen.view.update(screen.cx, |view, cx| {
            let listed = view.listed_plugins(cx);
            let shown = listed
                .into_iter()
                .map(|plugin| (plugin.name, plugin.version));
            shown.collect()
        })
    }

    /// Waits for the host to list `docker` at `version`, without doing
    /// anything on the screen that could make it look.
    fn wait_for_version(screen: &mut Screen, host: &Entity<Host>, version: &str) {
        wait_until(screen.cx, "the swapped plugin's version", |cx| {
            host.read_with(cx, |host, _| {
                host.plugins()
                    .iter()
                    .any(|plugin| plugin.version == version)
            })
        });
    }

    fn docker(version: &str) -> Vec<(String, String)> {
        vec![(format!("Docker {version}"), version.to_owned())]
    }

    /// Spec 0016, flow 1, Looking again and AC11: the folders are read
    /// again "each time the Plugins tab is selected", so a plugin swapped
    /// while Settings shows another tab reads its new name and version
    /// once the tab is clicked, with nothing else done, and again on the
    /// next click after the next swap. "No file watcher and no timer":
    /// until then the old version stays.
    #[gpui::test]
    fn selecting_the_plugins_tab_reads_a_swapped_plugins_new_version(cx: &mut TestAppContext) {
        let lab = Lab::new("settings-tab-look");
        docker_at(&lab, "1.3");
        let host = found(&lab, cx);
        let mut screen = open_screen_on(Config::default(), Some(host.clone()), cx);
        assert_eq!(listed(&mut screen), docker("1.3"));

        docker_at(&lab, "1.4");
        settle(screen.cx);
        assert_eq!(listed(&mut screen), docker("1.3"), "read with no trigger");

        screen.click("settings-tab-Plugins");
        wait_for_version(&mut screen, &host, "1.4");
        assert_eq!(listed(&mut screen), docker("1.4"));
        let rows = rows(&mut screen);
        assert_eq!(rows[1].0, "Docker 1.4", "{rows:?}");

        screen.click("settings-tab-General");
        docker_at(&lab, "1.5");
        settle(screen.cx);
        assert_eq!(listed(&mut screen), docker("1.4"), "read with no trigger");
        screen.click("settings-tab-Plugins");
        wait_for_version(&mut screen, &host, "1.5");
        assert_eq!(listed(&mut screen), docker("1.5"));
        assert!(
            screen.changes.borrow().is_empty(),
            "a look wrote the config"
        );
    }

    /// Spec 0016, flow 1, Looking again and AC11: "switch back to Tern
    /// with the tab already open: the entry reads 1.1 without a restart".
    /// The folders are read again "each time Tern's window gets the focus
    /// back while that tab is showing", and only then: not while the
    /// window is in the background, and not with another tab showing.
    #[gpui::test]
    fn the_window_getting_the_focus_back_reads_the_folders_for_the_shown_plugins_tab(
        cx: &mut TestAppContext,
    ) {
        let lab = Lab::new("settings-tab-focus");
        docker_at(&lab, "1.3");
        let host = found(&lab, cx);
        let mut screen = open_screen_on(Config::default(), Some(host.clone()), cx);
        screen.click("settings-tab-Plugins");
        assert_eq!(listed(&mut screen), docker("1.3"));
        let leave = |screen: &mut Screen| {
            screen.cx.update(|window, _| window.activate_window());
            screen.cx.run_until_parked();
            screen.cx.deactivate_window();
            let active = screen.cx.update(|window, _| window.is_window_active());
            assert!(!active, "the test couldn't take the window's focus");
        };
        let come_back = |screen: &mut Screen| {
            screen.cx.update(|window, _| window.activate_window());
            screen.cx.run_until_parked();
            let active = screen.cx.update(|window, _| window.is_window_active());
            assert!(active, "the test couldn't give the window the focus");
        };

        // Swapped in the file manager, with Tern in the background.
        leave(&mut screen);
        docker_at(&lab, "1.4");
        settle(screen.cx);
        assert_eq!(listed(&mut screen), docker("1.3"), "read with no trigger");
        come_back(&mut screen);
        wait_for_version(&mut screen, &host, "1.4");
        assert_eq!(listed(&mut screen), docker("1.4"));

        // With another tab showing, coming back reads nothing.
        screen.click("settings-tab-General");
        leave(&mut screen);
        docker_at(&lab, "1.5");
        come_back(&mut screen);
        settle(screen.cx);
        assert_eq!(listed(&mut screen), docker("1.4"), "read on another tab");
        screen.click("settings-tab-Plugins");
        wait_for_version(&mut screen, &host, "1.5");
        assert_eq!(listed(&mut screen), docker("1.5"));
    }

    const REGISTRY: &str = "https://plugins.example.org";

    /// Plugins `demo` and `plain` 1.0 from [`REGISTRY`], enabled and
    /// running, with `demo` 1.1 downloaded after Tern's start: the config
    /// and the host.
    fn update_downloaded(lab: &Lab, cx: &mut TestAppContext) -> (Config, Entity<Host>) {
        use crate::plugins::Subscription::Start;
        use crate::plugins::tests::{grant, ran};
        let mut config = Config::default();
        for id in ["demo", "plain"] {
            lab.versioned(id, "1.0", "stay", "events: [start]\n");
            let entry = PluginSettings {
                registry: Some(REGISTRY.into()),
                ..grant("stay", &[], &[Start])
            };
            config.plugins.insert(id.into(), entry);
        }
        lab.ends_with(cx);
        let granted = config.plugins.clone();
        let host = cx.new(|cx| {
            let mut host = Host::new(Some(lab.root()), granted, cx);
            host.set_registries(vec![REGISTRY.into()]);
            host
        });
        host.update(cx, |host, cx| host.discover(cx));
        // A process is running before its script is: wait for each to
        // note its start, which it does before it reads `start`.
        wait_until(cx, "both plugins to run", |_| {
            ran(lab, "demo").len() == 1 && ran(lab, "plain").len() == 1
        });
        lab.update("demo", "1.1", "stay", "events: [start]\n");
        (config, host)
    }

    /// Selects the Plugins tab, which looks at the folders again, and
    /// waits until the host knows the downloaded update.
    fn show_update(screen: &mut Screen, host: &Entity<Host>) {
        screen.click("settings-tab-Plugins");
        wait_until(screen.cx, "the update to be found", |cx| {
            host.read_with(cx, |host, _| {
                host.plugins().iter().any(|plugin| plugin.waiting.is_some())
            })
        });
        draw(screen);
    }

    /// Spec 0025, "What the user sees" and AC2: a plugin with a waiting
    /// update shows "Version x.y is downloaded…" with Restart, and one
    /// without shows neither. Restart there starts the new version, and
    /// the hint goes.
    #[gpui::test]
    fn a_downloaded_update_shows_its_hint_and_restart_only_on_its_plugin(cx: &mut TestAppContext) {
        use crate::plugins::tests::ran;
        let lab = Lab::new("settings-plugin-update");
        let (config, host) = update_downloaded(&lab, cx);
        let mut screen = open_screen_on(config, Some(host.clone()), cx);
        screen.cx.simulate_resize(gpui::size(px(1050.), px(1100.)));
        show_update(&mut screen, &host);

        let ids: Vec<String> = host.read_with(screen.cx, |host, _| {
            host.plugins().into_iter().map(|plugin| plugin.id).collect()
        });
        assert_eq!(ids, ["demo", "plain"]);
        assert!(screen.cx.debug_bounds("plugin-update-waiting-0").is_some());
        assert!(screen.cx.debug_bounds("plugin-update-restart-0").is_some());
        assert!(screen.cx.debug_bounds("plugin-update-waiting-1").is_none());
        assert!(screen.cx.debug_bounds("plugin-update-restart-1").is_none());
        let waiting = screen.view.update(screen.cx, |view, cx| {
            let listed = view.listed_plugins(cx);
            listed
                .into_iter()
                .map(|plugin| plugin.waiting)
                .collect::<Vec<_>>()
        });
        assert_eq!(waiting, [Some("1.1".to_owned()), None]);

        screen.click("plugin-update-restart-0");
        // The old process's grace is polled on executor timers, which the
        // test clock fires only when it is moved.
        wait_until(screen.cx, "the new version to start", |cx| {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(20));
            ran(&lab, "demo").len() == 2
        });
        let versions: Vec<String> = ran(&lab, "demo").into_iter().map(|(v, _)| v).collect();
        assert_eq!(versions, ["1.0", "1.1"]);
        assert_eq!(
            ran(&lab, "plain").len(),
            1,
            "Restart touched another plugin"
        );
        wait_until(screen.cx, "the hint to go", |cx| {
            host.read_with(cx, |host, _| {
                host.plugins().iter().all(|plugin| plugin.waiting.is_none())
            })
        });
        draw(&mut screen);
        assert!(screen.cx.debug_bounds("plugin-update-waiting-0").is_none());
        assert!(screen.cx.debug_bounds("plugin-update-restart-0").is_none());
        assert_eq!(
            listed(&mut screen),
            [
                ("Name of demo".to_owned(), "1.1".to_owned()),
                ("Name of plain".to_owned(), "1.0".to_owned())
            ]
        );
        assert!(
            screen.changes.borrow().is_empty(),
            "Restart wrote the config"
        );
    }

    /// The hint and its Restart stay inside the page at the widths the
    /// other Plugins tab tests check (700 and 575 px), as the card's
    /// header and details do.
    #[gpui::test]
    fn a_downloaded_updates_hint_and_restart_fit_a_narrow_page(cx: &mut TestAppContext) {
        let lab = Lab::new("settings-plugin-update-narrow");
        let (config, host) = update_downloaded(&lab, cx);
        let mut screen = open_screen_on(config, Some(host.clone()), cx);
        show_update(&mut screen, &host);
        for width in [700., 575.] {
            screen.cx.simulate_resize(gpui::size(px(width), px(1100.)));
            draw(&mut screen);
            for key in ["plugin-update-waiting-0", "plugin-update-restart-0"] {
                let bounds = screen.cx.debug_bounds(key).expect(key);
                assert!(bounds.right() <= px(width), "{key} at {width}: {bounds:?}");
            }
        }
    }
}
