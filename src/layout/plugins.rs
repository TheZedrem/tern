//! The workspace's side of plugins (spec 0016): it starts the host after
//! the first frame, hands it the reloaded config and the panes that open
//! and close, shows its notices, and registers its plugins' panels with
//! the sidebar (spec 0018, flows 5 and 6). The host owns the plugins and
//! each panel its contents; the workspace only hosts them.

use super::tree::LeafId;
use super::{Workspace, show_notice};
use crate::commands::{BrowsePlugins, OpenPluginsFolder, OpenSettings};
use crate::plugins::{self, Action, Host, HostEvent, PaneInfo};
use crate::sidebar::plugin::{self as panel_view, PluginPanel, PluginPanelEvent};
use crate::sidebar::{Panel, PanelId};
use gpui::{AppContext, Context, Entity, Window};
use std::rc::Rc;

/// The plugin host and the panels of its plugins. A panel lives from the
/// moment its plugin is found enabled until it is disabled, whether or not
/// the sidebar exists yet, so what a plugin sent is there when it's shown.
pub(super) struct Plugins {
    last_target: Option<(PanelId, Option<LeafId>)>,
    revision: u64,
    pub(super) host: Entity<Host>,
    panels: Vec<(PanelId, Entity<PluginPanel>)>,
    /// Requests waiting on a pane's bar (spec 0016, Confirmation).
    pub(super) requests: Vec<super::requests::Request>,
}

impl Plugins {
    fn panel(&self, plugin: &str, panel: &str) -> Option<(&PanelId, &Entity<PluginPanel>)> {
        self.panels
            .iter()
            .find(|(id, _)| matches!(id, PanelId::Plugin { plugin: p, panel: n } if p == plugin && n == panel))
            .map(|(id, view)| (id, view))
    }
}

impl Workspace {
    /// The plugin host, once plugins were looked for after the first
    /// frame.
    pub(super) fn plugin_host(&self) -> Option<Entity<Host>> {
        self.plugins.as_ref().map(|plugins| plugins.host.clone())
    }

    /// Opens the settings screen on the plugin browser (spec 0024, flow 1).
    pub(super) fn browse_plugins(
        &mut self,
        _: &BrowsePlugins,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_settings(&OpenSettings, window, cx);
        if let Some(settings) = &self.settings {
            let view = settings.view.clone();
            view.update(cx, |view, cx| view.browse_plugins(window, cx));
        }
    }

    /// Opens the plugins folder in the OS's file manager, creating it off
    /// the UI thread first; it starts and enables nothing (spec 0016,
    /// Open plugins folder).
    pub(super) fn open_plugins_folder(
        &mut self,
        _: &OpenPluginsFolder,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = plugins::root() else {
            show_notice("This system has no data directory.".into(), window, cx);
            return;
        };
        let created = cx.background_spawn({
            let root = root.clone();
            async move { std::fs::create_dir_all(&root) }
        });
        cx.spawn_in(window, async move |_, cx| {
            let result = created.await;
            let _ = cx.update(|window, cx| match result {
                Ok(()) => cx.open_with_system(&root),
                Err(error) => {
                    let notice = format!("Couldn't create {}: {error}", root.display());
                    show_notice(notice, window, cx);
                }
            });
        })
        .detach();
    }

    /// Looks for plugins (flow 1). Called after the first frame; the host
    /// reads the folders off the UI thread.
    pub(super) fn start_plugins(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let granted = self.config.plugins.clone();
        let sources = plugins::registry::sources(&self.config.plugin_registries);
        let host = cx.new(|cx| {
            let mut host = Host::new(plugins::root(), granted, cx);
            host.set_registries(sources);
            host
        });
        cx.subscribe_in(&host, window, |this, _, event, window, cx| match event {
            HostEvent::Notice(notice) => show_notice(notice.clone(), window, cx),
            HostEvent::PanelsChanged => this.sync_plugin_panels(window, cx),
            HostEvent::Restarted(id) => this.plugin_restarted(id, cx),
            HostEvent::Action { plugin, action } => this.plugin_action(plugin, action, window, cx),
        })
        .detach();
        host.update(cx, |host, cx| host.discover(cx));
        self.plugins = Some(Plugins {
            last_target: None,
            revision: 0,
            host,
            panels: Vec::new(),
            requests: Vec::new(),
        });
    }

    /// Hands a reloaded config's `plugins:` to the host (flow 2).
    pub(super) fn plugins_reloaded(&mut self, cx: &mut Context<Self>) {
        if let Some(plugins) = &self.plugins {
            let granted = self.config.plugins.clone();
            let sources = plugins::registry::sources(&self.config.plugin_registries);
            plugins.host.update(cx, |host, cx| {
                host.set_registries(sources);
                host.set_granted(granted, cx);
            });
        }
    }

    /// Tells the plugins that hear it that terminal pane `leaf` opened.
    // TODO(OQ-037): panes that were open before a plugin was found or
    // enabled are not told to it.
    pub(super) fn plugins_pane_opened(&mut self, leaf: LeafId, cx: &mut Context<Self>) {
        let (Some(plugins), Some(pane)) = (&self.plugins, self.panes.get(&leaf)) else {
            return;
        };
        let pane = pane.read(cx);
        let profile = pane.profile();
        let info = PaneInfo {
            title: pane.title().unwrap_or(&profile.name).to_owned(),
            cwd: pane.cwd().map(|cwd| cwd.display().to_string()),
            profile: profile.id.clone(),
            host: pane.ssh_target(),
        };
        plugins
            .host
            .update(cx, |host, cx| host.pane_opened(leaf, &info, cx));
    }

    pub(super) fn plugins_pane_closed(&mut self, leaf: LeafId, cx: &mut Context<Self>) {
        self.drop_requests_of(leaf, cx);
        if let Some(plugins) = &self.plugins {
            plugins
                .host
                .update(cx, |host, cx| host.pane_closed(leaf, cx));
        }
    }

    /// Makes the panels follow what the host lists (spec 0018, flow 5): a
    /// panel of a plugin that is enabled and usable now is made and
    /// registered, one whose plugin is disabled is removed, and each is
    /// told whether its plugin has stopped. Registered with the sidebar
    /// exactly as the built-in panels are, once the sidebar exists, and
    /// again on every sync: a manifest read again may say something new.
    pub(super) fn sync_plugin_panels(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(plugins) = &mut self.plugins else {
            return;
        };
        let listed = plugins.host.read(cx).panels();
        let sidebar = self.sidebar.as_ref().map(|hosted| hosted.sidebar.clone());
        let font = self.font.family.clone();
        let mut kept = Vec::with_capacity(listed.len());
        for listed in &listed {
            let id = PanelId::Plugin {
                plugin: listed.plugin.clone(),
                panel: listed.panel.clone(),
            };
            let known = plugins.panels.iter().position(|(known, _)| *known == id);
            let view = match known {
                Some(at) => plugins.panels.swap_remove(at).1,
                None => {
                    let view = cx.new(|cx| PluginPanel::new(font.clone(), window, cx));
                    let (plugin, panel) = (listed.plugin.clone(), listed.panel.clone());
                    cx.subscribe_in(&view, window, move |this, _, event, window, cx| {
                        this.plugin_panel_event(&plugin, &panel, event, window, cx);
                    })
                    .detach();
                    view
                }
            };
            view.update(cx, |view, cx| view.set_state(listed, font.clone(), cx));
            if let Some(sidebar) = &sidebar {
                let focus = view.clone();
                let panel = Panel {
                    id: id.clone(),
                    title: listed.title.clone().into(),
                    icon: panel_view::icon(listed.icon.as_ref(), cx),
                    plugin: Some(listed.name.clone().into()),
                    view: view.clone().into(),
                    focus: Rc::new(move |window, cx| {
                        focus.update(cx, |panel, cx| panel.focus(window, cx));
                    }),
                };
                sidebar.update(cx, |sidebar, cx| sidebar.register(panel, cx));
            }
            kept.push((id, view));
        }
        // What is left belongs to plugins that are no longer listed.
        for (id, _) in std::mem::replace(&mut plugins.panels, kept) {
            if let Some(sidebar) = &sidebar {
                sidebar.update(cx, |sidebar, cx| sidebar.remove(&id, cx));
            }
        }
    }

    /// Carries out what a plugin asked for (spec 0016, flow 4). The host
    /// already checked its rights and that the panel is the plugin's own.
    fn plugin_action(
        &mut self,
        plugin: &str,
        action: &Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(plugins) = &self.plugins else {
            return;
        };
        let host = plugins.host.clone();
        let view = |panel: &str| plugins.panel(plugin, panel).map(|(_, view)| view.clone());
        match action {
            Action::SetPanel {
                panel,
                items,
                revision,
            } => {
                let Some((id, view)) = plugins.panel(plugin, panel) else {
                    return;
                };
                let active = plugins.last_target.as_ref().map(|(last, _)| last);
                if revision.is_some_and(|r| r != plugins.revision || active != Some(id)) {
                    return;
                }
                view.update(cx, |view, cx| view.set_items(items.clone(), window, cx));
            }
            Action::AppendLog { panel, text } => {
                if let Some(view) = view(panel) {
                    view.update(cx, |view, cx| view.append_log(text, cx));
                }
            }
            Action::OpenPanel { panel } => {
                let Some(id) = plugins.panel(plugin, panel).map(|(id, _)| id.clone()) else {
                    return;
                };
                self.open_plugin_panel(plugin, id, window, cx);
            }
            Action::Notify { text } => host.update(cx, |host, cx| host.notify(plugin, text, cx)),
            Action::FillCommand { .. }
            | Action::RunCommand { .. }
            | Action::ReadOutput { .. }
            | Action::OpenTab { .. } => self.plugin_request(plugin, action, window, cx),
            // The host answers these itself.
            Action::Ready | Action::SetSettings { .. } => {}
        }
    }

    /// `open_panel` (spec 0018, flow 6): opens the sidebar on the plugin's
    /// panel `id` without moving the keyboard. The host let it through
    /// because the user acted on the plugin; it is still dropped while the
    /// keyboard is in another panel, so no panel is pulled away under
    /// typing.
    fn open_plugin_panel(
        &mut self,
        plugin: &str,
        id: PanelId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sidebar = self.hosted(window, cx).sidebar;
        let typing_elsewhere = {
            let sidebar = sidebar.read(cx);
            sidebar.has_focus(window, cx) && *sidebar.shown() != id
        };
        if typing_elsewhere {
            if let Some(plugins) = &self.plugins {
                let why = "`open_panel` was dropped: the keyboard is in another panel".to_owned();
                plugins
                    .host
                    .update(cx, |host, cx| host.dropped(plugin, why, cx));
            }
            return;
        }
        sidebar.update(cx, |sidebar, cx| sidebar.show_unasked(&id, cx));
    }

    /// What the user did in `panel` of `plugin`, told to the plugin; a
    /// command button's command is carried out too (spec 0016, Command
    /// buttons).
    fn plugin_panel_event(
        &mut self,
        plugin: &str,
        panel: &str,
        event: &PluginPanelEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = self.plugin_host() else {
            return;
        };
        if matches!(event, PluginPanelEvent::Restart)
            && let Some(plugins) = &mut self.plugins
        {
            plugins.last_target = None;
        }
        host.update(cx, |host, cx| match event {
            PluginPanelEvent::Action(id) | PluginPanelEvent::Command { id, .. } => {
                host.panel_action(plugin, panel, id, cx)
            }
            PluginPanelEvent::Input(text) => host.panel_input(plugin, panel, text, cx),
            PluginPanelEvent::Restart => host.restart(plugin, panel, cx),
        });
        if let PluginPanelEvent::Command { command, .. } = event {
            self.plugin_button(plugin, command.clone(), window, cx);
        }
    }

    /// A plugin's panel came on screen (`shown`) or left it: its plugin is
    /// told (spec 0018, Module surface).
    pub(super) fn plugin_panel_shown(&mut self, id: &PanelId, shown: bool, cx: &mut Context<Self>) {
        let (Some(plugins), PanelId::Plugin { plugin, panel }) = (&mut self.plugins, id) else {
            return;
        };
        plugins.last_target = None;
        plugins.host.update(cx, |host, cx| {
            if shown {
                host.panel_opened(plugin, panel, cx);
            } else {
                host.panel_closed(plugin, panel, cx);
            }
        });
    }

    pub(super) fn sync_plugin_target(
        &mut self,
        id: &PanelId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(plugins), PanelId::Plugin { plugin, panel }) = (&mut self.plugins, id) else {
            return;
        };
        let Some(granted) = plugins.host.read(cx).follows_pane(plugin) else {
            plugins.last_target = None;
            return;
        };
        let leaf = self.tabs.active().focused;
        let leaf = (granted && self.panes.contains_key(&leaf)).then_some(leaf);
        if plugins
            .last_target
            .as_ref()
            .is_some_and(|(last, pane)| last == id && *pane == leaf)
        {
            return;
        }
        plugins.last_target = Some((id.clone(), leaf));
        plugins.revision += 1;
        if let Some((_, view)) = plugins.panel(plugin, panel) {
            view.update(cx, |view, cx| view.set_items(Vec::new(), window, cx));
        }
        let target = leaf
            .and_then(|leaf| self.panes.get(&leaf))
            .map(|pane| pane.read(cx).plugin_target());
        plugins.host.update(cx, |host, cx| {
            host.panel_target(plugin, panel, target, plugins.revision, cx)
        });
    }

    pub(super) fn matches_plugin_target(&self, plugin: &str, leaf: LeafId, revision: u64) -> bool {
        self.plugins.as_ref().is_some_and(|state| state.revision == revision &&
            matches!(&state.last_target, Some((PanelId::Plugin {plugin: owner, ..}, Some(target))) if owner == plugin && *target == leaf))
    }

    fn plugin_restarted(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(plugins) = &mut self.plugins
            && matches!(&plugins.last_target, Some((PanelId::Plugin { plugin, .. }, _)) if plugin == id)
        {
            plugins.last_target = None;
            cx.notify();
        }
    }
}

/// Spec 0018, flows 5 and 6, AC9 and AC10; spec 0016, Events: the
/// workspace between the plugin host, the panels and the sidebar, against
/// real plugin processes in a folder of the test's own.
#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::commands::FocusSidebar;
    use crate::config::PluginSettings;
    use crate::layout::sidebar::tests::{Rig, local_and_two_hosts, rig};
    use crate::plugins::command::Command;
    use crate::plugins::panel::Item;
    use crate::plugins::tests::{
        Lab, grant, names, pids, run, settle, wait_for_events, wait_until,
    };
    use gpui::TestAppContext;
    use std::collections::BTreeMap;

    fn panel(plugin: &str, panel: &str) -> PanelId {
        PanelId::Plugin {
            plugin: plugin.into(),
            panel: panel.into(),
        }
    }

    fn granted(plugins: &[(&str, PluginSettings)]) -> BTreeMap<String, PluginSettings> {
        let named = plugins
            .iter()
            .map(|(id, plugin)| ((*id).to_owned(), plugin.clone()));
        named.collect()
    }

    /// Gives the workspace a host for the lab's plugins and waits for
    /// their panels. `start_plugins` can't be used: it reads the user's
    /// own plugins folder. So the host's events are handed to the
    /// workspace here, the way `start_plugins` hands them over.
    pub(in crate::layout) fn start(
        rig: &mut Rig<'_>,
        lab: &Lab,
        plugins: &[(&str, PluginSettings)],
    ) -> Entity<Host> {
        lab.ends_with(rig.cx);
        let (root, granted) = (lab.root(), granted(plugins));
        let host = rig.workspace.update_in(rig.cx, |workspace, window, cx| {
            // Advancing the click guard must not let silent-boot startup replace the lab host.
            workspace.booted = true;
            let host = cx.new(|cx| Host::new(Some(root), granted, cx));
            cx.subscribe_in(&host, window, |this, _, event, window, cx| match event {
                HostEvent::Notice(_) => {}
                HostEvent::PanelsChanged => this.sync_plugin_panels(window, cx),
                HostEvent::Restarted(id) => this.plugin_restarted(id, cx),
                HostEvent::Action { plugin, action } => {
                    this.plugin_action(plugin, action, window, cx);
                }
            })
            .detach();
            host.update(cx, |host, cx| host.discover(cx));
            workspace.plugins = Some(Plugins {
                last_target: None,
                revision: 0,
                host: host.clone(),
                panels: Vec::new(),
                requests: Vec::new(),
            });
            host
        });
        wait_until(rig.cx, "the plugins' panels", |cx| {
            host.read_with(cx, |host, _| !host.panels().is_empty())
        });
        rig.draw();
        host
    }

    /// Shows panel `id` in the sidebar, as a strip button does.
    fn show(rig: &mut Rig<'_>, id: &PanelId) {
        rig.workspace.update_in(rig.cx, |workspace, window, cx| {
            let sidebar = workspace.hosted(window, cx).sidebar;
            sidebar.update(cx, |sidebar, cx| sidebar.show(id, cx));
        });
        rig.draw();
    }

    #[gpui::test]
    fn visible_plugin_panel_follows_the_selected_terminal(cx: &mut TestAppContext) {
        let lab = Lab::new("workspace-panel-target");
        let panel_spec = "panels: [{ id: inventory, title: Inventory }]\nrights: [pane_info]\n";
        let ordinary = lab.plugin("ordinary", "stay", panel_spec);
        let follows = lab.plugin(
            "follows",
            "stay",
            &format!("{panel_spec}follow_pane: true\n"),
        );
        let mut rig = rig(&local_and_two_hosts(), cx);
        let allowed = || grant("stay", &[plugins::Right::PaneInfo], &[]);
        let host = start(
            &mut rig,
            &lab,
            &[("follows", allowed()), ("ordinary", allowed())],
        );
        rig.keys("ctrl-shift-s");
        show(&mut rig, &panel("follows", "inventory"));
        let got = wait_for_events(rig.cx, &follows, 2);
        assert_eq!(names(&got), ["panel_opened", "panel_target"]);
        assert_eq!(got[1]["target"], serde_json::json!({ "kind": "local" }));

        rig.keys("alt-2");
        let got = wait_for_events(rig.cx, &follows, 3);
        assert_eq!(got[2]["target"]["kind"], "ssh");
        assert_eq!(got[2]["target"]["host"], "me@prod.example.com");

        let local = got[1]["revision"].as_u64().expect("local revision");
        let ssh = got[2]["revision"].as_u64().expect("SSH revision");
        assert_ne!(local, ssh);
        let inventory = view(&mut rig, "follows", "inventory");
        let row = |name: &str| Item::Text { text: name.into() };
        let reply = |revision, name| Action::SetPanel {
            panel: "inventory".into(),
            revision: Some(revision),
            items: vec![row(name)],
        };
        carry_out(&mut rig, "follows", reply(ssh, "on prod"));
        inventory.read_with(rig.cx, |view, _| assert_eq!(view.items(), [row("on prod")]));
        carry_out(&mut rig, "follows", reply(local, "old local result"));
        inventory.read_with(rig.cx, |view, _| assert_eq!(view.items(), [row("on prod")]));

        let revoked = granted(&[
            ("follows", grant("stay", &[], &[])),
            ("ordinary", allowed()),
        ]);
        host.update(rig.cx, |host, cx| host.set_granted(revoked, cx));
        let got = wait_for_events(rig.cx, &follows, 4);
        assert_eq!(got[3]["event"], "panel_target");
        assert_eq!(got[3].get("target"), Some(&serde_json::Value::Null));

        show(&mut rig, &panel("ordinary", "inventory"));
        rig.keys("alt-3");
        rig.keys("ctrl-shift-s");
        let got = wait_for_events(rig.cx, &ordinary, 2);
        assert_eq!(names(&got), ["panel_opened", "panel_closed"]);
        assert_eq!(
            names(&wait_for_events(rig.cx, &follows, 5))[4],
            "panel_closed"
        );
    }

    #[gpui::test]
    fn a_split_button_and_its_confirmation_keep_the_selected_target(cx: &mut TestAppContext) {
        let lab = Lab::new("workspace-split-target");
        let plugin = lab.plugin(
            "actions",
            "stay",
            "panels: [{ id: main, title: Main }]\nrights: [pane_info, open_tab]\nfollow_pane: true\n",
        );
        let mut rig = rig(&local_and_two_hosts(), cx);
        let rights = [plugins::Right::PaneInfo, plugins::Right::OpenTab];
        let host = start(&mut rig, &lab, &[("actions", grant("stay", &rights, &[]))]);
        rig.keys("ctrl-shift-s");
        show(&mut rig, &panel("actions", "main"));
        let local = wait_for_events(rig.cx, &plugin, 2)[1]["revision"]
            .as_u64()
            .unwrap();
        rig.keys("alt-2");
        let remote = wait_for_events(rig.cx, &plugin, 3)[2]["revision"]
            .as_u64()
            .unwrap();
        let button = |rig: &mut Rig<'_>, revision, confirm_on_click| {
            rig.workspace.update_in(rig.cx, |workspace, window, cx| {
                workspace.plugin_button(
                    "actions",
                    crate::plugins::command::Command::OpenSplit {
                        argv: vec!["hostname".into()],
                        title: "Engine".into(),
                        revision,
                        confirm_on_click,
                    },
                    window,
                    cx,
                );
            });
        };
        let pending = |rig: &mut Rig<'_>| {
            rig.workspace.read_with(rig.cx, |workspace, _| {
                workspace.plugins.as_ref().unwrap().requests.len()
            })
        };
        button(&mut rig, local, false);
        assert_eq!(pending(&mut rig), 0, "a stale local button targeted SSH");
        button(&mut rig, remote, false);
        assert_eq!(pending(&mut rig), 1);
        rig.keys("alt-1");
        // Deny has no click guard. Answering on the wrong host must leave
        // the original confirmation alone.
        rig.run(crate::commands::DenyPluginRequest);
        assert_eq!(pending(&mut rig), 1);
        rig.keys("alt-2");
        rig.run(crate::commands::DenyPluginRequest);
        assert_eq!(pending(&mut rig), 0);

        button(&mut rig, local, true);
        let revoked = granted(&[("actions", grant("stay", &[plugins::Right::PaneInfo], &[]))]);
        host.update(rig.cx, |host, cx| host.set_granted(revoked, cx));
        let current = rig.workspace.read_with(rig.cx, |workspace, _| {
            workspace.plugins.as_ref().unwrap().revision
        });
        button(&mut rig, current, true);
        assert_eq!(pending(&mut rig), 0);
        rig.workspace.read_with(rig.cx, |workspace, _| {
            assert_eq!(workspace.tabs.active().root.leaves(), [2]);
        });
    }

    #[gpui::test]
    fn enter_on_a_settled_shell_preview_opens_one_split(cx: &mut TestAppContext) {
        let lab = Lab::new("workspace-shell-preview");
        let plugin = lab.plugin(
            "actions",
            "stay",
            "panels: [{ id: main, title: Main }]\nrights: [pane_info, open_tab]\nfollow_pane: true\n",
        );
        let mut rig = rig(&local_and_two_hosts(), cx);
        let rights = [plugins::Right::PaneInfo, plugins::Right::OpenTab];
        start(&mut rig, &lab, &[("actions", grant("stay", &rights, &[]))]);
        rig.keys("ctrl-shift-s");
        show(&mut rig, &panel("actions", "main"));
        let revision = wait_for_events(rig.cx, &plugin, 2)[1]["revision"]
            .as_u64()
            .unwrap();
        let preview = |argv: Vec<String>| Action::SetPanel {
            panel: "main".into(),
            revision: Some(revision),
            items: vec![Item::Button {
                id: "shell".into(),
                label: "Shell".into(),
                command: Some(crate::plugins::command::Command::OpenSplit {
                    argv,
                    title: "Preview".into(),
                    revision,
                    confirm_on_click: true,
                }),
            }],
        };
        let state = |rig: &mut Rig<'_>| {
            rig.workspace.read_with(rig.cx, |workspace, _| {
                (
                    workspace.tabs.active().root.leaves().len(),
                    workspace.plugins.as_ref().unwrap().requests.len(),
                )
            })
        };
        let guard = crate::sidebar::CLICK_GUARD;
        carry_out(&mut rig, "actions", preview(vec!["whoami".into()]));
        rig.cx.executor().advance_clock(guard);
        carry_out(&mut rig, "actions", preview(vec!["hostname".into()]));
        assert_eq!(state(&mut rig), (1, 0));
        rig.run(FocusSidebar);
        assert!(rig.sidebar_has_the_keyboard());
        rig.keys("down enter");
        assert_eq!(
            state(&mut rig),
            (1, 0),
            "the changed command needs its guard"
        );
        rig.cx.executor().advance_clock(guard);
        rig.keys("enter");
        assert_eq!(state(&mut rig), (2, 0), "one activation confirms one split");
    }

    /// What the plugin of the button tests declares: it follows the
    /// selected pane and may ask for both rights a split or edit needs.
    const BUTTONS: &str = concat!(
        "panels: [{ id: main, title: Main }]\n",
        "rights: [pane_info, open_tab, edit_file]\n",
        "follow_pane: true\n",
    );

    /// The file an edit button names. Its text must never reach the log.
    const COMPOSE: &str = "/srv/web stack/compose.yml";

    /// Longer than the 0.5 s Allow ignores after its bar appears.
    const ALLOW_TAKES_CLICKS: std::time::Duration = std::time::Duration::from_millis(600);

    /// A program that stays, so its split does too.
    fn staying() -> Vec<String> {
        vec![if cfg!(windows) { "cmd" } else { "sh" }.to_owned()]
    }

    fn split_button(revision: u64, confirm_on_click: bool) -> Command {
        Command::OpenSplit {
            argv: staying(),
            title: "Logs".into(),
            revision,
            confirm_on_click,
        }
    }

    fn edit_button(revision: u64, confirm_on_click: bool) -> Command {
        Command::EditFile {
            path: COMPOSE.into(),
            confirm_on_click,
            revision,
        }
    }

    /// A click on a command button of plugin `actions`.
    fn click(rig: &mut Rig<'_>, command: Command) {
        rig.workspace.update_in(rig.cx, |workspace, window, cx| {
            workspace.plugin_button("actions", command, window, cx);
        });
        rig.draw();
    }

    /// The revision of the target the plugin's panel has now.
    fn target_revision(rig: &mut Rig<'_>) -> u64 {
        rig.draw();
        rig.workspace.read_with(rig.cx, |workspace, _| {
            workspace.plugins.as_ref().unwrap().revision
        })
    }

    /// The requests waiting on a bar.
    fn waiting(rig: &mut Rig<'_>) -> usize {
        rig.workspace.read_with(rig.cx, |workspace, _| {
            workspace.plugins.as_ref().unwrap().requests.len()
        })
    }

    fn has_bar(rig: &mut Rig<'_>, pane: LeafId) -> bool {
        rig.workspace.update(rig.cx, |workspace, cx| {
            workspace.request_bar(pane, cx).is_some()
        })
    }

    /// The panes of the shown tab.
    fn panes(rig: &mut Rig<'_>) -> usize {
        rig.workspace.read_with(rig.cx, |workspace, _| {
            workspace.tabs.active().root.leaves().len()
        })
    }

    /// Whether `pane`'s file browser was made, which is where an edit of
    /// a file on its machine goes.
    fn has_file_browser(rig: &mut Rig<'_>, pane: LeafId) -> bool {
        rig.workspace.read_with(rig.cx, |workspace, _| {
            workspace
                .sftp
                .get(&pane)
                .is_some_and(|views| views.files.is_some())
        })
    }

    fn log_of_actions(rig: &mut Rig<'_>, host: &Entity<Host>) -> Vec<String> {
        host.read_with(rig.cx, |host, _| {
            host.log_of("actions").map(str::to_owned).collect()
        })
    }

    /// The log's lines that say a `kind` button was carried out.
    fn allowed(rig: &mut Rig<'_>, host: &Entity<Host>, kind: &str) -> usize {
        let said = log_of_actions(rig, host);
        let carried_out = said
            .iter()
            .filter(|line| line.contains(kind) && line.contains("allowed"));
        carried_out.count()
    }

    /// Allow from the palette, on the focused pane's bar, once it takes
    /// clicks.
    fn allow(rig: &mut Rig<'_>) {
        std::thread::sleep(ALLOW_TAKES_CLICKS);
        rig.run(crate::commands::AllowPluginRequest);
    }

    /// Spec 0016, Command buttons, "One confirmation, where the plugin
    /// chooses" [load-bearing]; plugin spec docker, AC8; T-113. An `edit_file`
    /// button with `confirm_on_click: true` is carried out on its click
    /// "at once, with no bar"; with it false "the click raises the Allow
    /// bar on the source pane" and nothing is edited before Allow. Either
    /// way a button of another target's revision does nothing (spec 0020,
    /// AC6), and a panel update alone edits nothing (spec 0020, AC7). The
    /// log gets "the same line … as a confirmed action", never the path.
    #[gpui::test]
    fn an_edit_button_is_confirmed_once_on_its_click_or_on_the_bar(cx: &mut TestAppContext) {
        let lab = Lab::new("workspace-edit-button");
        lab.plugin("actions", "stay", BUTTONS);
        let mut rig = rig(&local_and_two_hosts(), cx);
        let rights = [plugins::Right::PaneInfo, plugins::Right::EditFile];
        let host = start(&mut rig, &lab, &[("actions", grant("stay", &rights, &[]))]);
        rig.keys("ctrl-shift-s");
        show(&mut rig, &panel("actions", "main"));
        let local = target_revision(&mut rig);
        rig.keys("alt-2");
        let prod = target_revision(&mut rig);
        assert_ne!(local, prod, "another pane is another target");
        assert!(!has_file_browser(&mut rig, 2), "nothing was edited yet");

        // The button arriving is no click, whatever it says.
        let arrives = Action::SetPanel {
            panel: "main".into(),
            revision: Some(prod),
            items: vec![Item::Button {
                id: "edit-0".into(),
                label: "Edit file 1".into(),
                command: Some(edit_button(prod, true)),
            }],
        };
        carry_out(&mut rig, "actions", arrives);
        rig.cx.executor().advance_clock(crate::sidebar::CLICK_GUARD);
        rig.draw();
        assert!(
            !has_file_browser(&mut rig, 2),
            "a panel update edited a file"
        );
        assert_eq!(waiting(&mut rig), 0, "a panel update raised a bar");

        // The local pane's button, clicked with `prod` selected.
        for confirm_on_click in [true, false] {
            click(&mut rig, edit_button(local, confirm_on_click));
            assert_eq!(waiting(&mut rig), 0, "stale, {confirm_on_click}");
            assert!(
                !has_file_browser(&mut rig, 2),
                "stale, {confirm_on_click}: edited on another target"
            );
        }
        assert_eq!(allowed(&mut rig, &host, "edit_file"), 0);

        // The bar: one request on the source pane, nothing before Allow.
        click(&mut rig, edit_button(prod, false));
        assert_eq!(waiting(&mut rig), 1);
        assert!(has_bar(&mut rig, 2), "the bar isn't on the source pane");
        assert!(!has_file_browser(&mut rig, 2), "edited before Allow");
        assert_eq!(allowed(&mut rig, &host, "edit_file"), 0);
        allow(&mut rig);
        assert_eq!(waiting(&mut rig), 0);
        assert!(has_file_browser(&mut rig, 2), "Allow edited nothing");
        assert_eq!(allowed(&mut rig, &host, "edit_file"), 1);

        // The click: carried out at once, with no bar.
        show(&mut rig, &panel("actions", "main"));
        rig.keys("alt-3");
        let stage = target_revision(&mut rig);
        assert_ne!(prod, stage);
        assert!(!has_file_browser(&mut rig, 3));
        click(&mut rig, edit_button(prod, true));
        assert!(
            !has_file_browser(&mut rig, 3),
            "prod's button edited on stage"
        );
        assert_eq!(waiting(&mut rig), 0);
        click(&mut rig, edit_button(stage, true));
        assert_eq!(waiting(&mut rig), 0, "a confirmed click raised a bar");
        assert!(!has_bar(&mut rig, 3));
        assert!(has_file_browser(&mut rig, 3), "the click edited nothing");
        assert_eq!(allowed(&mut rig, &host, "edit_file"), 2);

        let said = log_of_actions(&mut rig, &host);
        assert!(
            !said
                .iter()
                .any(|line| line.contains(COMPOSE) || line.contains("compose.yml")),
            "the log holds the path: {said:?}"
        );
    }

    /// The same for `open_split` (plugin spec docker, AC8: Follow logs and Inspect
    /// full JSON; spec 0020, AC2 and AC6): with `confirm_on_click: true`
    /// one click opens one split with no bar; with it false the click
    /// raises one bar on the source pane and the split opens on Allow.
    /// Coming back to a pane is a new target: its old button is stale.
    #[gpui::test]
    fn a_split_button_is_confirmed_once_on_its_click_or_on_the_bar(cx: &mut TestAppContext) {
        let lab = Lab::new("workspace-split-button");
        lab.plugin("actions", "stay", BUTTONS);
        let mut rig = rig(&local_and_two_hosts(), cx);
        let rights = [plugins::Right::PaneInfo, plugins::Right::OpenTab];
        let host = start(&mut rig, &lab, &[("actions", grant("stay", &rights, &[]))]);
        rig.keys("ctrl-shift-s");
        show(&mut rig, &panel("actions", "main"));
        let before = target_revision(&mut rig);
        rig.keys("alt-2");
        let prod = target_revision(&mut rig);
        rig.keys("alt-1");
        let local = target_revision(&mut rig);
        assert_ne!(before, local, "switching away kept the old target");

        for stale in [before, prod] {
            for confirm_on_click in [true, false] {
                click(&mut rig, split_button(stale, confirm_on_click));
                assert_eq!(
                    (panes(&mut rig), waiting(&mut rig)),
                    (1, 0),
                    "revision {stale} of {local}, {confirm_on_click}"
                );
            }
        }
        assert_eq!(allowed(&mut rig, &host, "open_split"), 0);

        click(&mut rig, split_button(local, false));
        assert_eq!((panes(&mut rig), waiting(&mut rig)), (1, 1));
        assert!(has_bar(&mut rig, 1), "the bar isn't on the source pane");
        assert_eq!(allowed(&mut rig, &host, "open_split"), 0);
        allow(&mut rig);
        assert_eq!((panes(&mut rig), waiting(&mut rig)), (2, 0));
        assert_eq!(allowed(&mut rig, &host, "open_split"), 1);

        let now = target_revision(&mut rig);
        click(&mut rig, split_button(now, true));
        assert_eq!(
            (panes(&mut rig), waiting(&mut rig)),
            (3, 0),
            "one click confirms one split, with no bar"
        );
        assert_eq!(allowed(&mut rig, &host, "open_split"), 2);
    }

    /// Command buttons: a button "needs the same right as the action";
    /// plugin spec docker, AC8: "with the `open_tab` or `edit_file` right taken
    /// away … nothing opens"; spec 0020, AC5. Wherever the button would
    /// be confirmed, a click does nothing, and the log names the right.
    #[gpui::test]
    fn a_split_or_edit_button_without_its_right_does_nothing(cx: &mut TestAppContext) {
        let lab = Lab::new("workspace-button-rights");
        lab.plugin("actions", "stay", BUTTONS);
        let mut rig = rig(&local_and_two_hosts(), cx);
        let every = [
            plugins::Right::PaneInfo,
            plugins::Right::OpenTab,
            plugins::Right::EditFile,
        ];
        let host = start(&mut rig, &lab, &[("actions", grant("stay", &every, &[]))]);
        rig.keys("ctrl-shift-s");
        show(&mut rig, &panel("actions", "main"));
        rig.keys("alt-2");
        let revoked = granted(&[("actions", grant("stay", &[plugins::Right::PaneInfo], &[]))]);
        host.update(rig.cx, |host, cx| host.set_granted(revoked, cx));
        let current = target_revision(&mut rig);
        assert!(!has_file_browser(&mut rig, 2));

        let buttons = [
            ("edit_file", edit_button(current, true)),
            ("edit_file", edit_button(current, false)),
            ("open_tab", split_button(current, true)),
            ("open_tab", split_button(current, false)),
        ];
        for (ix, (right, button)) in buttons.into_iter().enumerate() {
            let what = format!("{button:?}");
            click(&mut rig, button);
            assert_eq!(waiting(&mut rig), 0, "{what}");
            assert_eq!(panes(&mut rig), 1, "{what}");
            assert!(!has_file_browser(&mut rig, 2), "{what}");
            let said = log_of_actions(&mut rig, &host);
            assert_eq!(said.len(), ix + 1, "{what}: {said:?}");
            assert!(said[ix].contains(right), "{what}: {said:?}");
            assert!(!said[ix].contains("allowed"), "{what}: {said:?}");
        }
    }

    #[gpui::test]
    fn settings_restart_resends_the_visible_panels_target(cx: &mut TestAppContext) {
        let lab = Lab::new("workspace-restart-panel-target");
        let folder = lab.plugin(
            "docker",
            "stay",
            "panels: [{ id: inventory, title: Inventory }]\nrights: [pane_info]\nfollow_pane: true\n",
        );
        let mut rig = rig(&local_and_two_hosts(), cx);
        let host = start(
            &mut rig,
            &lab,
            &[("docker", grant("stay", &[plugins::Right::PaneInfo], &[]))],
        );
        rig.keys("alt-2");
        rig.keys("ctrl-shift-s");
        show(&mut rig, &panel("docker", "inventory"));
        let before = wait_for_events(rig.cx, &folder, 2);
        assert_eq!(before[1]["target"]["host"], "me@prod.example.com");

        host.update(rig.cx, |host, cx| host.restart_plugin("docker", cx));
        let after = wait_for_events(rig.cx, &folder, 3);
        assert_eq!(pids(&folder).len(), 2);
        assert_eq!(after[2]["event"], "panel_target");
        assert_eq!(after[2]["panel"], "inventory");
        assert_eq!(after[2]["target"], before[1]["target"]);
        assert_ne!(after[2]["revision"], before[1]["revision"]);
    }

    /// The view of `plugin`'s `panel`.
    pub(in crate::layout) fn view(
        rig: &mut Rig<'_>,
        plugin: &str,
        panel: &str,
    ) -> Entity<PluginPanel> {
        rig.workspace.read_with(rig.cx, |workspace, _| {
            let plugins = workspace.plugins.as_ref().expect("the host was started");
            let (_, view) = plugins.panel(plugin, panel).expect("the panel was made");
            view.clone()
        })
    }

    /// Whether the sidebar ignores clicks right now.
    fn sidebar_ignores_clicks(rig: &mut Rig<'_>) -> bool {
        rig.workspace.read_with(rig.cx, |workspace, cx| {
            let hosted = workspace.sidebar.as_ref().expect("the sidebar was used");
            hosted.sidebar.read(cx).ignores_clicks()
        })
    }

    /// Carries out `action` of `plugin`, as when the host hands it over.
    fn carry_out(rig: &mut Rig<'_>, plugin: &str, action: Action) {
        rig.workspace.update_in(rig.cx, |workspace, window, cx| {
            workspace.plugin_action(plugin, &action, window, cx);
        });
        rig.draw();
    }

    /// Spec 0018, flow 5, Order and AC9: plugins' panels "appear through
    /// the same registration the built-in panels use": the strip reads
    /// Files, SSH hosts, then the plugins' by plugin name ignoring case
    /// (the name, not the folder), each plugin's in manifest order.
    /// Module surface: a plugin's panel coming on screen and leaving it
    /// are its `panel_opened` and `panel_closed`, also when the sidebar
    /// closes and opens; listing a panel starts no plugin, and the
    /// keyboard stays in the shell. A disabled plugin's panels leave, and
    /// "if the shown panel leaves, Files is shown".
    #[gpui::test]
    fn a_plugins_panels_are_in_the_strip_and_showing_one_tells_its_plugin(cx: &mut TestAppContext) {
        let lab = Lab::new("workspace-panels");
        let argv = serde_json::to_string(&run("stay")).expect("an argv is JSON");
        let manifest = |id: &str, name: &str, panels: &str| {
            format!("api: 1\nid: {id}\nname: {name}\nrun: {argv}\npanels: [{panels}]\n")
        };
        let two = "{ id: two, title: Two }, { id: one, title: One }";
        let alpha = lab.folder("zz", &manifest("zz", "alpha", two));
        let zeta = lab.folder("aa", &manifest("aa", "Zeta", "{ id: only, title: Only }"));
        let mut rig = rig(&local_and_two_hosts(), cx);
        let enabled = || grant("stay", &[], &[]);
        let host = start(&mut rig, &lab, &[("zz", enabled()), ("aa", enabled())]);

        rig.keys("ctrl-shift-s");
        assert_eq!(
            rig.strip(),
            [
                PanelId::Files,
                PanelId::Hosts,
                panel("zz", "two"),
                panel("zz", "one"),
                panel("aa", "only"),
            ]
        );
        settle(rig.cx);
        for folder in [&alpha, &zeta] {
            assert_eq!(pids(folder), [""; 0], "a listed panel started its plugin");
        }

        show(&mut rig, &panel("zz", "two"));
        show(&mut rig, &panel("zz", "one"));
        rig.keys("ctrl-shift-s");
        rig.keys("ctrl-shift-s");
        let got = wait_for_events(rig.cx, &alpha, 5);
        let told: Vec<(&str, &str)> = names(&got)
            .into_iter()
            .zip(
                got.iter()
                    .map(|event| event["panel"].as_str().unwrap_or("")),
            )
            .collect();
        assert_eq!(
            told,
            [
                ("panel_opened", "two"),
                ("panel_closed", "two"),
                ("panel_opened", "one"),
                ("panel_closed", "one"),
                ("panel_opened", "one"),
            ]
        );
        assert!(rig.pane_has_the_keyboard(1), "a panel took the keyboard");
        settle(rig.cx);
        assert_eq!(pids(&alpha).len(), 1);
        assert_eq!(pids(&zeta), [""; 0], "another plugin's panel started it");

        let disabled = PluginSettings {
            enabled: false,
            ..enabled()
        };
        let now = granted(&[("zz", disabled), ("aa", enabled())]);
        host.update(rig.cx, |host, cx| host.set_granted(now, cx));
        assert_eq!(
            rig.strip(),
            [PanelId::Files, PanelId::Hosts, panel("aa", "only")]
        );
        let saved = rig.saved();
        assert!(saved.open, "a panel leaving closed the sidebar");
        assert_eq!(saved.panel, "files");
    }

    /// Spec 0018, flow 6 [load-bearing] and AC10: after the user acted in
    /// one of a plugin's panels with the sidebar closed, its `open_panel`
    /// "opens the sidebar if needed and shows the panel, without focus",
    /// and the sidebar ignores clicks for the 0.5 s after. The click
    /// reaches the plugin as `panel_action`, and the panel coming up as
    /// `panel_opened`.
    #[gpui::test]
    fn an_open_panel_after_the_users_act_shows_the_panel_without_the_keyboard(
        cx: &mut TestAppContext,
    ) {
        let lab = Lab::new("workspace-open-panel");
        let panels = "panels: [{ id: containers, title: Containers }, { id: logs, title: Logs }]\n";
        let docker = lab.plugin("docker", "stay", panels);
        let ask = "{\"action\":\"open_panel\",\"panel\":\"containers\"}\n";
        std::fs::write(docker.join("say"), ask).expect("write say");
        let mut rig = rig(&local_and_two_hosts(), cx);
        start(&mut rig, &lab, &[("docker", grant("stay", &[], &[]))]);
        assert!(!rig.saved().open);

        // A click on a button of its panel `logs`.
        let logs = view(&mut rig, "docker", "logs");
        logs.update(rig.cx, |_, cx| {
            cx.emit(PluginPanelEvent::Action("refresh".into()));
        });
        wait_until(rig.cx, "the plugin's panel to be shown", |cx| {
            rig.workspace
                .read_with(cx, |workspace, cx| workspace.saved_sidebar(cx).open)
        });
        rig.draw();
        assert_eq!(rig.saved().panel, "plugin.docker.containers");
        assert!(
            rig.pane_has_the_keyboard(1),
            "`open_panel` took the keyboard"
        );
        assert!(!rig.sidebar_has_the_keyboard());
        assert!(sidebar_ignores_clicks(&mut rig), "a click right after it");

        let got = wait_for_events(rig.cx, &docker, 2);
        assert_eq!(names(&got), ["panel_action", "panel_opened"]);
        assert_eq!(got[0]["panel"], "logs");
        assert_eq!(got[0]["id"], "refresh");
        assert_eq!(got[1]["panel"], "containers");
    }

    /// Spec 0018, flow 6 [load-bearing]: "while the keyboard is in
    /// another panel, it is dropped with a line in the plugin's log", so
    /// a plugin can't "pull a panel away under typing"; with the keyboard
    /// back in the shell it is carried out. Spec 0016, Actions: a
    /// `set_panel` fills the panel it names and no other.
    #[gpui::test]
    fn an_open_panel_while_the_keyboard_is_in_another_panel_is_dropped(cx: &mut TestAppContext) {
        let lab = Lab::new("workspace-typing");
        let panels = "panels: [{ id: containers, title: Containers }, { id: logs, title: Logs }]\n";
        lab.plugin("docker", "stay", panels);
        let mut rig = rig(&local_and_two_hosts(), cx);
        let host = start(&mut rig, &lab, &[("docker", grant("stay", &[], &[]))]);
        let open = || Action::OpenPanel {
            panel: "containers".into(),
        };
        let log = |rig: &mut Rig<'_>| -> Vec<String> {
            host.read_with(rig.cx, |host, _| {
                host.log_of("docker").map(str::to_owned).collect()
            })
        };

        rig.run(FocusSidebar);
        assert!(rig.sidebar_has_the_keyboard(), "not in the Files panel");
        carry_out(&mut rig, "docker", open());
        assert_eq!(rig.saved().panel, "files", "pulled away under typing");
        assert!(rig.sidebar_has_the_keyboard());
        assert!(!sidebar_ignores_clicks(&mut rig), "nothing came up");
        let said = log(&mut rig);
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].contains("open_panel"), "{said:?}");

        rig.keys("escape");
        assert!(rig.pane_has_the_keyboard(1));
        carry_out(&mut rig, "docker", open());
        assert_eq!(rig.saved().panel, "plugin.docker.containers");
        assert!(
            rig.pane_has_the_keyboard(1),
            "`open_panel` took the keyboard"
        );
        assert_eq!(log(&mut rig).len(), 1, "carried out, yet logged as dropped");

        let (containers, logs) = (
            view(&mut rig, "docker", "containers"),
            view(&mut rig, "docker", "logs"),
        );
        let fill = Action::SetPanel {
            revision: None,
            panel: "logs".into(),
            items: vec![Item::Text {
                text: "pulling".into(),
            }],
        };
        carry_out(&mut rig, "docker", fill);
        let changed = |rig: &mut Rig<'_>, view: &Entity<PluginPanel>| {
            view.read_with(rig.cx, |view, _| view.ignores_clicks())
        };
        assert!(
            changed(&mut rig, &logs),
            "the `set_panel` didn't reach its panel"
        );
        assert!(!changed(&mut rig, &containers), "it filled another panel");
        assert!(
            rig.pane_has_the_keyboard(1),
            "`set_panel` took the keyboard"
        );
    }

    /// Spec 0016, flow 1, Looking again and AC11, in the sidebar: after a
    /// look at the folders, a plugin "whose folder didn't change keeps …
    /// its panel's log", so its panel is the view it was, with what the
    /// plugin drew in it; a swapped plugin's panels "stay in place and are
    /// drawn from the new manifest"; "deleting the folder removes the
    /// entry and its panels". No plugin here ever runs.
    #[gpui::test]
    fn a_look_keeps_an_unchanged_plugins_panel_and_redraws_a_swapped_ones(cx: &mut TestAppContext) {
        let lab = Lab::new("workspace-look");
        let argv = serde_json::to_string(&run("stay")).expect("an argv is JSON");
        let manifest = |id: &str, name: &str, version: &str, title: &str| {
            format!(
                "api: 1\nid: {id}\nname: {name}\nversion: \"{version}\"\nrun: {argv}\n\
                 panels: [{{ id: main, title: {title} }}]\n"
            )
        };
        lab.folder("demo", &manifest("demo", "Demo", "1.0", "Main"));
        let leaves = lab.folder("leaves", &manifest("leaves", "Leaves", "1.0", "Gone"));
        lab.folder("other", &manifest("other", "Other", "1.0", "Logs"));
        let mut rig = rig(&local_and_two_hosts(), cx);
        let enabled = || grant("stay", &[], &[]);
        let all = [
            ("demo", enabled()),
            ("leaves", enabled()),
            ("other", enabled()),
        ];
        let host = start(&mut rig, &lab, &all);
        rig.keys("ctrl-shift-s");
        let plugins = |ids: &[&str]| -> Vec<PanelId> {
            let built_in = [PanelId::Files, PanelId::Hosts].into_iter();
            built_in
                .chain(ids.iter().map(|id| panel(id, "main")))
                .collect()
        };
        assert_eq!(rig.strip(), plugins(&["demo", "leaves", "other"]));
        let drawn_as = |rig: &mut Rig<'_>, plugin: &str| {
            rig.draw();
            rig.workspace.read_with(rig.cx, |workspace, cx| {
                let hosted = workspace.sidebar.as_ref().expect("the sidebar was used");
                hosted.sidebar.read(cx).drawn_as(&panel(plugin, "main"))
            })
        };
        let as_listed = |title: &str, name: &str| Some((title.to_owned(), Some(name.to_owned())));
        assert_eq!(drawn_as(&mut rig, "demo"), as_listed("Main", "Demo"));
        let kept = view(&mut rig, "other", "main");
        let drew = vec![Item::Text {
            text: "3 containers".into(),
        }];
        let fill = Action::SetPanel {
            panel: "main".into(),
            revision: None,
            items: drew.clone(),
        };
        carry_out(&mut rig, "other", fill);
        kept.read_with(rig.cx, |view, _| assert_eq!(view.items(), drew));

        lab.folder("demo", &manifest("demo", "Demo two", "1.1", "Main two"));
        std::fs::remove_dir_all(&leaves).expect("remove a plugin's folder");
        host.update(rig.cx, |host, cx| host.discover(cx));
        wait_until(rig.cx, "the look at the folders", |cx| {
            host.read_with(cx, |host, _| host.state("leaves").is_none())
        });

        assert_eq!(rig.strip(), plugins(&["demo", "other"]), "the strip");
        let still = view(&mut rig, "other", "main");
        assert_eq!(
            still.entity_id(),
            kept.entity_id(),
            "its panel was made anew"
        );
        still.read_with(rig.cx, |view, _| assert_eq!(view.items(), drew));
        assert_eq!(drawn_as(&mut rig, "other"), as_listed("Logs", "Other"));
        settle(rig.cx);
        for id in ["demo", "other"] {
            assert_eq!(pids(&lab.root().join(id)), [""; 0], "{id} was started");
        }
        assert_eq!(
            drawn_as(&mut rig, "demo"),
            as_listed("Main two", "Demo two"),
            "the swapped plugin's panel is drawn from the old manifest"
        );
    }
}
