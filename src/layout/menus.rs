//! The right-click menus of a tab and of a pane's grab handle, and what
//! their items do that no other module does: cloning a tab, and starting
//! a pane's program again (spec 0023).

use super::Workspace;
use super::closing::Closing;
use super::tabs::TabId;
use super::tree::{Axis, LeafId};
use crate::commands::{
    CloneTab, CloseOtherTabs, CloseTab, RenameTab, RestartPane, RestartTab, ZoomPane,
};
use gpui::{
    Context, Deferred, DismissEvent, Div, Entity, Focusable, InteractiveElement, ParentElement,
    Pixels, Point, Subscription, Window, anchored, deferred, px,
};
use gpui_component::menu::{PopupMenu, PopupMenuItem};

/// What a menu was opened on: the tab or pane its items act on, which
/// needn't be the shown tab or the focused pane.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Target {
    Tab(TabId),
    Pane(LeafId),
}

#[derive(Clone, Copy, PartialEq)]
enum Item {
    SplitRight,
    SplitDown,
    Zoom,
    Clone,
    Rename,
    Close,
    CloseOthers,
    Restart,
}

impl Target {
    fn items(self) -> &'static [(&'static str, Item)] {
        match self {
            Target::Tab(_) => &[
                ("Clone", Item::Clone),
                ("Rename", Item::Rename),
                ("Close", Item::Close),
                ("Close others", Item::CloseOthers),
                ("Restart", Item::Restart),
            ],
            Target::Pane(_) => &[
                ("Split right", Item::SplitRight),
                ("Split down", Item::SplitDown),
                ("Zoom", Item::Zoom),
                ("Clone", Item::Clone),
                ("Close", Item::Close),
                ("Restart", Item::Restart),
            ],
        }
    }
}

/// The menu that is open now, drawn where the pointer was.
pub(super) struct OpenMenu {
    menu: Entity<PopupMenu>,
    position: Point<Pixels>,
    _dismissed: Subscription,
}

impl Workspace {
    /// Opens `target`'s menu at `position`, in place of any open one, with
    /// the keyboard in it so Escape closes it.
    pub(super) fn open_menu(
        &mut self,
        target: Target,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Target::Pane(leaf) = target {
            self.tabs.focus(leaf);
        }
        let workspace = cx.entity().downgrade();
        let alone = self.tabs.tabs().len() == 1;
        let menu = PopupMenu::build(window, cx, move |mut menu, _, _| {
            for &(label, item) in target.items() {
                let workspace = workspace.clone();
                let entry = PopupMenuItem::new(label)
                    .disabled(item == Item::CloseOthers && alone)
                    // After the menu is gone: it hands the keyboard back as
                    // it goes, which would end a rename that began first.
                    .on_click(move |_, window, cx| {
                        let workspace = workspace.clone();
                        window.defer(cx, move |window, cx| {
                            let _ = workspace.update(cx, |workspace, cx| {
                                workspace.pick(target, item, window, cx);
                            });
                        });
                    });
                menu = menu.item(entry);
            }
            menu
        });
        let dismissed =
            cx.subscribe_in(&menu, window, |this, menu, _: &DismissEvent, window, cx| {
                // A menu that was replaced says so too, after the fact.
                if this.menu.as_ref().is_none_or(|open| open.menu != *menu) {
                    return;
                }
                this.menu = None;
                if menu.focus_handle(cx).is_focused(window) || window.focused(cx).is_none() {
                    this.focus_active(window, cx);
                }
                cx.notify();
            });
        menu.focus_handle(cx).focus(window, cx);
        self.menu = Some(OpenMenu {
            menu,
            position,
            _dismissed: dismissed,
        });
        cx.notify();
    }

    fn pick(&mut self, target: Target, item: Item, window: &mut Window, cx: &mut Context<Self>) {
        match target {
            Target::Tab(id) => {
                let Some(ix) = self.tabs.index_of(id) else {
                    return;
                };
                match item {
                    Item::Clone => self.clone_tab(ix, window, cx),
                    Item::Rename => self.start_rename(ix, window, cx),
                    Item::Close => self.ask_close_tab(ix, window, cx),
                    Item::CloseOthers => self.close(Closing::OtherTabs(id), window, cx),
                    Item::Restart => self.restart_tab(ix, window, cx),
                    Item::SplitRight | Item::SplitDown | Item::Zoom => {}
                }
            }
            Target::Pane(leaf) => {
                if !self.tabs.focus(leaf) {
                    return;
                }
                match item {
                    Item::SplitRight => self.split(Axis::Row, None, window, cx),
                    Item::SplitDown => self.split(Axis::Column, None, window, cx),
                    Item::Zoom => {
                        self.tabs.toggle_zoom();
                        self.show_active(window, cx);
                    }
                    // Beside it where there is room, else below.
                    Item::Clone => {
                        let axis = [Axis::Row, Axis::Column]
                            .into_iter()
                            .find(|&axis| self.has_room(axis, window));
                        if let Some(axis) = axis {
                            self.split(axis, None, window, cx);
                        }
                    }
                    Item::Close => self.close(Closing::Pane(leaf), window, cx),
                    Item::Restart => {
                        self.restart_pane(leaf, window, cx);
                        self.show_active(window, cx);
                    }
                    Item::Rename | Item::CloseOthers => {}
                }
            }
        }
    }

    /// A new tab right after tab `ix`, shown, with one pane like the
    /// tab's focused one: its profile and working directory, never its
    /// program or output.
    fn clone_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(source) = self.tabs.tabs().get(ix).map(|tab| tab.focused) else {
            return;
        };
        let (profile, cwd) = self.like(source, cx);
        let leaf = self.tabs.new_tab();
        self.tabs.move_tab(self.tabs.tabs().len() - 1, ix + 1);
        self.spawn_pane(leaf, profile, cwd, window, cx);
        self.show_active(window, cx);
    }

    /// Restarts each terminal pane of tab `ix`.
    fn restart_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.tabs().get(ix) else {
            return;
        };
        for leaf in tab.root.leaves() {
            self.restart_pane(leaf, window, cx);
        }
        self.show_active(window, cx);
    }

    /// Stops the program of terminal pane `leaf` and starts its profile, as
    /// configured now, in its place and working directory. A new pane takes
    /// the old one's place, so nothing of the old program's output stays.
    /// A files pane, and a restored pane whose tab was never shown, are
    /// left as they are.
    fn restart_pane(&mut self, leaf: LeafId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pane) = self.panes.remove(&leaf) else {
            return;
        };
        let (profile, cwd) = {
            let pane = pane.read(cx);
            (
                self.config.profile_or_default(&pane.profile().id),
                pane.cwd(),
            )
        };
        self.pane_subscriptions.remove(&leaf);
        pane.update(cx, |pane, _| pane.shutdown());
        self.plugins_pane_closed(leaf, cx);
        self.spawn_pane(leaf, profile, cwd, window, cx);
    }

    /// Adds the open menu, and the tab and pane commands its items share
    /// with the palette, to the workspace's root element.
    pub(super) fn with_menu_commands(&self, root: Div, cx: &mut Context<Self>) -> Div {
        let menu: Option<Deferred> = self.menu.as_ref().map(|open| {
            deferred(
                anchored()
                    .position(open.position)
                    .snap_to_window_with_margin(px(8.))
                    .child(open.menu.clone()),
            )
            .with_priority(1)
        });
        root.on_action(cx.listener(|this, _: &ZoomPane, window, cx| {
            this.tabs.toggle_zoom();
            this.save_soon(window, cx);
            cx.notify();
        }))
        .on_action(cx.listener(|this, _: &CloseTab, window, cx| {
            this.ask_close_tab(this.tabs.active_index(), window, cx);
        }))
        .on_action(cx.listener(|this, _: &RenameTab, window, cx| {
            this.start_rename(this.tabs.active_index(), window, cx);
        }))
        .on_action(cx.listener(|this, _: &CloneTab, window, cx| {
            this.clone_tab(this.tabs.active_index(), window, cx);
        }))
        .on_action(cx.listener(|this, _: &CloseOtherTabs, window, cx| {
            let keep = this.tabs.active().id;
            this.close(Closing::OtherTabs(keep), window, cx);
        }))
        .on_action(cx.listener(|this, _: &RestartTab, window, cx| {
            this.restart_tab(this.tabs.active_index(), window, cx);
        }))
        .on_action(cx.listener(|this, _: &RestartPane, window, cx| {
            let leaf = this.tabs.active().focused;
            this.restart_pane(leaf, window, cx);
            this.show_active(window, cx);
        }))
        .children(menu)
    }
}

#[cfg(test)]
mod tests {
    use super::Target;
    use crate::commands::{CloneTab, CloseOtherTabs, GoToTab, RestartPane, RestartTab, ZoomPane};
    use crate::config::tests::TempDir;
    use crate::config::{self, Config, TabBarSide};
    use crate::layout::sidebar::tests::Rig;
    use crate::layout::tests::open_workspace;
    use crate::layout::tree::{Axis, Direction, LeafId, Node};
    use crate::layout::{Boot, BootPane};
    use crate::session::Session;
    use crate::session::tests::{files_leaf, leaf, split, tab};
    use crate::terminal::pty::{Command, GridSize};
    use crate::terminal::{FontSettings, Launch, Start};
    use crate::theme;
    use crate::timing::Timing;
    use gpui::{
        ClipboardItem, EntityId, Modifiers, MouseButton, Pixels, Point, TestAppContext, point,
    };
    use gpui_component::WindowExt;
    use std::path::Path;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    /// Two local profiles, `cat` (the default) and `other`. Both run
    /// `cat`, which waits on its input and ends when its pane does, so a
    /// test starts real programs and connects to nothing.
    fn two_profiles() -> Config {
        let loaded = config::parse(concat!(
            "default_profile: cat\n",
            "profiles:\n",
            "  cat:\n",
            "    type: local\n",
            "    command: [cat]\n",
            "  other:\n",
            "    type: local\n",
            "    command: [cat]\n",
        ));
        assert!(loaded.notices.is_empty(), "{:?}", loaded.notices);
        loaded.config
    }

    /// Three tabs, the first shown: `cat` (pane 1); `cat` (pane 2) beside
    /// `other` (pane 3, focused); `cat` (pane 4). The second and third
    /// were never shown, so their panes haven't started.
    fn three_tabs() -> Session {
        let pair = split(
            Axis::Row,
            0.5,
            leaf(2, "cat", None, None),
            leaf(3, "other", None, None),
        );
        let tabs = vec![
            tab(leaf(1, "cat", None, None), 1),
            tab(pair, 3),
            tab(leaf(4, "cat", None, None), 4),
        ];
        Session::new(None, tabs, 0)
    }

    /// Two tabs, the first shown: `cat` (pane 1, focused) on the left of
    /// `cat` (pane 2) stacked over `other` (pane 3); then `cat` (pane 4).
    fn a_split_tab() -> Session {
        let stacked = split(
            Axis::Column,
            0.5,
            leaf(2, "cat", None, None),
            leaf(3, "other", None, None),
        );
        let panes = split(Axis::Row, 0.5, leaf(1, "cat", None, None), stacked);
        let tabs = vec![tab(panes, 1), tab(leaf(4, "cat", None, None), 4)];
        Session::new(None, tabs, 0)
    }

    /// One tab of one `cat` (pane 1).
    fn one_tab() -> Session {
        Session::new(None, vec![tab(leaf(1, "cat", None, None), 1)], 0)
    }

    /// Three tabs, the first shown: `cat` (pane 1); `cat` (pane 2,
    /// focused) beside `other` (pane 3) stacked over a files pane on
    /// Local at `folder` (pane 5); `cat` (pane 4).
    fn a_tab_with_a_files_pane(folder: &Path) -> Session {
        let stacked = split(
            Axis::Column,
            0.5,
            leaf(3, "other", None, None),
            files_leaf(5, None, folder.to_str()),
        );
        let tabs = vec![
            tab(leaf(1, "cat", None, None), 1),
            tab(
                split(Axis::Row, 0.5, leaf(2, "cat", None, None), stacked),
                2,
            ),
            tab(leaf(4, "cat", None, None), 4),
        ];
        Session::new(None, tabs, 0)
    }

    /// The tab menu's items in the spec's order: Down that many times
    /// reaches one.
    #[derive(Clone, Copy)]
    enum OnTab {
        Clone = 1,
        Rename,
        Close,
        CloseOthers,
        Restart,
    }

    /// The pane menu's items in the spec's order.
    #[derive(Clone, Copy)]
    enum OnPane {
        SplitRight = 1,
        SplitDown,
        Zoom,
        Clone,
        Close,
        Restart,
    }

    /// A tab as the layout holds it: its name, tree, focused and zoomed
    /// pane.
    type TabState = (Option<String>, Node, LeafId, Option<LeafId>);

    /// A workspace whose panes run real programs, driven with the mouse
    /// and the keyboard like the running app.
    struct Menus<'a> {
        rig: Rig<'a>,
    }

    /// `session` under `config` in a test window. The shown tab's panes
    /// run their profile's program from the start, as after a real boot,
    /// except the `waiting` ones: those wait for Enter, as a restored SSH
    /// pane does.
    fn open<'a>(
        session: &Session,
        config: Config,
        waiting: &[LeafId],
        cx: &'a mut TestAppContext,
    ) -> Menus<'a> {
        // Each program runs on a PTY thread of its own.
        cx.executor().allow_parking();
        let font = FontSettings::from_config(&config.font);
        let boot = Boot::restore(session, (1200.0, 800.0), |saved, area| {
            let profile = config.profile(&saved.profile).expect("a known profile");
            let start = match waiting.contains(&saved.id) {
                true => Start::OnEnter(String::new()),
                false => Start::Now(GridSize::fit(area, font.estimated_cell())),
            };
            BootPane {
                start,
                launch: Launch {
                    command: Command::of_profile(&profile),
                    cwd: saved.cwd.clone(),
                    timing: Arc::new(Timing::new(Instant::now())),
                },
                profile: (&profile).into(),
                theme: theme::DARK,
                title: None,
            }
        })
        .expect("a session with tabs");
        let (workspace, cx) = open_workspace(boot, config, cx);
        // What waits for the first frame (the config watcher, plugins,
        // the history) isn't under test and would read the real config.
        workspace.update(cx, |workspace, _| workspace.booted = true);
        Menus {
            rig: Rig { workspace, cx },
        }
    }

    impl Menus<'_> {
        /// Each tab's panes in the order of its tree, and the shown tab.
        fn layout(&mut self) -> (Vec<Vec<LeafId>>, usize) {
            self.rig.workspace.read_with(self.rig.cx, |workspace, _| {
                let tabs = workspace.tabs.tabs().iter();
                (
                    tabs.map(|tab| tab.root.leaves()).collect(),
                    workspace.tabs.active_index(),
                )
            })
        }

        fn tab_state(&mut self, ix: usize) -> TabState {
            self.rig.workspace.read_with(self.rig.cx, |workspace, _| {
                let tab = &workspace.tabs.tabs()[ix];
                (tab.name.clone(), tab.root.clone(), tab.focused, tab.zoomed)
            })
        }

        /// The pane next to `leaf` in the shown tab.
        fn neighbor(&mut self, leaf: LeafId, direction: Direction) -> Option<LeafId> {
            self.rig.workspace.read_with(self.rig.cx, |workspace, _| {
                workspace.tabs.active().root.neighbor(leaf, direction)
            })
        }

        /// The process ID of pane `leaf`'s program; `None` for a pane
        /// that waits, is gone, or was never started.
        fn pid(&mut self, leaf: LeafId) -> Option<u32> {
            self.rig.workspace.read_with(self.rig.cx, |workspace, cx| {
                workspace.panes.get(&leaf)?.read(cx).child_pid()
            })
        }

        /// The process IDs of `leaves`, each one a running program.
        fn pids<const N: usize>(&mut self, leaves: [LeafId; N]) -> [u32; N] {
            leaves.map(|leaf| {
                self.pid(leaf)
                    .unwrap_or_else(|| panic!("pane {leaf} runs no program"))
            })
        }

        /// The profile of terminal pane `leaf`.
        fn profile(&mut self, leaf: LeafId) -> String {
            self.rig.workspace.read_with(self.rig.cx, |workspace, cx| {
                workspace.panes[&leaf].read(cx).profile().id.clone()
            })
        }

        /// The terminal panes that exist, started or waiting for Enter,
        /// and the restored ones whose tab was never shown.
        fn panes(&mut self) -> (Vec<LeafId>, Vec<LeafId>) {
            self.rig.workspace.read_with(self.rig.cx, |workspace, _| {
                let mut panes: Vec<LeafId> = workspace.panes.keys().copied().collect();
                let mut pending: Vec<LeafId> = workspace.pending.keys().copied().collect();
                panes.sort();
                pending.sort();
                (panes, pending)
            })
        }

        /// What pane `leaf` shows.
        fn screen(&mut self, leaf: LeafId) -> String {
            self.rig.workspace.read_with(self.rig.cx, |workspace, cx| {
                workspace.panes[&leaf].read(cx).screen_text()
            })
        }

        /// Whether pane `leaf` shows `text`, given the time a program
        /// takes to echo what it was sent.
        fn shows(&mut self, leaf: LeafId, text: &str) -> bool {
            for _ in 0..200 {
                if self.screen(leaf).contains(text) {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(50));
                self.rig.cx.run_until_parked();
            }
            false
        }

        /// The files pane in `leaf`.
        fn files_pane(&mut self, leaf: LeafId) -> Option<EntityId> {
            self.rig.workspace.read_with(self.rig.cx, |workspace, _| {
                Some(workspace.files.get(&leaf)?.pane.entity_id())
            })
        }

        fn menu_open(&mut self) -> bool {
            self.rig
                .workspace
                .read_with(self.rig.cx, |workspace, _| workspace.menu.is_some())
        }

        /// The tab whose rename field is open.
        fn renaming(&mut self) -> Option<usize> {
            self.rig.workspace.read_with(self.rig.cx, |workspace, _| {
                let rename = workspace.rename.as_ref()?;
                workspace.tabs.index_of(rename.tab)
            })
        }

        /// The question of spec 0008, flow 3 is on screen.
        fn asks(&mut self) -> bool {
            self.rig.draw();
            self.rig
                .cx
                .update(|window, cx| window.has_active_dialog(cx))
        }

        /// Where `selector` is drawn, if it is.
        fn find(&mut self, selector: &'static str) -> Option<Point<Pixels>> {
            self.rig.draw();
            Some(self.rig.cx.debug_bounds(selector)?.center())
        }

        fn at(&mut self, selector: &'static str) -> Point<Pixels> {
            self.find(selector)
                .unwrap_or_else(|| panic!("{selector} isn't drawn"))
        }

        /// A point this share of the window's width and height in.
        fn window_point(&mut self, x: f32, y: f32) -> Point<Pixels> {
            let size = self.rig.cx.update(|window, _| window.viewport_size());
            point(size.width * x, size.height * y)
        }

        fn click(&mut self, button: MouseButton, at: Point<Pixels>) {
            let none = Modifiers::none();
            self.rig.cx.simulate_mouse_down(at, button, none);
            self.rig.cx.simulate_mouse_up(at, button, none);
            self.rig.draw();
        }

        fn right_click(&mut self, selector: &'static str) {
            let at = self.at(selector);
            self.click(MouseButton::Right, at);
        }

        /// Chooses the open menu's `nth` item with the keyboard, as a
        /// user without a mouse does: Down that often, then Enter.
        fn choose(&mut self, nth: usize) {
            assert!(self.menu_open(), "no menu is open");
            self.rig.keys(&format!("{}enter", "down ".repeat(nth)));
        }

        fn choose_on_tab(&mut self, selector: &'static str, item: OnTab) {
            self.right_click(selector);
            self.choose(item as usize);
        }

        fn choose_on_pane(&mut self, selector: &'static str, item: OnPane) {
            self.right_click(selector);
            self.choose(item as usize);
        }

        /// Shows tab `ix`, which starts its panes if they never ran.
        fn go_to_tab(&mut self, ix: usize) {
            self.rig.run(GoToTab(ix));
        }

        /// Opens the sidebar on the focused pane `leaf`'s file browser
        /// and puts an SFTP edit in it whose changes aren't on the host.
        fn hold_unsent_edit(&mut self, leaf: LeafId) {
            self.rig.keys("ctrl-shift-s");
            let browser = self.rig.workspace.read_with(self.rig.cx, |workspace, _| {
                let views = workspace.sftp.get(&leaf);
                let files = views.and_then(|views| views.files.as_ref());
                files.expect("the pane's file browser").view.clone()
            });
            browser.update(self.rig.cx, |browser, _| browser.hold_unsent_edit());
        }
    }

    /// Spec 0023, Scope: the tab menu lists Clone, Rename, Close, Close
    /// others and Restart, and the pane menu Split right, Split down,
    /// Zoom, Clone, Close and Restart (AC1, AC7). The menu's text isn't
    /// readable through the window, so this reads what the menu is built
    /// from; the tests below choose each item by its place in this order.
    #[test]
    fn the_menus_list_the_items_the_spec_names_in_its_order() {
        let labels = |target: Target| -> Vec<&str> {
            target.items().iter().map(|(label, _)| *label).collect()
        };
        assert_eq!(
            labels(Target::Tab(1)),
            ["Clone", "Rename", "Close", "Close others", "Restart"]
        );
        assert_eq!(
            labels(Target::Pane(1)),
            [
                "Split right",
                "Split down",
                "Zoom",
                "Clone",
                "Close",
                "Restart"
            ]
        );
    }

    /// AC1, flow 1: a right click on a tab in the bar opens its menu and
    /// does nothing else: the tab isn't shown and none of its panes
    /// start. Escape closes the menu with the tabs unchanged and the
    /// keyboard back in the shown pane; so does a click elsewhere.
    #[gpui::test]
    fn a_right_click_on_a_tab_in_the_bar_opens_its_menu_and_escape_closes_it(
        cx: &mut TestAppContext,
    ) {
        let mut on = open(&three_tabs(), two_profiles(), &[], cx);
        let before = (on.layout(), on.panes());
        assert_eq!(before.0, (vec![vec![1], vec![2, 3], vec![4]], 0));
        assert!(!on.menu_open());

        on.right_click("tab-1");
        assert!(on.menu_open(), "no menu on a right click");
        assert_eq!((on.layout(), on.panes()), before, "the right click acted");

        on.rig.keys("escape");
        assert!(!on.menu_open(), "Escape left the menu open");
        assert_eq!((on.layout(), on.panes()), before, "Escape changed the tabs");
        assert!(
            on.rig.pane_has_the_keyboard(1),
            "the keyboard wasn't given back"
        );

        on.right_click("tab-2");
        assert!(on.menu_open());
        let pane = on.window_point(0.5, 0.5);
        on.click(MouseButton::Left, pane);
        assert!(!on.menu_open(), "a click elsewhere left the menu open");
        assert_eq!((on.layout(), on.panes()), before, "the click changed tabs");
    }

    /// AC1: a tab in the side list has the same menu: a right click
    /// opens it, Escape closes it with the tabs unchanged, and its Close
    /// closes that tab.
    #[gpui::test]
    fn a_right_click_on_a_tab_in_the_side_list_opens_its_menu(cx: &mut TestAppContext) {
        let mut config = two_profiles();
        config.tab_bar = TabBarSide::Left;
        let mut on = open(&three_tabs(), config, &[], cx);
        let before = (on.layout(), on.panes());

        on.right_click("side-tab-1");
        assert!(on.menu_open(), "no menu on a right click");
        assert_eq!((on.layout(), on.panes()), before, "the right click acted");
        on.rig.keys("escape");
        assert!(!on.menu_open(), "Escape left the menu open");
        assert_eq!((on.layout(), on.panes()), before, "Escape changed the tabs");

        on.choose_on_tab("side-tab-1", OnTab::Close);
        assert_eq!(on.layout(), (vec![vec![1], vec![4]], 0));
    }

    /// Flow 2: a right click on another tab while a menu is open opens
    /// that tab's menu in its place: the item chosen then acts on the
    /// second tab, and choosing it closes the menu. The second tab is
    /// the one to the left, which the open menu doesn't cover.
    #[gpui::test]
    fn a_right_click_on_another_tab_replaces_the_open_menu(cx: &mut TestAppContext) {
        let mut on = open(&three_tabs(), two_profiles(), &[], cx);
        on.right_click("tab-2");
        assert!(on.menu_open());
        on.right_click("tab-1");
        assert!(
            on.menu_open(),
            "the second right click only closed the menu"
        );
        on.choose(OnTab::Close as usize);
        assert_eq!(on.layout(), (vec![vec![1], vec![4]], 0));
        assert!(!on.menu_open(), "the menu stayed open after its item ran");
    }

    /// Flow 2: a right click on a pane's handle while a tab's menu is
    /// open opens the pane's menu in its place: the fifth item is then
    /// the pane's Close, not the tab's Restart.
    #[gpui::test]
    fn a_right_click_on_a_handle_replaces_an_open_tab_menu(cx: &mut TestAppContext) {
        let mut on = open(&a_split_tab(), two_profiles(), &[], cx);
        on.right_click("tab-1");
        assert!(on.menu_open());
        on.right_click("pane-handle-3");
        assert!(
            on.menu_open(),
            "the second right click only closed the menu"
        );
        on.choose(OnPane::Close as usize);
        assert_eq!(on.layout(), (vec![vec![1, 2], vec![4]], 0));
        assert!(!on.menu_open(), "the menu stayed open after its item ran");
    }

    /// AC1 and Model ("The clicked one"): Rename opens the rename field
    /// of the clicked tab, not the shown one's, and the field is still
    /// open once the menu is gone.
    #[gpui::test]
    fn rename_on_a_tab_opens_that_tabs_rename_field(cx: &mut TestAppContext) {
        let mut on = open(&three_tabs(), two_profiles(), &[], cx);
        on.choose_on_tab("tab-1", OnTab::Rename);
        on.rig.draw();
        assert_eq!(on.renaming(), Some(1));
        assert_eq!(on.layout(), (vec![vec![1], vec![2, 3], vec![4]], 0));
    }

    /// AC2, flow 3: Clone on a tab that isn't shown opens a new tab right
    /// after it and shows it. The new tab has one pane, running the
    /// profile of the source tab's focused pane (`other`, which is not
    /// the default), with the keyboard in it. The source tab is as it
    /// was: its panes, its focus, and not started.
    #[gpui::test]
    fn clone_on_a_tab_that_isnt_shown_opens_a_tab_after_it_on_its_focused_panes_profile(
        cx: &mut TestAppContext,
    ) {
        let mut on = open(&three_tabs(), two_profiles(), &[], cx);
        let source = on.tab_state(1);
        on.choose_on_tab("tab-1", OnTab::Clone);

        let (tabs, shown) = on.layout();
        assert_eq!(tabs.len(), 4, "{tabs:?}");
        assert_eq!(
            (&tabs[0], &tabs[1], &tabs[3]),
            (&vec![1], &vec![2, 3], &vec![4]),
            "the clone isn't right after its source"
        );
        let [clone] = tabs[2][..] else {
            panic!("the clone has the panes {:?}", tabs[2]);
        };
        assert!(![1, 2, 3, 4].contains(&clone), "pane {clone} isn't new");
        assert_eq!(shown, 2, "the clone isn't shown");
        assert_eq!(on.profile(clone), "other");
        assert!(on.pid(clone).is_some(), "the clone's program doesn't run");
        assert!(on.rig.pane_has_the_keyboard(clone));
        assert_eq!(on.tab_state(1), source, "the source tab changed");
        assert_eq!(on.panes().1, [2, 3, 4], "a tab that wasn't shown started");
    }

    /// AC3: Close on a tab that isn't shown closes that tab. The shown
    /// tab stays shown, with its program and the keyboard.
    #[gpui::test]
    fn close_on_a_tab_that_isnt_shown_closes_it_and_keeps_the_shown_one(cx: &mut TestAppContext) {
        let mut on = open(&three_tabs(), two_profiles(), &[], cx);
        let running = on.pids([1]);
        on.choose_on_tab("tab-1", OnTab::Close);
        assert_eq!(on.layout(), (vec![vec![1], vec![4]], 0));
        assert_eq!(on.pids([1]), running, "the shown pane's program changed");
        assert!(on.rig.pane_has_the_keyboard(1));
        assert_eq!(on.panes(), (vec![1], vec![4]));
    }

    /// AC4, flow 4: Close others on the second of three tabs leaves only
    /// that tab, shown: its panes start, the keyboard is in its focused
    /// one, and the other tabs' panes are gone.
    #[gpui::test]
    fn close_others_on_the_second_of_three_tabs_leaves_only_that_tab_shown(
        cx: &mut TestAppContext,
    ) {
        let mut on = open(&three_tabs(), two_profiles(), &[], cx);
        on.choose_on_tab("tab-1", OnTab::CloseOthers);
        assert_eq!(on.layout(), (vec![vec![2, 3]], 0));
        assert_eq!(on.panes(), (vec![2, 3], vec![]));
        on.pids([2, 3]);
        assert!(on.rig.pane_has_the_keyboard(3));
    }

    /// AC4, flow 4: with an SFTP edit that isn't uploaded in another tab,
    /// Close others asks first (spec 0008, flow 3) and closes nothing
    /// until it's answered. Cancel keeps all three tabs: by Esc, and by
    /// Enter, which means Cancel while no other answer is chosen.
    #[gpui::test]
    fn close_others_asks_about_unsent_sftp_edits_first_and_cancel_keeps_every_tab(
        cx: &mut TestAppContext,
    ) {
        let mut on = open(&three_tabs(), two_profiles(), &[], cx);
        on.hold_unsent_edit(1);
        let before = on.layout();
        assert_eq!(before, (vec![vec![1], vec![2, 3], vec![4]], 0));
        let running = on.pids([1]);

        for cancel in ["escape", "enter"] {
            assert!(!on.asks());
            on.choose_on_tab("tab-1", OnTab::CloseOthers);
            assert!(on.asks(), "Close others didn't ask ({cancel})");
            assert_eq!(on.layout(), before, "tabs closed before the answer");
            on.rig.keys(cancel);
            assert!(!on.asks(), "{cancel} left the question open");
            assert_eq!(on.layout(), before, "{cancel} closed tabs");
            assert_eq!(on.pids([1]), running, "{cancel}");
        }
    }

    /// Flow 4: with one tab open, Close others can't be chosen: the
    /// keyboard skips it, so the fourth Down lands on the item after it,
    /// Restart, and Enter restarts the pane.
    #[gpui::test]
    fn with_one_tab_open_close_others_is_disabled(cx: &mut TestAppContext) {
        let mut on = open(&one_tab(), two_profiles(), &[], cx);
        let before = on.pids([1]);
        on.choose_on_tab("tab-0", OnTab::CloseOthers);
        assert_eq!(on.layout(), (vec![vec![1]], 0));
        assert_ne!(
            on.pids([1]),
            before,
            "Close others took the keyboard's fourth place in the menu"
        );
    }

    /// AC5: Restart on a pane replaces its program with a fresh one of
    /// the same profile in the same place in the split, and the other
    /// panes' programs keep running. The pane wasn't the focused one; it
    /// is afterwards (Model, "The clicked one").
    #[gpui::test]
    fn restart_on_a_pane_starts_its_profile_afresh_in_place_and_the_others_keep_running(
        cx: &mut TestAppContext,
    ) {
        let mut on = open(&a_split_tab(), two_profiles(), &[], cx);
        let (name, tree, _, zoomed) = on.tab_state(0);
        let [first, second, third] = on.pids([1, 2, 3]);
        on.choose_on_pane("pane-handle-3", OnPane::Restart);

        let [restarted] = on.pids([3]);
        assert_ne!(restarted, third, "pane 3 runs the program it ran before");
        assert_eq!(on.profile(3), "other");
        assert_eq!(
            on.tab_state(0),
            (name, tree, 3, zoomed),
            "the split changed"
        );
        assert_eq!(on.pids([1, 2]), [first, second], "another pane restarted");
        assert_eq!(on.layout(), (vec![vec![1, 2, 3], vec![4]], 0));
        assert!(on.rig.pane_has_the_keyboard(3));
    }

    /// Flow 5: Restart on a pane that was restored and never started (it
    /// waits for Enter) starts its profile.
    #[gpui::test]
    fn restart_on_a_pane_that_never_started_starts_its_profile(cx: &mut TestAppContext) {
        let mut on = open(&a_split_tab(), two_profiles(), &[3], cx);
        assert_eq!(on.pid(3), None, "pane 3 doesn't wait");
        let running = on.pids([1, 2]);
        on.choose_on_pane("pane-handle-3", OnPane::Restart);
        assert!(on.pid(3).is_some(), "the profile didn't start");
        assert_eq!(on.profile(3), "other");
        assert_eq!(on.pids([1, 2]), running, "another pane restarted");
    }

    /// AC6: Restart on a tab restarts each of its terminal panes, each
    /// on its own profile, and no pane of another tab. The tab isn't
    /// shown first (Model, "The clicked one"), its split is as it was,
    /// and its files pane is left alone (Model, Restart).
    #[gpui::test]
    fn restart_on_a_tab_restarts_each_of_its_terminal_panes_and_no_other_tabs(
        cx: &mut TestAppContext,
    ) {
        let folder = TempDir::new("menus-restart-tab");
        let session = a_tab_with_a_files_pane(folder.path());
        let mut on = open(&session, two_profiles(), &[], cx);
        // Every tab was shown once, so every program runs.
        on.go_to_tab(1);
        on.go_to_tab(2);
        let layout = (vec![vec![1], vec![2, 3, 5], vec![4]], 2);
        assert_eq!(on.layout(), layout);
        let [first, second, third, fourth] = on.pids([1, 2, 3, 4]);
        let files = on.files_pane(5).expect("a files pane");
        let tab = on.tab_state(1);

        on.choose_on_tab("tab-1", OnTab::Restart);
        let [second_now, third_now] = on.pids([2, 3]);
        assert_ne!(second_now, second, "pane 2 runs the program it ran before");
        assert_ne!(third_now, third, "pane 3 runs the program it ran before");
        assert_eq!(
            (on.profile(2), on.profile(3)),
            ("cat".into(), "other".into())
        );
        assert_eq!(on.pids([1, 4]), [first, fourth], "another tab restarted");
        assert_eq!(on.files_pane(5), Some(files), "the files pane was replaced");
        assert_eq!(on.tab_state(1), tab, "the tab's split changed");
        assert_eq!(on.layout(), layout, "the restarted tab was shown");
        assert!(on.rig.pane_has_the_keyboard(4));
    }

    /// Model, Restart: a restored tab that was never shown has started
    /// nothing, so Restart leaves it waiting and doesn't show it.
    #[gpui::test]
    fn restart_on_a_tab_that_was_never_shown_leaves_it_waiting(cx: &mut TestAppContext) {
        let mut on = open(&three_tabs(), two_profiles(), &[], cx);
        let running = on.pids([1]);
        on.choose_on_tab("tab-1", OnTab::Restart);
        assert!(
            on.pid(2).is_none() && on.pid(3).is_none(),
            "a tab that was never shown started: panes {:?}",
            on.panes()
        );
        assert_eq!(on.layout(), (vec![vec![1], vec![2, 3], vec![4]], 0));
        assert_eq!(on.pids([1]), running, "the shown tab's pane restarted");
    }

    /// AC7, flow 6: a right click on the grab handle of a pane of a split
    /// tab focuses that pane and opens its menu; Split right then splits
    /// that pane, on its profile, though another pane had the focus.
    #[gpui::test]
    fn split_right_on_a_panes_handle_splits_that_pane_not_the_focused_one(cx: &mut TestAppContext) {
        let mut on = open(&a_split_tab(), two_profiles(), &[], cx);
        assert_eq!(on.tab_state(0).2, 1, "pane 1 has the focus");
        let before = on.layout();

        on.right_click("pane-handle-3");
        assert!(on.menu_open(), "no menu on a right click of the handle");
        assert_eq!(on.tab_state(0).2, 3, "the clicked pane isn't focused");
        assert_eq!(on.layout(), before, "the right click acted");

        on.choose(OnPane::SplitRight as usize);
        let new = on.neighbor(3, Direction::Right).expect("a pane right of 3");
        assert_eq!(on.layout(), (vec![vec![1, 2, 3, new], vec![4]], 0));
        assert_eq!(on.neighbor(new, Direction::Left), Some(3));
        assert_eq!(on.neighbor(1, Direction::Right), Some(2), "1 was split");
        assert_eq!(on.profile(new), "other");
        assert!(on.pid(new).is_some(), "the new pane's program doesn't run");
    }

    /// AC7: Escape closes a pane's menu with the panes unchanged, and
    /// the keyboard goes to the pane the right click focused.
    #[gpui::test]
    fn escape_closes_a_panes_menu_with_the_panes_unchanged(cx: &mut TestAppContext) {
        let mut on = open(&a_split_tab(), two_profiles(), &[], cx);
        let (before, running) = (on.layout(), on.pids([1, 2, 3]));
        on.right_click("pane-handle-2");
        assert!(on.menu_open());
        on.rig.keys("escape");
        assert!(!on.menu_open(), "Escape left the menu open");
        assert_eq!(on.layout(), before);
        assert_eq!(on.pids([1, 2, 3]), running);
        assert!(on.rig.pane_has_the_keyboard(2));
    }

    /// AC7: Split down on a pane's handle puts a new pane of its profile
    /// below that pane.
    #[gpui::test]
    fn split_down_on_a_panes_handle_splits_that_pane(cx: &mut TestAppContext) {
        let mut on = open(&a_split_tab(), two_profiles(), &[], cx);
        on.choose_on_pane("pane-handle-3", OnPane::SplitDown);
        let new = on.neighbor(3, Direction::Down).expect("a pane below 3");
        assert_eq!(on.layout(), (vec![vec![1, 2, 3, new], vec![4]], 0));
        assert_eq!(on.profile(new), "other");
    }

    /// AC7: Zoom on a pane's handle zooms that pane, not the one that had
    /// the focus.
    #[gpui::test]
    fn zoom_on_a_panes_handle_zooms_that_pane(cx: &mut TestAppContext) {
        let mut on = open(&a_split_tab(), two_profiles(), &[], cx);
        on.choose_on_pane("pane-handle-3", OnPane::Zoom);
        let (_, _, focused, zoomed) = on.tab_state(0);
        assert_eq!((focused, zoomed), (3, Some(3)));
        assert_eq!(on.layout(), (vec![vec![1, 2, 3], vec![4]], 0));
        assert!(on.rig.pane_has_the_keyboard(3));
    }

    /// AC7 and Model, Clone (pane): Clone on a pane's handle splits that
    /// pane with the same profile, to the right where there is room.
    #[gpui::test]
    fn clone_on_a_panes_handle_splits_it_to_the_right_with_its_profile(cx: &mut TestAppContext) {
        let mut on = open(&a_split_tab(), two_profiles(), &[], cx);
        let running = on.pids([1, 2, 3]);
        on.choose_on_pane("pane-handle-3", OnPane::Clone);
        let new = on.neighbor(3, Direction::Right).expect("a pane right of 3");
        assert_eq!(on.layout(), (vec![vec![1, 2, 3, new], vec![4]], 0));
        assert_eq!(on.profile(new), "other");
        assert!(on.pid(new).is_some(), "the clone's program doesn't run");
        assert_eq!(on.pids([1, 2, 3]), running, "a program was replaced");
    }

    /// AC7: Close on a pane's handle closes that pane, not the focused
    /// one, and the others keep running.
    #[gpui::test]
    fn close_on_a_panes_handle_closes_that_pane(cx: &mut TestAppContext) {
        let mut on = open(&a_split_tab(), two_profiles(), &[], cx);
        let running = on.pids([1, 2]);
        on.choose_on_pane("pane-handle-3", OnPane::Close);
        assert_eq!(on.layout(), (vec![vec![1, 2], vec![4]], 0));
        assert_eq!(on.pids([1, 2]), running);
        assert_eq!(on.panes(), (vec![1, 2], vec![4]));
    }

    /// Model, "Where the pane menu is" [load-bearing]: the grab handle,
    /// and so the pane menu, is on the panes of a split tab that isn't
    /// zoomed. A tab of one pane has none, and neither has a zoomed one.
    #[gpui::test]
    fn only_the_panes_of_a_split_tab_that_isnt_zoomed_have_a_handle(cx: &mut TestAppContext) {
        let mut on = open(&a_split_tab(), two_profiles(), &[], cx);
        for handle in ["pane-handle-1", "pane-handle-2", "pane-handle-3"] {
            assert!(on.find(handle).is_some(), "{handle} isn't drawn");
        }
        on.rig.run(ZoomPane);
        for handle in ["pane-handle-1", "pane-handle-2", "pane-handle-3"] {
            assert!(on.find(handle).is_none(), "{handle} on a zoomed tab");
        }
        on.go_to_tab(1);
        assert!(on.find("pane-handle-4").is_none(), "a lone pane's handle");
    }

    /// AC8, flow 7: a middle click on a pane's grab handle closes that
    /// pane and only it: the other panes keep their programs, and the
    /// tabs stay.
    #[gpui::test]
    fn a_middle_click_on_a_panes_handle_closes_only_that_pane(cx: &mut TestAppContext) {
        let mut on = open(&a_split_tab(), two_profiles(), &[], cx);
        let running = on.pids([1, 3]);
        let handle = on.at("pane-handle-2");
        on.click(MouseButton::Middle, handle);
        assert_eq!(on.layout(), (vec![vec![1, 3], vec![4]], 0));
        assert_eq!(on.pids([1, 3]), running, "another pane's program changed");
        assert_eq!(on.panes(), (vec![1, 3], vec![4]));
        assert!(!on.menu_open());
        assert!(on.rig.pane_has_the_keyboard(1));
    }

    /// Flow 7: a middle click on the handle closes as `pane.close` does,
    /// the SFTP prompt included: with an edit that isn't uploaded in the
    /// pane it asks first, and Cancel keeps the pane.
    #[gpui::test]
    fn a_middle_click_on_a_handle_asks_about_unsent_sftp_edits_first(cx: &mut TestAppContext) {
        let mut on = open(&a_split_tab(), two_profiles(), &[], cx);
        on.hold_unsent_edit(1);
        let (before, running) = (on.layout(), on.pids([1, 2, 3]));
        let handle = on.at("pane-handle-1");
        on.click(MouseButton::Middle, handle);
        assert!(on.asks(), "the middle click didn't ask");
        assert_eq!(on.layout(), before, "the pane closed before the answer");
        on.rig.keys("escape");
        assert!(!on.asks());
        assert_eq!(on.layout(), before, "Cancel closed the pane");
        assert_eq!(on.pids([1, 2, 3]), running);
    }

    /// AC9 and Out of scope: inside the terminal a right click still
    /// pastes the clipboard into that pane's program and opens no menu,
    /// in a split tab too, and a middle click there closes nothing.
    #[gpui::test]
    fn a_right_click_inside_the_terminal_pastes_and_opens_no_menu(cx: &mut TestAppContext) {
        let mut on = open(&a_split_tab(), two_profiles(), &[], cx);
        let (before, running) = (on.layout(), on.pids([1, 2, 3]));
        on.rig.draw();
        on.rig
            .cx
            .write_to_clipboard(ClipboardItem::new_string("tern0023".into()));
        // Pane 3 is the bottom right quarter; its handle is in its corner.
        let inside = on.window_point(0.75, 0.8);

        on.click(MouseButton::Right, inside);
        assert!(
            !on.menu_open(),
            "a right click in the terminal opened a menu"
        );
        assert!(on.shows(3, "tern0023"), "pane 3 shows {:?}", on.screen(3));
        assert!(!on.screen(1).contains("tern0023"), "pasted into pane 1");
        assert!(!on.screen(2).contains("tern0023"), "pasted into pane 2");
        assert_eq!(on.layout(), before);

        on.click(MouseButton::Middle, inside);
        assert!(!on.menu_open());
        assert_eq!(on.layout(), before, "a middle click in the terminal closed");
        assert_eq!(on.pids([1, 2, 3]), running);
    }

    /// Flow 8: `pane.restart` from the palette restarts the focused pane
    /// only, and `tab.restart` every terminal pane of the shown tab.
    #[gpui::test]
    fn the_restart_commands_act_on_the_focused_pane_and_the_shown_tab(cx: &mut TestAppContext) {
        let mut on = open(&a_split_tab(), two_profiles(), &[], cx);
        on.go_to_tab(1);
        on.go_to_tab(0);
        let [first, second, third, fourth] = on.pids([1, 2, 3, 4]);

        on.rig.run(RestartPane);
        let [first_now] = on.pids([1]);
        assert_ne!(first_now, first, "the focused pane wasn't restarted");
        assert_eq!(on.pids([2, 3, 4]), [second, third, fourth]);
        assert!(on.rig.pane_has_the_keyboard(1));

        on.rig.run(RestartTab);
        let now = on.pids([1, 2, 3]);
        for (now, before) in now.into_iter().zip([first_now, second, third]) {
            assert_ne!(now, before, "a pane of the shown tab wasn't restarted");
        }
        assert_eq!(on.pids([4]), [fourth], "another tab's pane restarted");
        assert_eq!(on.layout(), (vec![vec![1, 2, 3], vec![4]], 0));
    }

    /// Flow 8: on a files pane `pane.restart` does nothing.
    #[gpui::test]
    fn pane_restart_on_a_files_pane_does_nothing(cx: &mut TestAppContext) {
        let folder = TempDir::new("menus-restart-files");
        let panes = split(
            Axis::Row,
            0.5,
            leaf(1, "cat", None, None),
            files_leaf(5, None, folder.path().to_str()),
        );
        let session = Session::new(None, vec![tab(panes, 5)], 0);
        let mut on = open(&session, two_profiles(), &[], cx);
        let (running, files) = (on.pids([1]), on.files_pane(5));
        assert!(files.is_some());
        let tab = on.tab_state(0);

        on.rig.run(RestartPane);
        assert_eq!(on.files_pane(5), files, "the files pane was replaced");
        assert_eq!(on.pids([1]), running, "the terminal beside it restarted");
        assert_eq!(on.tab_state(0), tab);
        assert_eq!(on.panes(), (vec![1], vec![]));
    }

    /// Flow 8 and the commands of AC10: `tab.clone` clones the shown tab
    /// right after it, on its focused pane's profile, and
    /// `tab.closeOthers` then leaves only the shown tab.
    #[gpui::test]
    fn the_clone_and_close_others_commands_act_on_the_shown_tab(cx: &mut TestAppContext) {
        let mut on = open(&three_tabs(), two_profiles(), &[], cx);
        on.go_to_tab(1);
        on.rig.run(CloneTab);
        let (tabs, shown) = on.layout();
        let [first, second, clone, last] = &tabs[..] else {
            panic!("{tabs:?}");
        };
        assert_eq!((first, second, last), (&vec![1], &vec![2, 3], &vec![4]));
        let [clone] = clone[..] else {
            panic!("the clone has the panes {clone:?}");
        };
        assert_eq!(shown, 2);
        assert_eq!(on.profile(clone), "other");

        on.rig.run(CloseOtherTabs);
        assert_eq!(on.layout(), (vec![vec![clone]], 0));
        assert_eq!(on.panes(), (vec![clone], vec![]));
    }
}
