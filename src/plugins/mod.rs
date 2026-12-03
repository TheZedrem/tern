//! Plugins (spec 0016): standalone programs in
//! `<data_local_dir>/tern/plugins/<id>/` that get events as JSON lines on
//! stdin and answer with actions on stdout. The [`Host`] finds them after
//! the first frame, starts an enabled one with its first event, hands it
//! one event at a time, and passes what it asks for on to the workspace.
//! It gates the protocol, not the process: a plugin runs as the user
//! (OQ-031).

pub mod command;
mod icon;
pub mod install;
mod listing;
mod manifest;
pub mod panel;
mod panels;
mod process;
mod protocol;
pub mod registry;
mod requests;
pub mod updates;

pub use icon::PanelIcon;
pub use listing::ListedPlugin;
pub use manifest::{API, FieldKind, Right, Subscription};
pub use panels::ListedPanel;
pub use protocol::{Action, Id, Outcome, PaneInfo, PanelTarget};

use crate::config::PluginSettings;
use futures::StreamExt;
use gpui::{AppContext, Context, EventEmitter};
use manifest::{Found, Manifest};
use process::{Message, Process};
use protocol::{Event, Pane};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::task::Poll;
use std::time::{Duration, Instant};

/// How many events wait for a plugin; one more is dropped (TM-plug-10).
const WAITING_EVENTS: usize = 256;
/// The lines of a plugin's log that are kept, in memory only.
const LOG_LINES: usize = 10_000;
/// How long a plugin has to exit after its stdin closed, before it is
/// killed (spec 0016, EOF).
const STOP_GRACE: Duration = Duration::from_secs(2);
/// How many of a plugin's messages the UI thread takes before it does its
/// other work.
const BATCH: usize = 256;

/// `<data_local_dir>/tern/plugins`. Not the config dir: that one roams on
/// Windows, and a program is per machine.
pub fn root() -> Option<PathBuf> {
    dirs::data_local_dir().map(|dir| dir.join("tern").join("plugins"))
}

/// What the host tells the workspace.
pub enum HostEvent {
    /// A plugin asked for something it may ask for.
    Action { plugin: String, action: Action },
    /// A plugin couldn't start, or crashed.
    Notice(String),
    /// What [`Host::panels`] lists changed: plugins were found, one was
    /// enabled or disabled, or one stopped or was restarted.
    PanelsChanged,
    /// Restart from Settings discards a running plugin's active panel target.
    Restarted(String),
}

/// Where a found plugin is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    Unusable(String),
    Disabled,
    /// Enabled, with no process: its next event starts one.
    Idle,
    Running,
    /// It crashed or couldn't start; its events are dropped.
    Stopped,
}

pub struct Host {
    root: Option<PathBuf>,
    /// `plugins:` of the config: what the user enabled and ticked.
    granted: BTreeMap<String, PluginSettings>,
    plugins: Vec<Plugin>,
    /// The base URLs of the registries that are on: a plugin from any
    /// other gets no update (spec 0025).
    sources: Vec<String>,
    /// The folders were looked at once: Tern's start, where every waiting
    /// update is applied, is over.
    looked: bool,
    /// Each plugin's downloaded update, by ID.
    waiting: BTreeMap<String, registry::Version>,
}

/// What one look at the folders did and found.
struct Look {
    found: Vec<Found>,
    applied: Vec<(String, registry::Version)>,
    failed: Vec<(String, String)>,
    waiting: BTreeMap<String, registry::Version>,
}

struct Plugin {
    id: String,
    folder: PathBuf,
    manifest: Result<Manifest, String>,
    running: Option<Running>,
    /// Counts the starts, so a late message of an earlier process isn't
    /// taken for the current one's.
    runs: u64,
    queue: VecDeque<Event>,
    stopped: bool,
    /// The user ran one of its commands or acted in one of its panels
    /// since its last `open_panel`, which lets the next one through.
    acted: bool,
    log: VecDeque<String>,
    /// The settings fields its last `set_settings` drew, under the
    /// manifest's (flow 8).
    fields: Vec<manifest::Field>,
    /// One of its requests waits on a bar (spec 0016, Confirmation).
    asking: bool,
    /// The user denied its last request and hasn't acted on it since.
    denied: bool,
    /// When its last notice went up.
    notified: Option<Instant>,
    /// Its folder is being replaced or removed ([`Host::halt`]): it takes
    /// no events, and the next look at the folders starts it anew.
    swapping: bool,
}

struct Running {
    process: Process,
    run: u64,
    /// The last event is in the plugin's pipe.
    written: bool,
    /// How many more events the plugin asked for: one by starting, one
    /// with each `ready`.
    asked: u32,
    /// Its stdin is closed: it was disabled.
    stopping: bool,
}

impl EventEmitter<HostEvent> for Host {}

impl Host {
    /// A host for the plugins in `root`. It finds nothing until
    /// [`Host::discover`], and ends every plugin when the app quits
    /// (flow 7).
    pub fn new(
        root: Option<PathBuf>,
        granted: BTreeMap<String, PluginSettings>,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.on_app_quit(|this, _| {
            this.shutdown();
            async {}
        })
        .detach();
        Self {
            root,
            granted,
            plugins: Vec::new(),
            sources: Vec::new(),
            looked: false,
            waiting: BTreeMap::new(),
        }
    }

    /// The base URLs of the registries that are on, from the config.
    pub fn set_registries(&mut self, sources: Vec<String>) {
        self.sources = sources;
    }

    /// Reads the plugin folders off the UI thread (flow 1), at launch and
    /// whenever the Plugins tab looks again. An enabled plugin that is new
    /// or changed and hears `start` gets it, which starts it.
    ///
    /// Before it lists, it applies waiting updates where no process can be
    /// in their way (spec 0025, flow 1): every one at Tern's start, which
    /// is before any plugin got an event, and later only those of plugins
    /// that are disabled and not running. Updates no longer wanted are
    /// deleted first.
    pub fn discover(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            return;
        };
        let wanted: HashSet<String> = self
            .granted
            .iter()
            .filter(|(_, granted)| {
                granted
                    .registry
                    .as_ref()
                    .is_some_and(|base| self.sources.contains(base))
            })
            .map(|(id, _)| id.clone())
            .collect();
        let idle: Option<HashSet<String>> = self.looked.then(|| {
            (0..self.plugins.len())
                .filter(|ix| !self.enabled(*ix) && self.plugins[*ix].running.is_none())
                .map(|ix| self.plugins[ix].id.clone())
                .collect()
        });
        self.looked = true;
        let look = cx.background_spawn(async move {
            install::clear_up(&root);
            let mut look = Look {
                found: Vec::new(),
                applied: Vec::new(),
                failed: Vec::new(),
                waiting: BTreeMap::new(),
            };
            for update in updates::prune(&root, |id| wanted.contains(id)) {
                if idle.as_ref().is_some_and(|idle| !idle.contains(&update.id)) {
                    look.waiting.insert(update.id, update.version);
                    continue;
                }
                match updates::apply(&update.id, &root) {
                    Ok(Some(version)) => look.applied.push((update.id, version)),
                    Ok(None) => {}
                    Err(reason) => {
                        look.failed.push((update.id.clone(), reason));
                        look.waiting.insert(update.id, update.version);
                    }
                }
            }
            look.found = manifest::discover(&root);
            look
        });
        cx.spawn(async move |this, cx| {
            let look = look.await;
            let _ = this.update(cx, |this, cx| {
                this.waiting = look.waiting;
                this.found(look.found, cx);
                this.updated(look.applied, look.failed, cx);
            });
        })
        .detach();
    }

    /// One notice that names the updates a look applied, and which of
    /// them wait for their new command line to be confirmed (spec 0025).
    pub(super) fn updated(
        &mut self,
        applied: Vec<(String, registry::Version)>,
        failed: Vec<(String, String)>,
        cx: &mut Context<Self>,
    ) {
        let name = |this: &Self, id: &str| {
            this.index(id)
                .and_then(|ix| this.plugins[ix].manifest.as_ref().ok())
                .map_or_else(|| id.to_owned(), |manifest| manifest.name.clone())
        };
        for (id, reason) in failed {
            let notice = format!("The update of {} wasn't applied: {reason}", name(self, &id));
            cx.emit(HostEvent::Notice(notice));
        }
        if applied.is_empty() {
            return;
        }
        let names: Vec<String> = applied
            .iter()
            .map(|(id, version)| format!("{} {version}", name(self, id)))
            .collect();
        let mut notice = format!("Updated: {}", names.join(", "));
        let confirm: Vec<String> = applied
            .iter()
            .filter(|(id, _)| {
                let ix = self.index(id);
                let manifest = ix.and_then(|ix| self.plugins[ix].manifest.as_ref().ok());
                let granted = self.granted.get(id);
                matches!((manifest, granted), (Some(manifest), Some(granted)) if granted.enabled && granted.run != manifest.run)
            })
            .map(|(id, _)| name(self, id))
            .collect();
        if !confirm.is_empty() {
            notice.push_str(&format!(
                "\nNew command line to confirm on the Plugins tab: {}",
                confirm.join(", ")
            ));
        }
        cx.emit(HostEvent::Notice(notice));
    }

    /// Takes what a look at the folders found (flow 1, Looking again). A
    /// plugin whose folder reads as before is left alone, process and
    /// all; a changed one starts anew from its new manifest; one that is
    /// gone ends.
    fn found(&mut self, found: Vec<Found>, cx: &mut Context<Self>) {
        let mut known = std::mem::take(&mut self.plugins);
        for found in found {
            let before = known
                .iter()
                .position(|plugin| plugin.id == found.id)
                .map(|ix| known.swap_remove(ix));
            let ix = self.plugins.len();
            match before {
                Some(plugin)
                    if plugin.folder == found.folder
                        && plugin.manifest == found.manifest
                        && !plugin.swapping =>
                {
                    self.plugins.push(plugin);
                    continue;
                }
                Some(mut plugin) => {
                    // Dropping the process kills its tree; its late
                    // messages carry an old run and are ignored.
                    plugin.running = None;
                    plugin.queue.clear();
                    plugin.stopped = false;
                    plugin.swapping = false;
                    plugin.fields.clear();
                    plugin.folder = found.folder;
                    plugin.manifest = found.manifest;
                    self.plugins.push(plugin);
                    self.log(ix, "its folder changed: started anew".into(), cx);
                    cx.emit(HostEvent::Restarted(self.plugins[ix].id.clone()));
                }
                None => self.plugins.push(Plugin::new(found)),
            }
            if self.enabled(ix) {
                self.enabled_now(ix, cx);
            }
        }
        // What is left in `known` has no folder any more, and ends here.
        cx.emit(HostEvent::PanelsChanged);
        cx.notify();
    }

    /// Takes the `plugins:` of a reloaded config (flow 2): a plugin the
    /// user disabled is told to stop, one they enabled may start.
    pub fn set_granted(
        &mut self,
        granted: BTreeMap<String, PluginSettings>,
        cx: &mut Context<Self>,
    ) {
        let before: Vec<bool> = (0..self.plugins.len()).map(|ix| self.enabled(ix)).collect();
        let old = std::mem::replace(&mut self.granted, granted);
        for (ix, was) in before.into_iter().enumerate() {
            let id = &self.plugins[ix].id;
            let settings = |granted: &BTreeMap<String, PluginSettings>| {
                granted.get(id).map(|granted| granted.settings.clone())
            };
            let changed = settings(&old) != settings(&self.granted);
            match (was, self.enabled(ix)) {
                // A waiting update goes in at once (spec 0025, §Model).
                (true, false) if self.waiting.contains_key(id) => {
                    let id = id.clone();
                    self.apply_waiting(&id, cx);
                }
                (true, false) => self.stop(ix, cx),
                (false, true) => {
                    self.plugins[ix].stopped = false;
                    self.enabled_now(ix, cx);
                }
                // Every event carries the settings, so only a plugin that
                // runs has old ones.
                (true, true) if changed && self.plugins[ix].running.is_some() => {
                    self.enqueue(ix, Event::SettingsChanged, cx);
                }
                _ => {}
            }
        }
        cx.emit(HostEvent::PanelsChanged);
        cx.notify();
    }

    fn enabled_now(&mut self, ix: usize, cx: &mut Context<Self>) {
        if self.hears(ix, Subscription::Start) {
            self.enqueue(ix, Event::Start, cx);
        }
    }

    /// A terminal pane opened: told to the plugins that hear it, with its
    /// details only for those holding `pane_info` (TM-plug-16).
    pub fn pane_opened(&mut self, pane: u64, info: &PaneInfo, cx: &mut Context<Self>) {
        self.tell_panes(Subscription::PaneOpened, pane, Some(info), cx);
    }

    pub fn pane_closed(&mut self, pane: u64, cx: &mut Context<Self>) {
        self.tell_panes(Subscription::PaneClosed, pane, None, cx);
    }

    fn tell_panes(
        &mut self,
        about: Subscription,
        id: u64,
        info: Option<&PaneInfo>,
        cx: &mut Context<Self>,
    ) {
        for ix in 0..self.plugins.len() {
            if !self.hears(ix, about) {
                continue;
            }
            let info = info.filter(|_| self.holds(ix, Right::PaneInfo)).cloned();
            let pane = Pane { id, info };
            let event = match about {
                Subscription::PaneClosed => Event::PaneClosed { pane },
                _ => Event::PaneOpened { pane },
            };
            self.enqueue(ix, event, cx);
        }
    }

    /// Where plugin `id` is, if it was found.
    pub fn state(&self, id: &str) -> Option<State> {
        let ix = self.index(id)?;
        let plugin = &self.plugins[ix];
        Some(match &plugin.manifest {
            Err(reason) => State::Unusable(reason.clone()),
            Ok(_) if !self.enabled(ix) => State::Disabled,
            Ok(_) if plugin.stopped => State::Stopped,
            Ok(_) if plugin.running.is_some() => State::Running,
            Ok(_) => State::Idle,
        })
    }

    /// Plugin `id`'s log, oldest line first: its stderr and what Tern
    /// dropped or refused. Never an event's or an action's payload
    /// (TM-plug-17).
    pub fn log_of(&self, id: &str) -> impl Iterator<Item = &str> {
        self.index(id)
            .into_iter()
            .flat_map(|ix| self.plugins[ix].log.iter().map(String::as_str))
    }

    fn index(&self, id: &str) -> Option<usize> {
        self.plugins.iter().position(|plugin| plugin.id == id)
    }

    /// Enabled by the user, for the command line they confirmed
    /// (TM-plug-12).
    fn enabled(&self, ix: usize) -> bool {
        let plugin = &self.plugins[ix];
        match (&plugin.manifest, self.granted.get(&plugin.id)) {
            (Ok(manifest), Some(granted)) => granted.enabled && granted.run == manifest.run,
            _ => false,
        }
    }

    /// A right in force: declared by the manifest and ticked by the user.
    fn holds(&self, ix: usize, right: Right) -> bool {
        let plugin = &self.plugins[ix];
        self.enabled(ix)
            && plugin
                .manifest
                .as_ref()
                .is_ok_and(|manifest| manifest.rights.contains(&right))
            && self
                .granted
                .get(&plugin.id)
                .is_some_and(|granted| granted.rights.contains(&right))
    }

    /// An event in force, as [`Host::holds`] for a right.
    fn hears(&self, ix: usize, event: Subscription) -> bool {
        let plugin = &self.plugins[ix];
        self.enabled(ix)
            && plugin
                .manifest
                .as_ref()
                .is_ok_and(|manifest| manifest.events.contains(&event))
            && self
                .granted
                .get(&plugin.id)
                .is_some_and(|granted| granted.events.contains(&event))
    }

    /// Queues `event` for an enabled plugin (flow 3).
    fn enqueue(&mut self, ix: usize, event: Event, cx: &mut Context<Self>) {
        if self.plugins[ix].stopped {
            return;
        }
        if self.plugins[ix].queue.len() >= WAITING_EVENTS {
            let dropped = format!("an event was dropped: {WAITING_EVENTS} are waiting");
            self.log(ix, dropped, cx);
            return;
        }
        self.plugins[ix].queue.push_back(event);
        self.pump(ix, cx);
    }

    /// Writes the plugin's next event, if it can take one: a process
    /// started for it takes its first at once, a running one after its
    /// `ready` (spec 0016, One event at a time).
    fn pump(&mut self, ix: usize, cx: &mut Context<Self>) {
        if self.plugins[ix].queue.is_empty() {
            return;
        }
        if self.plugins[ix].running.is_none() {
            self.spawn(ix, cx);
        }
        let pane_info = self.holds(ix, Right::PaneInfo);
        let plugin = &mut self.plugins[ix];
        let Some(running) = &mut plugin.running else {
            return;
        };
        if running.stopping || !running.written || running.asked == 0 {
            return;
        }
        let Some(mut event) = plugin.queue.pop_front() else {
            return;
        };
        if !pane_info && let Event::PanelTarget { target, .. } = &mut event {
            *target = None;
        }
        let settings = self
            .granted
            .get(&plugin.id)
            .map(|granted| &granted.settings);
        let line = event.line(settings.unwrap_or(&BTreeMap::new()));
        running.written = false;
        running.asked -= 1;
        running.process.write(line);
    }

    fn spawn(&mut self, ix: usize, cx: &mut Context<Self>) {
        let plugin = &mut self.plugins[ix];
        let Ok(manifest) = &plugin.manifest else {
            return;
        };
        let (program, args) = manifest.command(&plugin.folder);
        match Process::spawn(&program, args, &plugin.folder) {
            Ok((process, mut messages)) => {
                plugin.runs += 1;
                let run = plugin.runs;
                plugin.running = Some(Running {
                    process,
                    run,
                    written: true,
                    asked: 1,
                    stopping: false,
                });
                let id = plugin.id.clone();
                // Not kept: what the process wrote before it exited is
                // still read after it.
                cx.spawn(async move |this, cx| {
                    while let Some(first) = messages.next().await {
                        let mut batch = vec![first];
                        while batch.len() < BATCH
                            && let Ok(message) = messages.try_recv()
                        {
                            batch.push(message);
                        }
                        let taken = this.update(cx, |this, cx| {
                            for message in batch {
                                this.message(&id, run, message, cx);
                            }
                        });
                        if taken.is_err() {
                            break;
                        }
                        breathe().await;
                    }
                })
                .detach();
            }
            Err(error) => {
                let name = manifest.name.clone();
                plugin.stopped = true;
                plugin.queue.clear();
                self.log(ix, format!("couldn't start: {error}"), cx);
                cx.emit(HostEvent::Notice(format!(
                    "Plugin {name} couldn't start: {error}"
                )));
                cx.emit(HostEvent::PanelsChanged);
            }
        }
    }

    /// What process `run` of plugin `id` said (flows 4 and 6).
    fn message(&mut self, id: &str, run: u64, message: Message, cx: &mut Context<Self>) {
        let Some(ix) = self.index(id) else {
            return;
        };
        let current = self.plugins[ix]
            .running
            .as_mut()
            .filter(|running| running.run == run);
        match message {
            Message::Log(line) => self.log(ix, line, cx),
            Message::Line(Err(reason)) => self.log(ix, format!("dropped {reason}"), cx),
            Message::Line(Ok(Action::Ready)) => {
                if let Some(running) = current {
                    running.asked = running.asked.saturating_add(1);
                    self.pump(ix, cx);
                }
            }
            Message::Line(Ok(action)) => self.action(ix, action, cx),
            Message::Written => {
                if let Some(running) = current {
                    running.written = true;
                    self.pump(ix, cx);
                }
            }
            Message::Exited(code) => {
                if current.is_some() {
                    self.exited(ix, code, cx);
                }
            }
        }
    }

    /// Checks an action against the plugin's rights and manifest, then
    /// hands it to the workspace (flow 4).
    fn action(&mut self, ix: usize, action: Action, cx: &mut Context<Self>) {
        if !self.enabled(ix) {
            return;
        }
        let name = action.name();
        if let Some(right) = action.right()
            && !self.holds(ix, right)
        {
            let missing = right.name();
            self.log(
                ix,
                format!("`{name}` was refused: the `{missing}` right isn't granted"),
                cx,
            );
            self.refuse(ix, &action, cx);
            return;
        }
        let declares = |panel: &str| {
            self.plugins[ix]
                .manifest
                .as_ref()
                .is_ok_and(|manifest| manifest.panels.iter().any(|known| known.id == panel))
        };
        if action.panel().is_some_and(|panel| !declares(panel)) {
            let dropped = format!("`{name}` was dropped: the manifest has no such panel");
            self.log(ix, dropped, cx);
            return;
        }
        // One per act of the user's on the plugin, so it can't reopen
        // what the user closed or pop up by itself (spec 0018, flow 6).
        if matches!(action, Action::OpenPanel { .. })
            && !std::mem::take(&mut self.plugins[ix].acted)
        {
            let dropped = "`open_panel` was dropped: it follows only a command of the plugin's \
                           that the user ran, or something they did in one of its panels";
            self.log(ix, dropped.into(), cx);
            return;
        }
        if let Action::SetSettings { fields } = action {
            self.set_fields(ix, fields, cx);
            return;
        }
        let plugin = self.plugins[ix].id.clone();
        cx.emit(HostEvent::Action { plugin, action });
    }

    fn refuse(&mut self, ix: usize, action: &Action, cx: &mut Context<Self>) {
        let result = Event::ActionResult {
            id: action.id().cloned(),
            result: Outcome::Refused,
        };
        self.enqueue(ix, result, cx);
    }

    /// The plugin's process ended (flow 6). After exit status 0, or a stop
    /// Tern asked for, its next event starts it again; any other exit is a
    /// crash, and nothing restarts it.
    fn exited(&mut self, ix: usize, code: Option<i32>, cx: &mut Context<Self>) {
        let plugin = &mut self.plugins[ix];
        let Some(running) = plugin.running.take() else {
            return;
        };
        if running.stopping || code == Some(0) {
            self.pump(ix, cx);
        } else {
            plugin.stopped = true;
            plugin.queue.clear();
            let said = match code {
                Some(code) => format!("exited with code {code}"),
                None => "was killed".to_owned(),
            };
            let name = plugin.manifest.as_ref().map_or(&plugin.id, |m| &m.name);
            let notice = format!("Plugin {name} stopped: it {said}");
            self.log(ix, said, cx);
            cx.emit(HostEvent::Notice(notice));
            cx.emit(HostEvent::PanelsChanged);
        }
        cx.notify();
    }

    /// Tells a disabled plugin to stop: its stdin closes, and after
    /// [`STOP_GRACE`] it is killed with what it started.
    fn stop(&mut self, ix: usize, cx: &mut Context<Self>) {
        let plugin = &mut self.plugins[ix];
        plugin.queue.clear();
        let Some(running) = plugin.running.as_mut().filter(|running| !running.stopping) else {
            return;
        };
        running.stopping = true;
        running.process.close();
        let (id, run) = (plugin.id.clone(), running.run);
        let grace = cx.background_executor().timer(STOP_GRACE);
        cx.spawn(async move |this, cx| {
            grace.await;
            let _ = this.update(cx, |this, _| {
                let running = this
                    .plugins
                    .iter_mut()
                    .find(|plugin| plugin.id == id)
                    .and_then(|plugin| plugin.running.as_mut());
                if let Some(running) = running.filter(|running| running.run == run) {
                    running.process.kill();
                }
            });
        })
        .detach();
    }

    /// Ends every plugin as the app quits (flow 7): every stdin closes,
    /// then what still runs after [`STOP_GRACE`] in total is killed. It
    /// blocks, because GPUI doesn't wait that long for a quit's futures.
    fn shutdown(&mut self) {
        let mut running: Vec<Running> = self
            .plugins
            .iter_mut()
            .filter_map(|plugin| {
                plugin.queue.clear();
                plugin.running.take()
            })
            .collect();
        for running in &mut running {
            running.process.close();
        }
        let deadline = Instant::now() + STOP_GRACE;
        while Instant::now() < deadline && running.iter().any(|r| !r.process.exited()) {
            std::thread::sleep(Duration::from_millis(20));
        }
        // Dropping a process kills what is left of it.
    }

    fn log(&mut self, ix: usize, line: String, cx: &mut Context<Self>) {
        let log = &mut self.plugins[ix].log;
        if log.len() >= LOG_LINES {
            log.pop_front();
        }
        log.push_back(line);
        cx.notify();
    }
}

impl Plugin {
    fn new(found: Found) -> Self {
        Self {
            id: found.id,
            folder: found.folder,
            manifest: found.manifest,
            running: None,
            runs: 0,
            queue: VecDeque::new(),
            stopped: false,
            acted: false,
            log: VecDeque::new(),
            fields: Vec::new(),
            asking: false,
            denied: false,
            notified: None,
            swapping: false,
        }
    }
}

/// Lets the UI thread do its other work before the next batch, so a
/// plugin that floods doesn't hold up typing.
async fn breathe() {
    let mut waited = false;
    std::future::poll_fn(|cx| {
        if std::mem::replace(&mut waited, true) {
            Poll::Ready(())
        } else {
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    })
    .await;
}

/// The host against real plugin processes (spec 0016: Model, flows 1, 3,
/// 4, 6 and 7, AC1, 2, 3, 5 and 9; threat model 0005). A plugin here is one
/// script, run by `sh` on Unix and by Windows PowerShell on Windows, that
/// writes what it got into its own folder. Its threads wake the test's
/// tasks from outside GPUI's test scheduler, so each test allows it to park
/// and waits in real time; only the 2 s grace runs on the test clock.
#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::config::tests::TempDir;
    use gpui::{Entity, TestAppContext};
    use serde_json::Value;
    use std::cell::RefCell;
    use std::path::Path;
    use std::rc::Rc;

    /// How long a test waits for something a plugin does.
    const LIMIT: Duration = Duration::from_secs(30);
    const STEP: Duration = Duration::from_millis(20);
    /// How long a test watches for something that must not happen, after
    /// another plugin showed that plugins do start by then.
    const SETTLE: Duration = Duration::from_millis(500);

    /// The plugin, by its mode (the last entry of `run`). Every start adds
    /// the PID to `pids` and writes the file `err`, if there is one, to
    /// stderr.
    ///
    /// - `once`: reads one event into `events.log` and exits 0; `overlap`
    ///   appears if two of them ran at once.
    /// - `crash`: reads one event into `events.log` and exits 3.
    /// - `stay`: reads events into `events.log` and answers each with
    ///   `ready`; after the first one it writes the file `say` to stdout
    ///   before that. While the file `gate` is there, it sends `ready`
    ///   only once the file `go` appears, which it removes. On EOF it
    ///   writes `eof` and exits 0.
    /// - `flag`: reads one event, sends `ready` twice, then reads on
    ///   without ever sending `ready` again.
    /// - `hang`: never reads its stdin and ignores EOF.
    /// - `child`: as `hang`, after starting a child whose PID it writes to
    ///   `child-pid`.
    #[cfg(unix)]
    const SCRIPT: (&str, &str) = (
        "plugin.sh",
        r##"echo $$ >> pids
if [ -f err ]; then cat err >&2; fi
case "$1" in
once)
  if [ -e running ]; then echo overlap >> overlap; fi
  : > running
  if IFS= read -r line; then printf '%s\n' "$line" >> events.log; fi
  rm -f running
  exit 0 ;;
crash)
  if IFS= read -r line; then printf '%s\n' "$line" >> events.log; fi
  exit 3 ;;
stay)
  first=1
  while IFS= read -r line; do
    printf '%s\n' "$line" >> events.log
    if [ "$first" = 1 ] && [ -f say ]; then cat say; fi
    first=0
    if [ -f gate ]; then
      while [ ! -f go ]; do sleep 0.05; done
      rm -f go
    fi
    echo '{"action":"ready"}'
  done
  echo eof > eof
  exit 0 ;;
flag)
  if IFS= read -r line; then printf '%s\n' "$line" >> events.log; fi
  echo '{"action":"ready"}'
  echo '{"action":"ready"}'
  while IFS= read -r line; do printf '%s\n' "$line" >> events.log; done
  exit 0 ;;
hang)
  exec sleep 60 ;;
child)
  sleep 60 &
  echo $! > child-pid
  exec sleep 60 ;;
esac
"##,
    );

    #[cfg(windows)]
    const SCRIPT: (&str, &str) = (
        "plugin.ps1",
        r##"param([string]$mode)
$dir = $PSScriptRoot
# The protocol is UTF-8; [Console]::In and Out would use the OEM code page.
$utf8 = New-Object System.Text.UTF8Encoding $false
$stdin = New-Object System.IO.StreamReader([Console]::OpenStandardInput(), $utf8)
$stdout = New-Object System.IO.StreamWriter([Console]::OpenStandardOutput(), $utf8)
$stdout.AutoFlush = $true
function Note([string]$file, [string]$text) {
    [System.IO.File]::AppendAllText((Join-Path $dir $file), $text + "`n")
}
function Has([string]$file) { Test-Path (Join-Path $dir $file) }
function Take { $stdin.ReadLine() }
function Say([string]$file) {
    $stdout.Write([System.IO.File]::ReadAllText((Join-Path $dir $file)))
}
Note 'pids' "$PID"
if (Has 'err') { [Console]::Error.Write([System.IO.File]::ReadAllText((Join-Path $dir 'err'))) }
switch ($mode) {
    'once' {
        if (Has 'running') { Note 'overlap' 'overlap' }
        Note 'running' 'running'
        $line = Take
        if ($null -ne $line) { Note 'events.log' $line }
        Remove-Item (Join-Path $dir 'running')
        exit 0
    }
    'crash' {
        $line = Take
        if ($null -ne $line) { Note 'events.log' $line }
        exit 3
    }
    'stay' {
        $first = $true
        while ($null -ne ($line = Take)) {
            Note 'events.log' $line
            if ($first -and (Has 'say')) { Say 'say' }
            $first = $false
            if (Has 'gate') {
                while (-not (Has 'go')) { Start-Sleep -Milliseconds 50 }
                Remove-Item (Join-Path $dir 'go')
            }
            $stdout.WriteLine('{"action":"ready"}')
        }
        Note 'eof' 'eof'
        exit 0
    }
    'flag' {
        $line = Take
        if ($null -ne $line) { Note 'events.log' $line }
        $stdout.WriteLine('{"action":"ready"}')
        $stdout.WriteLine('{"action":"ready"}')
        while ($null -ne ($line = Take)) { Note 'events.log' $line }
        exit 0
    }
    'hang' { Start-Sleep -Seconds 60 }
    'child' {
        $info = New-Object System.Diagnostics.ProcessStartInfo
        $info.FileName = 'powershell.exe'
        $info.Arguments = '-NoProfile -Command Start-Sleep -Seconds 60'
        $info.UseShellExecute = $false
        $info.CreateNoWindow = $true
        $child = [System.Diagnostics.Process]::Start($info)
        Note 'child-pid' "$($child.Id)"
        Start-Sleep -Seconds 60
    }
}
"##,
    );

    /// The command line of the plugin in `mode`: what its manifest names
    /// and what the user confirmed.
    pub(crate) fn run(mode: &str) -> Vec<String> {
        let interpreter: &[&str] = if cfg!(windows) {
            &[
                "powershell.exe",
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
            ]
        } else {
            &["sh"]
        };
        let argv = interpreter.iter().copied().chain([SCRIPT.0, mode]);
        argv.map(str::to_owned).collect()
    }

    /// What the user ticked for an enabled plugin running in `mode`.
    pub(crate) fn grant(mode: &str, rights: &[Right], events: &[Subscription]) -> PluginSettings {
        PluginSettings {
            enabled: true,
            run: run(mode),
            rights: rights.to_vec(),
            events: events.to_vec(),
            settings: BTreeMap::new(),
            ..PluginSettings::default()
        }
    }

    /// A plugin that hears panes open and close, in the manifest and in
    /// the config.
    const HEARS_PANES: &str = "events: [pane_opened, pane_closed]\n";
    const PANES: &[Subscription] = &[Subscription::PaneOpened, Subscription::PaneClosed];

    fn granted<'a>(
        plugins: impl IntoIterator<Item = (&'a str, PluginSettings)>,
    ) -> BTreeMap<String, PluginSettings> {
        let named = plugins
            .into_iter()
            .map(|(id, plugin)| (id.to_owned(), plugin));
        named.collect()
    }

    /// What the host told the workspace.
    #[derive(Clone, Debug, PartialEq)]
    enum Said {
        Action(String, Action),
        Notice(String),
    }

    type Seen = Rc<RefCell<Vec<Said>>>;

    fn notices(seen: &Seen) -> Vec<String> {
        let seen = seen.borrow();
        let notices = seen.iter().filter_map(|said| match said {
            Said::Notice(notice) => Some(notice.clone()),
            Said::Action(..) => None,
        });
        notices.collect()
    }

    fn actions(seen: &Seen) -> Vec<(String, Action)> {
        let seen = seen.borrow();
        let actions = seen.iter().filter_map(|said| match said {
            Said::Action(plugin, action) => Some((plugin.clone(), action.clone())),
            Said::Notice(_) => None,
        });
        actions.collect()
    }

    /// A plugins folder of its own for one test.
    pub(crate) struct Lab {
        /// The app of the host, to quit before the folder goes.
        app: RefCell<Option<TestAppContext>>,
        dir: TempDir,
    }

    /// Ends the plugins before their folder is removed: on Windows a
    /// folder that is a running process's working directory stays. A
    /// failed test quits too, without a second panic hiding its own.
    impl Drop for Lab {
        fn drop(&mut self) {
            let Some(app) = self.app.take() else {
                return;
            };
            if std::thread::panicking() {
                let quit = std::panic::AssertUnwindSafe(|| app.quit());
                let _ = std::panic::catch_unwind(quit);
            } else {
                app.quit();
            }
        }
    }

    impl Lab {
        /// `name` must be unique among all tests.
        pub(crate) fn new(name: &str) -> Self {
            Self {
                app: RefCell::new(None),
                dir: TempDir::new(&format!("plugins-host-{name}")),
            }
        }

        /// Plugin `id` running the script in `mode`; `declares` are the
        /// manifest's further lines. Returns its folder.
        pub(crate) fn plugin(&self, id: &str, mode: &str, declares: &str) -> PathBuf {
            let run = serde_json::to_string(&run(mode)).expect("an argv is JSON");
            let manifest = format!("api: 1\nid: {id}\nname: Name of {id}\nrun: {run}\n{declares}");
            self.folder(id, &manifest)
        }

        /// Plugin `id` with the script and `manifest` as its `plugin.yaml`.
        pub(crate) fn folder(&self, id: &str, manifest: &str) -> PathBuf {
            let folder = self.dir.path().join(id);
            std::fs::create_dir_all(&folder).expect("create the plugin's folder");
            std::fs::write(folder.join("plugin.yaml"), manifest).expect("write plugin.yaml");
            std::fs::write(folder.join(SCRIPT.0), SCRIPT.1).expect("write the plugin");
            folder
        }

        /// The plugins folder, for a host a test makes itself.
        pub(crate) fn root(&self) -> PathBuf {
            self.dir.path().to_owned()
        }

        /// Plugin `id` installed at `version`, running the script in
        /// `mode`, whose every start notes its version (see [`ran`]).
        /// Returns its folder.
        pub(crate) fn versioned(
            &self,
            id: &str,
            version: &str,
            mode: &str,
            declares: &str,
        ) -> PathBuf {
            let folder = self.dir.path().join(id);
            versioned_at(&folder, id, version, mode, declares);
            folder
        }

        /// The same, downloaded to wait at `.updates/<id>/<version>/`.
        pub(crate) fn update(
            &self,
            id: &str,
            version: &str,
            mode: &str,
            declares: &str,
        ) -> PathBuf {
            let folder = self.dir.path().join(".updates").join(id).join(version);
            versioned_at(&folder, id, version, mode, declares);
            folder
        }

        /// Has the lab quit `cx`'s app before its folder goes, which ends
        /// the plugins a host there started.
        pub(crate) fn ends_with(&self, cx: &TestAppContext) {
            cx.executor().allow_parking();
            self.app.replace(Some(cx.clone()));
        }

        /// A host that found this lab's plugins, with `granted` as the
        /// config's `plugins:`, and what it tells the workspace.
        fn host<'a>(
            &self,
            cx: &mut TestAppContext,
            plugins: impl IntoIterator<Item = (&'a str, PluginSettings)>,
        ) -> (Entity<Host>, Seen) {
            self.host_from(cx, &[], plugins)
        }

        /// [`Lab::host`] with `sources` as the registries that are on.
        fn host_from<'a>(
            &self,
            cx: &mut TestAppContext,
            sources: &[&str],
            plugins: impl IntoIterator<Item = (&'a str, PluginSettings)>,
        ) -> (Entity<Host>, Seen) {
            cx.executor().allow_parking();
            self.app.replace(Some(cx.clone()));
            let root = Some(self.dir.path().to_owned());
            let granted = granted(plugins);
            let sources = sources.iter().map(|base| base.to_string()).collect();
            let host = cx.new(|cx| {
                let mut host = Host::new(root, granted, cx);
                host.set_registries(sources);
                host
            });
            let seen = Seen::default();
            cx.update(|cx| {
                let seen = Rc::clone(&seen);
                cx.subscribe(&host, move |_, event: &HostEvent, _| {
                    seen.borrow_mut().extend(match event {
                        HostEvent::Action { plugin, action } => {
                            Some(Said::Action(plugin.clone(), action.clone()))
                        }
                        HostEvent::Notice(notice) => Some(Said::Notice(notice.clone())),
                        HostEvent::PanelsChanged | HostEvent::Restarted(_) => None,
                    });
                })
                .detach();
            });
            host.update(cx, |host, cx| host.discover(cx));
            wait_until(cx, "the plugins to be found", |cx| {
                host.read_with(cx, |host, _| !host.plugins.is_empty())
            });
            (host, seen)
        }
    }

    /// The script, noting "<version> <PID>" at every start in
    /// `.ran-<id>.log` in the plugins folder: a plugin's own folder goes
    /// when an update replaces it, and a file per plugin keeps plugins
    /// that start at once from writing to the same file.
    fn versioned_script() -> String {
        let (start, noted) = if cfg!(windows) {
            (
                "Note 'pids' \"$PID\"",
                r#"Note 'pids' "$PID"
$version = ([System.IO.File]::ReadAllText((Join-Path $dir 'version'))).Trim()
$ran = Join-Path $dir "..\.ran-$(Split-Path $dir -Leaf).log"
[System.IO.File]::AppendAllText($ran, "$version $PID`n")"#,
            )
        } else {
            (
                "echo $$ >> pids",
                r#"echo $$ >> pids
printf '%s %s\n' "$(cat version)" $$ >> "../.ran-$(basename "$PWD").log""#,
            )
        };
        assert!(SCRIPT.1.contains(start), "the script changed");
        SCRIPT.1.replacen(start, noted, 1)
    }

    /// Plugin `id` at `version` in `folder`, as [`Lab::versioned`] has it.
    fn versioned_at(folder: &Path, id: &str, version: &str, mode: &str, declares: &str) {
        let run = serde_json::to_string(&run(mode)).expect("an argv is JSON");
        let manifest = format!(
            "api: 1\nid: {id}\nname: Name of {id}\nversion: \"{version}\"\nrun: {run}\n{declares}"
        );
        std::fs::create_dir_all(folder).expect("create the plugin's folder");
        std::fs::write(folder.join("plugin.yaml"), manifest).expect("write plugin.yaml");
        std::fs::write(folder.join("version"), version).expect("write its version");
        std::fs::write(folder.join(SCRIPT.0), versioned_script()).expect("write the plugin");
    }

    /// The version of each start of versioned plugin `id` so far, in
    /// order, with its PID.
    pub(crate) fn ran(lab: &Lab, id: &str) -> Vec<(String, String)> {
        let log = format!(".ran-{id}.log");
        let starts = lines(&lab.root(), &log).into_iter().filter_map(|line| {
            let (version, pid) = line.trim().split_once(' ')?;
            Some((version.to_owned(), pid.to_owned()))
        });
        starts.collect()
    }

    /// The versions of [`ran`], without the PIDs.
    fn ran_versions(lab: &Lab, id: &str) -> Vec<String> {
        ran(lab, id)
            .into_iter()
            .map(|(version, _)| version)
            .collect()
    }

    /// Runs the app's tasks until `done`, in real time: a plugin's threads
    /// aren't on the test scheduler.
    pub(crate) fn wait_until(
        cx: &mut TestAppContext,
        what: &str,
        mut done: impl FnMut(&mut TestAppContext) -> bool,
    ) {
        let deadline = Instant::now() + LIMIT;
        loop {
            cx.run_until_parked();
            if done(cx) {
                return;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(STEP);
        }
    }

    /// Gives something that must not happen the time to happen.
    pub(crate) fn settle(cx: &mut TestAppContext) {
        let deadline = Instant::now() + SETTLE;
        while Instant::now() < deadline {
            cx.run_until_parked();
            std::thread::sleep(STEP);
        }
        cx.run_until_parked();
    }

    fn state(host: &Entity<Host>, cx: &mut TestAppContext, id: &str) -> Option<State> {
        cx.run_until_parked();
        host.read_with(cx, |host, _| host.state(id))
    }

    fn log(host: &Entity<Host>, cx: &mut TestAppContext, id: &str) -> Vec<String> {
        cx.run_until_parked();
        host.read_with(cx, |host, _| host.log_of(id).map(str::to_owned).collect())
    }

    /// What `pane_info` adds to a pane; each part is easy to find in a
    /// line.
    fn details() -> PaneInfo {
        PaneInfo {
            title: "TITLE-vim-secret".into(),
            cwd: Some("CWD-projects".into()),
            profile: "PROFILE-work".into(),
            host: Some("HOST-me-at-bastion".into()),
        }
    }

    const DETAILS: [&str; 4] = [
        "TITLE-vim-secret",
        "CWD-projects",
        "PROFILE-work",
        "HOST-me-at-bastion",
    ];

    fn open(host: &Entity<Host>, cx: &mut TestAppContext, pane: u64) {
        host.update(cx, |host, cx| host.pane_opened(pane, &details(), cx));
    }

    fn close(host: &Entity<Host>, cx: &mut TestAppContext, pane: u64) {
        host.update(cx, |host, cx| host.pane_closed(pane, cx));
    }

    /// The config was reloaded with `plugins` as its `plugins:`.
    fn regrant<'a>(
        host: &Entity<Host>,
        cx: &mut TestAppContext,
        plugins: impl IntoIterator<Item = (&'a str, PluginSettings)>,
    ) {
        let granted = granted(plugins);
        host.update(cx, |host, cx| host.set_granted(granted, cx));
    }

    /// The finished lines of `file` in a plugin's folder; none if it isn't
    /// there.
    fn lines(folder: &Path, file: &str) -> Vec<String> {
        let text = std::fs::read_to_string(folder.join(file)).unwrap_or_default();
        let finished = text.rfind('\n').map_or("", |end| &text[..end]);
        let lines = finished.lines().filter(|line| !line.is_empty());
        lines.map(str::to_owned).collect()
    }

    /// The events the plugin in `folder` got so far, in order.
    pub(crate) fn events(folder: &Path) -> Vec<Value> {
        let parse = |line: String| {
            serde_json::from_str(&line)
                .unwrap_or_else(|error| panic!("an event isn't JSON ({error}): {line}"))
        };
        lines(folder, "events.log").into_iter().map(parse).collect()
    }

    fn wait_for_lines(
        cx: &mut TestAppContext,
        folder: &Path,
        file: &str,
        count: usize,
    ) -> Vec<String> {
        let what = format!("{count} lines in {}", folder.join(file).display());
        wait_until(cx, &what, |_| lines(folder, file).len() >= count);
        lines(folder, file)
    }

    pub(crate) fn wait_for_events(
        cx: &mut TestAppContext,
        folder: &Path,
        count: usize,
    ) -> Vec<Value> {
        wait_for_lines(cx, folder, "events.log", count);
        events(folder)
    }

    /// The name of each event, in order.
    pub(crate) fn names(events: &[Value]) -> Vec<&str> {
        let names = events.iter().map(|event| event["event"].as_str());
        names.map(|name| name.expect("an event's name")).collect()
    }

    /// The pane each event is about, in order.
    fn panes(events: &[Value]) -> Vec<u64> {
        let panes = events.iter().map(|event| event["pane"]["id"].as_u64());
        panes.map(|pane| pane.expect("a pane's ID")).collect()
    }

    /// The PIDs of every start of the plugin in `folder`.
    pub(crate) fn pids(folder: &Path) -> Vec<String> {
        lines(folder, "pids")
    }

    /// The PID of the plugin's first process, once it runs.
    fn first_pid(cx: &mut TestAppContext, folder: &Path) -> String {
        wait_for_lines(cx, folder, "pids", 1).remove(0)
    }

    /// Whether `pid` is a process: `kill -0` only asks, it signals nothing.
    #[cfg(unix)]
    fn alive(pid: &str) -> bool {
        std::process::Command::new("kill")
            .args(["-0", pid])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }

    /// Whether `pid` is a process, asked of `tasklist`.
    #[cfg(windows)]
    fn alive(pid: &str) -> bool {
        let listed = std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
            .output()
            .expect("tasklist runs");
        String::from_utf8_lossy(&listed.stdout).contains(&format!(",\"{pid}\","))
    }

    /// Waits for process `pid` to be gone; what was killed may take a
    /// moment to leave the process table.
    fn wait_gone(pid: &str, what: &str) {
        let deadline = Instant::now() + LIMIT;
        while alive(pid) {
            assert!(Instant::now() < deadline, "{what} {pid} still runs");
            std::thread::sleep(STEP);
        }
    }

    /// AC1, §Model "Disabled until enabled": a found plugin is listed and
    /// its program hasn't run, whether the config doesn't name it or says
    /// `enabled: false`. Flow 2: enabling it starts it only because
    /// `start` is ticked.
    #[gpui::test]
    fn a_found_plugin_is_listed_and_not_run_until_it_is_enabled(cx: &mut TestAppContext) {
        let lab = Lab::new("disabled");
        let declares = "events: [start]\n";
        let fresh = lab.plugin("fresh", "stay", declares);
        let off = lab.plugin("off", "stay", declares);
        let control = lab.plugin("control", "stay", declares);
        let hears_start = || grant("stay", &[], &[Subscription::Start]);
        let disabled = || PluginSettings {
            enabled: false,
            ..hears_start()
        };
        let (host, seen) = lab.host(cx, [("off", disabled()), ("control", hears_start())]);

        assert_eq!(state(&host, cx, "fresh"), Some(State::Disabled));
        assert_eq!(state(&host, cx, "off"), Some(State::Disabled));
        assert_eq!(state(&host, cx, "absent"), None);
        wait_for_events(cx, &control, 1);
        settle(cx);
        assert_eq!(pids(&fresh), [""; 0], "a plugin nobody enabled ran");
        assert_eq!(pids(&off), [""; 0], "a disabled plugin ran");
        assert_eq!(state(&host, cx, "fresh"), Some(State::Disabled));

        let all = [
            ("fresh", hears_start()),
            ("off", hears_start()),
            ("control", hears_start()),
        ];
        regrant(&host, cx, all);
        assert_eq!(names(&wait_for_events(cx, &fresh, 1)), ["start"]);
        assert_eq!(names(&wait_for_events(cx, &off, 1)), ["start"]);
        settle(cx);
        // `start` is sent when a plugin is enabled, not on every reload.
        assert_eq!(names(&events(&control)), ["start"]);
        assert_eq!(pids(&control).len(), 1);
        assert_eq!(notices(&seen), [""; 0]);
    }

    /// AC1 and flow 1: a manifest with `api: 2`, a name another plugin
    /// has, or the name `Tern` is listed as unusable and never started,
    /// even enabled with `start` ticked.
    #[gpui::test]
    fn an_unusable_plugin_is_listed_with_its_reason_and_never_started(cx: &mut TestAppContext) {
        let lab = Lab::new("unusable");
        let argv = serde_json::to_string(&run("stay")).expect("an argv is JSON");
        let manifest = |api: u32, id: &str, name: &str| {
            format!(
                "api: {api}\nid: {id}\nname: {name}\nrun: {argv}\nevents: [start, pane_opened]\n"
            )
        };
        let folders = [
            lab.folder("future", &manifest(2, "future", "Future")),
            lab.folder("moved", &manifest(1, "elsewhere", "Moved")),
            lab.folder("twin-a", &manifest(1, "twin-a", "Twin")),
            lab.folder("twin-b", &manifest(1, "twin-b", "TWIN")),
            lab.folder("tern", &manifest(1, "tern", "tern")),
            lab.folder("broken", "api: 1\nid: broken\nname: {oops\n"),
        ];
        let control = lab.plugin("control", "stay", "events: [start, pane_opened]\n");
        let ids = ["future", "moved", "twin-a", "twin-b", "tern", "broken"];
        let hears = || {
            grant(
                "stay",
                &[],
                &[Subscription::Start, Subscription::PaneOpened],
            )
        };
        let all = ids.into_iter().chain(["control"]).map(|id| (id, hears()));
        let (host, seen) = lab.host(cx, all);

        open(&host, cx, 1);
        wait_for_events(cx, &control, 2);
        settle(cx);
        for (id, folder) in ids.into_iter().zip(&folders) {
            let state = state(&host, cx, id);
            assert!(
                matches!(&state, Some(State::Unusable(reason)) if !reason.is_empty()),
                "{id} is {state:?}"
            );
            assert_eq!(pids(folder), [""; 0], "{id} ran");
        }
        assert_eq!(notices(&seen), [""; 0]);
    }

    /// §Model, Events: `start` is "sent only when the manifest lists" it
    /// "and the user ticked" it, "once after discovery".
    #[gpui::test]
    fn start_is_sent_once_and_only_when_declared_and_ticked(cx: &mut TestAppContext) {
        let lab = Lab::new("start");
        let both = lab.plugin("both", "stay", "events: [start]\n");
        let unticked = lab.plugin("unticked", "stay", "events: [start, pane_opened]\n");
        let undeclared = lab.plugin("undeclared", "stay", "events: [pane_opened]\n");
        let (host, seen) = lab.host(
            cx,
            [
                ("both", grant("stay", &[], &[Subscription::Start])),
                ("unticked", grant("stay", &[], &[Subscription::PaneOpened])),
                (
                    "undeclared",
                    grant(
                        "stay",
                        &[],
                        &[Subscription::Start, Subscription::PaneOpened],
                    ),
                ),
            ],
        );

        assert_eq!(names(&wait_for_events(cx, &both, 1)), ["start"]);
        settle(cx);
        assert_eq!(names(&events(&both)), ["start"], "`start` came twice");
        assert_eq!(pids(&both).len(), 1);
        for (id, folder) in [("unticked", &unticked), ("undeclared", &undeclared)] {
            assert_eq!(pids(folder), [""; 0], "{id} was started");
            assert_eq!(state(&host, cx, id), Some(State::Idle));
        }
        // Their first event starts them, and `start` never comes.
        open(&host, cx, 1);
        for folder in [&unticked, &undeclared] {
            assert_eq!(names(&wait_for_events(cx, folder, 1)), ["pane_opened"]);
        }
        settle(cx);
        assert_eq!(names(&events(&both)), ["start"], "an event nobody ticked");
        assert_eq!(notices(&seen), [""; 0]);
    }

    /// AC2, §Model "started by its first event": enabling starts nothing;
    /// the first event starts the process and is its first line, one JSON
    /// object with the plugin's settings.
    #[gpui::test]
    fn an_enabled_plugin_has_no_process_until_its_first_event(cx: &mut TestAppContext) {
        use crate::config::Setting;
        let lab = Lab::new("lazy");
        let lazy = lab.plugin("lazy", "stay", HEARS_PANES);
        let control = lab.plugin("control", "stay", "events: [start]\n");
        let settings = BTreeMap::from([
            (
                "socket".to_owned(),
                Setting::Text("/var/run/docker.sock".into()),
            ),
            ("tls".to_owned(), Setting::Bool(true)),
        ]);
        let ticked = PluginSettings {
            settings,
            ..grant("stay", &[], PANES)
        };
        let started = grant("stay", &[], &[Subscription::Start]);
        let (host, _seen) = lab.host(cx, [("lazy", ticked), ("control", started)]);

        wait_for_events(cx, &control, 1);
        settle(cx);
        assert_eq!(state(&host, cx, "lazy"), Some(State::Idle));
        assert_eq!(pids(&lazy), [""; 0], "it runs before any event");

        open(&host, cx, 3);
        let got = wait_for_events(cx, &lazy, 1);
        assert_eq!(state(&host, cx, "lazy"), Some(State::Running));
        assert_eq!(pids(&lazy).len(), 1);
        assert_eq!(got[0]["api"], 1);
        assert_eq!(got[0]["event"], "pane_opened");
        assert_eq!(panes(&got), [3]);
        assert_eq!(
            got[0]["settings"],
            serde_json::json!({ "socket": "/var/run/docker.sock", "tls": true })
        );
    }

    /// AC3, §Model "One process per plugin" and "One event at a time": a
    /// plugin that reads one line and exits 0 is started once per event,
    /// each process after the one before it exited, each getting one line,
    /// none lost, in order, with no notice.
    #[gpui::test]
    fn a_plugin_that_exits_after_each_event_is_started_again_for_the_next(cx: &mut TestAppContext) {
        let lab = Lab::new("once");
        let once = lab.plugin("once", "once", HEARS_PANES);
        let (host, seen) = lab.host(cx, [("once", grant("once", &[], PANES))]);

        for pane in 1..=5 {
            open(&host, cx, pane);
        }
        close(&host, cx, 5);
        let got = wait_for_events(cx, &once, 6);
        assert_eq!(panes(&got), [1, 2, 3, 4, 5, 5]);
        assert_eq!(names(&got)[5], "pane_closed");
        wait_until(cx, "the last process to exit", |cx| {
            state(&host, cx, "once") == Some(State::Idle)
        });
        settle(cx);
        assert_eq!(events(&once).len(), 6, "an event came twice");
        assert_eq!(pids(&once).len(), 6, "one process per event");
        assert!(!once.join("overlap").exists(), "two processes ran at once");
        assert_eq!(notices(&seen), [""; 0], "exit status 0 shows nothing");
        assert_eq!(state(&host, cx, "once"), Some(State::Idle));
    }

    /// AC3, §Model "One event at a time": a plugin that stays running gets
    /// its next event only after it sent `ready`, in the same process.
    #[gpui::test]
    fn a_plugin_that_stays_gets_its_next_event_only_after_ready(cx: &mut TestAppContext) {
        let lab = Lab::new("ready");
        let stays = lab.plugin("stays", "stay", HEARS_PANES);
        std::fs::write(stays.join("gate"), "").expect("write gate");
        let (host, seen) = lab.host(cx, [("stays", grant("stay", &[], PANES))]);

        for pane in 1..=3 {
            open(&host, cx, pane);
        }
        for arrived in 1..=3 {
            let got = wait_for_events(cx, &stays, arrived);
            settle(cx);
            let expected: Vec<u64> = (1..=arrived as u64).collect();
            assert_eq!(panes(&got), expected);
            assert_eq!(
                panes(&events(&stays)),
                expected,
                "an event came before `ready`"
            );
            std::fs::write(stays.join("go"), "").expect("write go");
        }
        settle(cx);
        assert_eq!(pids(&stays).len(), 1, "one process got them all");
        assert_eq!(state(&host, cx, "stays"), Some(State::Running));
        assert_eq!(notices(&seen), [""; 0]);
    }

    /// §Model: "Each `ready` asks for one more event: a plugin that sends
    /// two gets two." Two `ready` after the first event let two events
    /// through, and no third.
    #[gpui::test]
    fn each_ready_asks_for_one_more_event(cx: &mut TestAppContext) {
        let lab = Lab::new("ready-count");
        let flag = lab.plugin("flag", "flag", HEARS_PANES);
        let (host, _seen) = lab.host(cx, [("flag", grant("flag", &[], PANES))]);

        for pane in 1..=4 {
            open(&host, cx, pane);
        }
        assert_eq!(panes(&wait_for_events(cx, &flag, 3)), [1, 2, 3]);
        settle(cx);
        assert_eq!(
            panes(&events(&flag)),
            [1, 2, 3],
            "the fourth event came without a third `ready`"
        );
    }

    /// §Model, TM-plug-12: a manifest whose `run` differs from the command
    /// line the user confirmed is not started, by `start` or by any other
    /// event, until the config names the manifest's `run`.
    #[gpui::test]
    fn a_plugin_whose_run_differs_from_the_confirmed_one_is_not_started(cx: &mut TestAppContext) {
        let lab = Lab::new("run-differs");
        let declares = "events: [start, pane_opened]\n";
        let swapped = lab.plugin("swapped", "stay", declares);
        let longer = lab.plugin("longer", "stay", declares);
        let unconfirmed = lab.plugin("unconfirmed", "stay", declares);
        let control = lab.plugin("control", "stay", declares);
        let hears = |run: Vec<String>| PluginSettings {
            run,
            ..grant(
                "stay",
                &[],
                &[Subscription::Start, Subscription::PaneOpened],
            )
        };
        let mut more = run("stay");
        more.push("--verbose".into());
        let (host, seen) = lab.host(
            cx,
            [
                // What the user confirmed was the plugin in another mode.
                ("swapped", hears(run("once"))),
                ("longer", hears(more)),
                ("unconfirmed", hears(Vec::new())),
                ("control", hears(run("stay"))),
            ],
        );

        open(&host, cx, 1);
        wait_for_events(cx, &control, 2);
        settle(cx);
        let folders = [
            ("swapped", &swapped),
            ("longer", &longer),
            ("unconfirmed", &unconfirmed),
        ];
        for (id, folder) in folders {
            assert_eq!(pids(folder), [""; 0], "{id} was started");
            assert_ne!(state(&host, cx, id), Some(State::Running), "{id}");
        }
        assert_eq!(notices(&seen), [""; 0]);

        // The confirmation again, for the manifest's command line.
        regrant(
            &host,
            cx,
            ["swapped", "longer", "unconfirmed", "control"].map(|id| (id, hears(run("stay")))),
        );
        for (_, folder) in folders {
            assert_eq!(names(&wait_for_events(cx, folder, 1)), ["start"]);
        }
    }

    /// AC5, flow 4, §Model "The rights … in force are the granted ones
    /// that the manifest still declares": an action whose right isn't
    /// ticked, or isn't declared, never reaches the workspace; the plugin
    /// gets `refused` with the action's `id`, and its log names the right,
    /// never the action's text (TM-plug-17). No other plugin hears of it
    /// (TM-plug-19).
    #[gpui::test]
    fn an_action_without_its_right_is_refused_and_the_log_names_the_right(cx: &mut TestAppContext) {
        let lab = Lab::new("refused");
        let rights = "rights: [terminal_write, terminal_read, open_tab]\n";
        let unticked = lab.plugin("unticked", "stay", &format!("{HEARS_PANES}{rights}"));
        let undeclared = lab.plugin("undeclared", "stay", HEARS_PANES);
        let bystander = lab.plugin("bystander", "stay", HEARS_PANES);
        let asks = concat!(
            r#"{"action":"run_command","id":11,"text":"echo SECRET-TEXT"}"#,
            "\n",
            r#"{"action":"read_output","id":"twelve","lines":5}"#,
            "\n",
            r#"{"action":"open_tab","id":13,"argv":["SECRET-TEXT","-x"]}"#,
            "\n",
        );
        for folder in [&unticked, &undeclared] {
            std::fs::write(folder.join("say"), asks).expect("write say");
        }
        let every = [Right::TerminalWrite, Right::TerminalRead, Right::OpenTab];
        let (host, seen) = lab.host(
            cx,
            [
                ("unticked", grant("stay", &[], PANES)),
                ("undeclared", grant("stay", &every, PANES)),
                ("bystander", grant("stay", &every, PANES)),
            ],
        );

        open(&host, cx, 1);
        for (id, folder) in [("unticked", &unticked), ("undeclared", &undeclared)] {
            let got = wait_for_events(cx, folder, 4);
            let results = ["action_result"; 3];
            assert_eq!(names(&got), [&["pane_opened"][..], &results[..]].concat());
            let ids: Vec<&Value> = got[1..].iter().map(|event| &event["id"]).collect();
            assert_eq!(
                ids,
                [&Value::from(11), &Value::from("twelve"), &Value::from(13)]
            );
            for result in &got[1..] {
                assert_eq!(result["result"], "refused", "{id}: {result}");
            }
            let log = log(&host, cx, id).join("\n");
            for right in ["terminal_write", "terminal_read", "open_tab"] {
                assert!(
                    log.contains(right),
                    "{id}'s log doesn't name {right}: {log}"
                );
            }
            assert!(!log.contains("SECRET-TEXT"), "{id}'s log holds a payload");
        }
        settle(cx);
        assert!(
            actions(&seen).is_empty(),
            "a refused action was carried out"
        );
        assert_eq!(notices(&seen), [""; 0], "a notice per refused line");
        assert_eq!(names(&events(&bystander)), ["pane_opened"]);
        assert_eq!(log(&host, cx, "bystander"), [""; 0]);
    }

    /// Flow 4: an unknown action, a malformed line and an action for a
    /// panel the manifest doesn't declare are dropped, each "with a line
    /// in the plugin's log, not a notice per line". The plugin carries on,
    /// and its next action is carried out.
    #[gpui::test]
    fn a_line_tern_cannot_carry_out_is_dropped_with_a_log_line(cx: &mut TestAppContext) {
        let lab = Lab::new("dropped");
        let panels = "panels: [{ id: containers, title: Containers }]\n";
        let chatty = lab.plugin("chatty", "stay", &format!("{HEARS_PANES}{panels}"));
        let says = concat!(
            "SECRET-TEXT is no JSON\n",
            r#"{"action":"fly","to":"SECRET-TEXT"}"#,
            "\n",
            r#"{"action":"open_panel","panel":"other"}"#,
            "\n",
            r#"{"action":"append_log","panel":"other","text":"SECRET-TEXT"}"#,
            "\n",
            r#"{"action":"append_log","panel":"containers","text":"up"}"#,
            "\n",
        );
        std::fs::write(chatty.join("say"), says).expect("write say");
        let (host, seen) = lab.host(cx, [("chatty", grant("stay", &[], PANES))]);

        open(&host, cx, 1);
        wait_until(cx, "the declared panel's action", |_| {
            !actions(&seen).is_empty()
        });
        open(&host, cx, 2);
        assert_eq!(panes(&wait_for_events(cx, &chatty, 2)), [1, 2]);
        let shown = Action::AppendLog {
            panel: "containers".into(),
            text: "up".into(),
        };
        assert_eq!(actions(&seen), [("chatty".to_owned(), shown)]);
        let log = log(&host, cx, "chatty");
        assert_eq!(log.len(), 4, "one line for each dropped line: {log:?}");
        assert!(!log.join("\n").contains("SECRET-TEXT"), "{log:?}");
        assert_eq!(notices(&seen), [""; 0]);
        assert_eq!(state(&host, cx, "chatty"), Some(State::Running));
        assert_eq!(pids(&chatty).len(), 1);
    }

    /// Flow 4, TM-plug-01: an action a plugin may ask for reaches the
    /// workspace as it was sent, under the ID of the plugin whose process
    /// sent it. `ready` is the host's own business, and the host answers
    /// no action that waits for the user.
    #[gpui::test]
    fn a_permitted_action_reaches_the_workspace_under_its_plugins_id(cx: &mut TestAppContext) {
        let lab = Lab::new("permitted");
        let declares = format!("{HEARS_PANES}rights: [terminal_write]\n");
        let writer = lab.plugin("writer", "stay", &declares);
        let other = lab.plugin("other", "stay", &declares);
        let say = |folder: &Path, text: &str| {
            let lines = format!(
                "{{\"action\":\"run_command\",\"id\":9,\"pane\":4,\"text\":\"{text}\"}}\n\
                 {{\"action\":\"notify\",\"text\":\"{text}\"}}\n"
            );
            std::fs::write(folder.join("say"), lines).expect("write say");
        };
        say(&writer, "from writer");
        say(&other, "from other");
        let ticked = || grant("stay", &[Right::TerminalWrite], PANES);
        let (host, seen) = lab.host(cx, [("writer", ticked()), ("other", ticked())]);

        open(&host, cx, 1);
        wait_until(cx, "four actions", |_| actions(&seen).len() >= 4);
        settle(cx);
        let of = |plugin: &str| -> Vec<Action> {
            let all = actions(&seen).into_iter();
            let theirs = all.filter(|(sender, _)| sender == plugin);
            theirs.map(|(_, action)| action).collect()
        };
        for (plugin, text) in [("writer", "from writer"), ("other", "from other")] {
            let expected = [
                Action::RunCommand {
                    id: Some(protocol::Id::Number(9)),
                    pane: Some(4),
                    text: text.into(),
                },
                Action::Notify { text: text.into() },
            ];
            assert_eq!(of(plugin), expected, "{plugin}");
        }
        assert_eq!(actions(&seen).len(), 4);
        for folder in [&writer, &other] {
            assert_eq!(names(&events(folder)), ["pane_opened"]);
        }
        assert_eq!(notices(&seen), [""; 0]);
    }

    /// §Model: "stderr is the plugin's log, never parsed": an action
    /// written there is a log line, not an action.
    #[gpui::test]
    fn stderr_is_the_plugins_log_and_never_an_action(cx: &mut TestAppContext) {
        let lab = Lab::new("stderr");
        let noisy = lab.plugin("noisy", "stay", HEARS_PANES);
        let quiet = lab.plugin("quiet", "stay", HEARS_PANES);
        let err = "{\"action\":\"notify\",\"text\":\"on stderr\"}\nconnecting to the daemon\n";
        std::fs::write(noisy.join("err"), err).expect("write err");
        let ticked = || grant("stay", &[], PANES);
        let (host, seen) = lab.host(cx, [("noisy", ticked()), ("quiet", ticked())]);

        open(&host, cx, 1);
        wait_until(cx, "stderr in the log", |cx| {
            log(&host, cx, "noisy").len() >= 2
        });
        wait_for_events(cx, &quiet, 1);
        settle(cx);
        let said = log(&host, cx, "noisy");
        assert_eq!(said.len(), 2, "{said:?}");
        assert!(said[0].contains("on stderr"), "{said:?}");
        assert_eq!(said[1], "connecting to the daemon");
        assert!(actions(&seen).is_empty(), "{:?}", actions(&seen));
        assert_eq!(notices(&seen), [""; 0]);
        // One plugin's log is its own (TM-plug-19).
        assert_eq!(log(&host, cx, "quiet"), [""; 0]);
    }

    /// AC9, flow 6: a plugin that ends with another status than 0 crashed:
    /// one notice naming it, it is stopped, nothing restarts it, and its
    /// events are dropped. The other plugins carry on. Disabling and
    /// enabling it makes its next event start it again.
    #[gpui::test]
    fn a_crash_is_one_notice_and_stops_only_that_plugin(cx: &mut TestAppContext) {
        let lab = Lab::new("crash");
        let crasher = lab.plugin("crasher", "crash", HEARS_PANES);
        let steady = lab.plugin("steady", "stay", HEARS_PANES);
        let both = || {
            [
                ("crasher", grant("crash", &[], PANES)),
                ("steady", grant("stay", &[], PANES)),
            ]
        };
        let (host, seen) = lab.host(cx, both());

        open(&host, cx, 1);
        wait_until(cx, "the crash", |cx| {
            state(&host, cx, "crasher") == Some(State::Stopped)
        });
        open(&host, cx, 2);
        close(&host, cx, 1);
        assert_eq!(panes(&wait_for_events(cx, &steady, 3)), [1, 2, 1]);
        settle(cx);
        let shown = notices(&seen);
        assert_eq!(shown.len(), 1, "{shown:?}");
        assert!(shown[0].contains("Name of crasher"), "{}", shown[0]);
        assert_eq!(state(&host, cx, "crasher"), Some(State::Stopped));
        assert_eq!(pids(&crasher).len(), 1, "it was restarted");
        assert_eq!(panes(&events(&crasher)), [1]);
        assert_eq!(state(&host, cx, "steady"), Some(State::Running));
        assert_eq!(pids(&steady).len(), 1);

        let disabled = PluginSettings {
            enabled: false,
            ..grant("crash", &[], PANES)
        };
        regrant(
            &host,
            cx,
            [("crasher", disabled), ("steady", grant("stay", &[], PANES))],
        );
        assert_eq!(state(&host, cx, "crasher"), Some(State::Disabled));
        regrant(&host, cx, both());
        assert_eq!(state(&host, cx, "crasher"), Some(State::Idle));
        open(&host, cx, 7);
        // What was dropped while it was stopped stays dropped.
        assert_eq!(panes(&wait_for_events(cx, &crasher, 2)), [1, 7]);
        assert_eq!(pids(&crasher).len(), 2);
        assert_eq!(panes(&wait_for_events(cx, &steady, 4)), [1, 2, 1, 7]);
        assert_eq!(
            pids(&steady).len(),
            1,
            "a reload restarted a running plugin"
        );
    }

    /// Flow 3: "A spawn that fails (missing program, no execute bit) shows
    /// a notice and marks the plugin stopped." TM-plug-15: a bare name is
    /// looked up on `PATH`, never in the plugin's folder, where a program
    /// of that name is waiting.
    #[gpui::test]
    fn a_program_that_cannot_be_started_is_one_notice_and_stops_the_plugin(
        cx: &mut TestAppContext,
    ) {
        let lab = Lab::new("spawn-fails");
        let manifest = |id: &str, program: &str| {
            format!("api: 1\nid: {id}\nname: Name of {id}\nrun: [{program}]\n{HEARS_PANES}")
        };
        lab.folder("missing", &manifest("missing", "./no-such-program"));
        let planted = lab.folder("planted", &manifest("planted", "tern-test-planted-program"));
        #[cfg(windows)]
        {
            let system = std::env::var("SystemRoot").expect("%SystemRoot%");
            let whoami = Path::new(&system).join("System32").join("whoami.exe");
            std::fs::copy(whoami, planted.join("tern-test-planted-program.exe"))
                .expect("plant a program");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let program = planted.join("tern-test-planted-program");
            std::fs::write(&program, "#!/bin/sh\necho ran > ran\n").expect("plant a program");
            let runnable = std::fs::Permissions::from_mode(0o755);
            std::fs::set_permissions(&program, runnable).expect("make it runnable");
        }
        let steady = lab.plugin("steady", "stay", HEARS_PANES);
        let confirmed = |program: &str| PluginSettings {
            run: vec![program.to_owned()],
            ..grant("stay", &[], PANES)
        };
        let (host, seen) = lab.host(
            cx,
            [
                ("missing", confirmed("./no-such-program")),
                ("planted", confirmed("tern-test-planted-program")),
                ("steady", grant("stay", &[], PANES)),
            ],
        );
        assert_eq!(state(&host, cx, "missing"), Some(State::Idle));
        assert_eq!(state(&host, cx, "planted"), Some(State::Idle));

        open(&host, cx, 1);
        open(&host, cx, 2);
        assert_eq!(panes(&wait_for_events(cx, &steady, 2)), [1, 2]);
        settle(cx);
        for id in ["missing", "planted"] {
            assert_eq!(state(&host, cx, id), Some(State::Stopped), "{id}");
            let named = format!("Name of {id}");
            let theirs = notices(&seen).iter().filter(|n| n.contains(&named)).count();
            assert_eq!(theirs, 1, "{id}: {:?}", notices(&seen));
        }
        assert_eq!(notices(&seen).len(), 2);
        assert!(!planted.join("ran").exists(), "the folder's program ran");
    }

    /// §Model "EOF on stdin means stop", flow 2: disabling closes a
    /// running plugin's stdin, and a plugin that honors EOF ends by
    /// itself, within the grace, with no notice.
    #[gpui::test]
    fn disabling_closes_stdin_and_a_plugin_that_honors_eof_exits(cx: &mut TestAppContext) {
        let lab = Lab::new("eof");
        let polite = lab.plugin("polite", "stay", HEARS_PANES);
        let (host, seen) = lab.host(cx, [("polite", grant("stay", &[], PANES))]);
        open(&host, cx, 1);
        wait_for_events(cx, &polite, 1);
        let pid = first_pid(cx, &polite);
        assert!(alive(&pid), "plugin {pid} runs before it is disabled");

        let disabled = PluginSettings {
            enabled: false,
            ..grant("stay", &[], PANES)
        };
        regrant(&host, cx, [("polite", disabled)]);
        // The test clock stands still: nothing but EOF ends it.
        wait_until(cx, "the plugin to see EOF", |_| polite.join("eof").exists());
        wait_gone(&pid, "the plugin");
        assert_eq!(state(&host, cx, "polite"), Some(State::Disabled));
        open(&host, cx, 2);
        settle(cx);
        assert_eq!(
            panes(&events(&polite)),
            [1],
            "a disabled plugin got an event"
        );
        assert_eq!(pids(&polite).len(), 1);
        assert_eq!(notices(&seen), [""; 0], "a stop Tern asked for is no crash");
    }

    /// §Model "EOF on stdin means stop", flow 2, OQ-035: a plugin that
    /// ignores EOF is killed once the 2 s grace is over, not before, and
    /// what it started goes with it.
    #[gpui::test]
    fn a_plugin_that_ignores_eof_is_killed_with_its_children_after_the_grace(
        cx: &mut TestAppContext,
    ) {
        let lab = Lab::new("grace");
        let deaf = lab.plugin("deaf", "child", HEARS_PANES);
        let (host, seen) = lab.host(cx, [("deaf", grant("child", &[], PANES))]);
        open(&host, cx, 1);
        let pid = first_pid(cx, &deaf);
        let child = wait_for_lines(cx, &deaf, "child-pid", 1).remove(0);
        assert!(alive(&pid) && alive(&child), "{pid} and {child} run");

        let disabled = PluginSettings {
            enabled: false,
            ..grant("child", &[], PANES)
        };
        regrant(&host, cx, [("deaf", disabled)]);
        cx.executor()
            .advance_clock(STOP_GRACE - Duration::from_millis(1));
        settle(cx);
        assert!(
            alive(&pid),
            "plugin {pid} was killed before the grace ended"
        );
        assert!(alive(&child), "its child {child} was killed early");

        cx.executor().advance_clock(Duration::from_millis(1));
        cx.run_until_parked();
        wait_gone(&pid, "the plugin");
        wait_gone(&child, "the plugin's child");
        settle(cx);
        assert_eq!(notices(&seen), [""; 0], "a stop Tern asked for is no crash");
        assert_eq!(state(&host, cx, "deaf"), Some(State::Disabled));
    }

    /// AC9, flow 7: quitting leaves no plugin process behind: not one
    /// that honors EOF, not one that ignores it, and not its child.
    #[gpui::test]
    fn quitting_leaves_no_plugin_process_behind(cx: &mut TestAppContext) {
        let lab = Lab::new("quit");
        let polite = lab.plugin("polite", "stay", HEARS_PANES);
        let deaf = lab.plugin("deaf", "hang", HEARS_PANES);
        let parent = lab.plugin("parent", "child", HEARS_PANES);
        let (host, _seen) = lab.host(
            cx,
            [
                ("polite", grant("stay", &[], PANES)),
                ("deaf", grant("hang", &[], PANES)),
                ("parent", grant("child", &[], PANES)),
            ],
        );
        open(&host, cx, 1);
        let mut running: Vec<String> = [&polite, &deaf, &parent]
            .into_iter()
            .map(|folder| first_pid(cx, folder))
            .collect();
        running.push(wait_for_lines(cx, &parent, "child-pid", 1).remove(0));
        wait_for_events(cx, &polite, 1);
        for pid in &running {
            assert!(alive(pid), "process {pid} runs before the quit");
        }

        cx.quit();
        for pid in &running {
            wait_gone(pid, "after the quit, process");
        }
        assert!(
            polite.join("eof").exists(),
            "the quit didn't close stdin first"
        );
    }

    /// Flow 7 and the module's promise: a host that goes away takes its
    /// plugins with it.
    #[gpui::test]
    fn dropping_the_host_ends_its_plugins(cx: &mut TestAppContext) {
        let lab = Lab::new("drop");
        let deaf = lab.plugin("deaf", "child", HEARS_PANES);
        let (host, _seen) = lab.host(cx, [("deaf", grant("child", &[], PANES))]);
        open(&host, cx, 1);
        let pid = first_pid(cx, &deaf);
        let child = wait_for_lines(cx, &deaf, "child-pid", 1).remove(0);
        assert!(alive(&pid) && alive(&child), "{pid} and {child} run");

        drop(host);
        cx.update(|_| {});
        cx.run_until_parked();
        wait_gone(&pid, "the plugin");
        wait_gone(&child, "the plugin's child");
    }

    /// §Model Events, TM-plug-16: "Panes are opaque IDs unless `pane_info`
    /// is granted", which takes the manifest declaring it and the user
    /// ticking it.
    #[gpui::test]
    fn pane_details_reach_only_a_plugin_that_holds_pane_info(cx: &mut TestAppContext) {
        let lab = Lab::new("pane-info");
        let declares = format!("{HEARS_PANES}rights: [pane_info]\n");
        let holds = lab.plugin("holds", "stay", &declares);
        let unticked = lab.plugin("unticked", "stay", &declares);
        let undeclared = lab.plugin("undeclared", "stay", HEARS_PANES);
        let (host, _seen) = lab.host(
            cx,
            [
                ("holds", grant("stay", &[Right::PaneInfo], PANES)),
                ("unticked", grant("stay", &[Right::TerminalRead], PANES)),
                ("undeclared", grant("stay", &[Right::PaneInfo], PANES)),
            ],
        );

        open(&host, cx, 42);
        close(&host, cx, 42);
        wait_for_events(cx, &holds, 2);
        let got = lines(&holds, "events.log");
        for detail in DETAILS {
            assert!(got[0].contains(detail), "no {detail} in {}", got[0]);
        }
        for folder in [&unticked, &undeclared] {
            let got = wait_for_events(cx, folder, 2);
            assert_eq!(names(&got), ["pane_opened", "pane_closed"]);
            assert_eq!(panes(&got), [42, 42]);
            let text = lines(folder, "events.log").join("\n");
            for detail in DETAILS {
                assert!(
                    !text.contains(detail),
                    "{detail} reached {}",
                    folder.display()
                );
            }
        }
    }

    /// AC5, §Model: "an event that isn't ticked is never sent", and
    /// neither is one the manifest doesn't list. The event that is in
    /// force still comes.
    #[gpui::test]
    fn an_event_that_is_not_declared_and_ticked_is_never_sent(cx: &mut TestAppContext) {
        let lab = Lab::new("unticked-event");
        let unticked = lab.plugin("unticked", "stay", HEARS_PANES);
        let undeclared = lab.plugin("undeclared", "stay", "events: [pane_closed]\n");
        let closes = &[Subscription::PaneClosed];
        let (host, _seen) = lab.host(
            cx,
            [
                ("unticked", grant("stay", &[], closes)),
                ("undeclared", grant("stay", &[], PANES)),
            ],
        );

        open(&host, cx, 1);
        open(&host, cx, 2);
        close(&host, cx, 1);
        for folder in [&unticked, &undeclared] {
            let got = wait_for_events(cx, folder, 1);
            assert_eq!(names(&got), ["pane_closed"]);
        }
        settle(cx);
        for folder in [&unticked, &undeclared] {
            assert_eq!(names(&events(folder)), ["pane_closed"]);
        }
    }

    /// §Bounds, TM-plug-10: "Events wait in a queue of 256 per plugin; one
    /// that doesn't fit … is dropped with a line in the plugin's log." The
    /// plugin isn't killed for being slow, the events that fit all arrive
    /// in order once it sends `ready`, and another plugin isn't held up.
    #[gpui::test]
    fn events_wait_in_a_queue_of_256_and_one_more_is_dropped_with_a_log_line(
        cx: &mut TestAppContext,
    ) {
        let lab = Lab::new("queue");
        let slow = lab.plugin("slow", "stay", "events: [pane_opened]\n");
        let quick = lab.plugin("quick", "stay", "events: [pane_closed]\n");
        std::fs::write(slow.join("gate"), "").expect("write gate");
        let (host, seen) = lab.host(
            cx,
            [
                ("slow", grant("stay", &[], &[Subscription::PaneOpened])),
                ("quick", grant("stay", &[], &[Subscription::PaneClosed])),
            ],
        );

        // The plugin holds pane 0's event and doesn't send `ready`.
        open(&host, cx, 0);
        wait_for_events(cx, &slow, 1);
        for pane in 1..=256 {
            open(&host, cx, pane);
        }
        let before = log(&host, cx, "slow");
        assert_eq!(before, [""; 0], "an event that fits was dropped");
        open(&host, cx, 257);
        let after = log(&host, cx, "slow");
        assert_eq!(after.len(), 1, "{after:?}");
        open(&host, cx, 258);
        assert_eq!(log(&host, cx, "slow").len(), 2);

        close(&host, cx, 1);
        assert_eq!(names(&wait_for_events(cx, &quick, 1)), ["pane_closed"]);
        assert_eq!(state(&host, cx, "slow"), Some(State::Running));
        assert_eq!(panes(&events(&slow)), [0]);

        std::fs::remove_file(slow.join("gate")).expect("remove gate");
        std::fs::write(slow.join("go"), "").expect("write go");
        let got = wait_for_events(cx, &slow, 257);
        settle(cx);
        let expected: Vec<u64> = (0..=256).collect();
        assert_eq!(panes(&got), expected);
        assert_eq!(panes(&events(&slow)), expected, "a dropped event arrived");
        assert_eq!(pids(&slow).len(), 1);
        assert_eq!(notices(&seen), [""; 0], "a slow plugin is no notice");
    }

    /// A manifest's panel `containers`.
    const ONE_PANEL: &str = "panels: [{ id: containers, title: Containers }]\n";

    #[gpui::test]
    fn a_panel_target_requires_opt_in_and_current_pane_info(cx: &mut TestAppContext) {
        let lab = Lab::new("panel-target-rights");
        let ordinary = format!("{ONE_PANEL}rights: [pane_info]\n");
        let plain = lab.plugin("ordinary", "stay", &ordinary);
        let follows = lab.plugin("follows", "stay", &format!("{ordinary}follow_pane: true\n"));
        let ticked = || grant("stay", &[Right::PaneInfo], &[]);
        let (host, _seen) = lab.host(cx, [("ordinary", ticked()), ("follows", ticked())]);
        let target = || {
            Some(PanelTarget::Ssh {
                host: "ada@work".into(),
                args: vec!["-l".into(), "ada".into(), "work".into()],
            })
        };
        host.update(cx, |host, cx| {
            for plugin in ["ordinary", "follows"] {
                host.panel_opened(plugin, "containers", cx);
                host.panel_target(plugin, "containers", target(), 1, cx);
                host.panel_action(plugin, "containers", "refresh", cx);
            }
        });
        let ordinary = wait_for_events(cx, &plain, 2);
        assert_eq!(names(&ordinary), ["panel_opened", "panel_action"]);
        let opted_in = wait_for_events(cx, &follows, 3);
        assert_eq!(
            names(&opted_in),
            ["panel_opened", "panel_target", "panel_action"]
        );
        assert_eq!(
            opted_in[1]["target"],
            serde_json::json!({
                "kind": "ssh", "host": "ada@work", "args": ["-l", "ada", "work"]
            })
        );

        regrant(
            &host,
            cx,
            [("ordinary", ticked()), ("follows", grant("stay", &[], &[]))],
        );
        host.update(cx, |host, cx| {
            host.panel_target("follows", "containers", target(), 2, cx)
        });
        let after = wait_for_events(cx, &follows, 4);
        assert_eq!(after[3]["event"], "panel_target");
        assert_eq!(after[3].get("target"), Some(&Value::Null));
    }

    /// What the host lists of plugin `id`'s panels.
    fn listed(host: &Entity<Host>, cx: &mut TestAppContext, id: &str) -> Vec<ListedPanel> {
        let all = host.read_with(cx, |host, _| host.panels());
        all.into_iter().filter(|panel| panel.plugin == id).collect()
    }

    /// Counts how often the host says its list of panels changed.
    fn panel_changes(host: &Entity<Host>, cx: &mut TestAppContext) -> Rc<std::cell::Cell<usize>> {
        let changes = Rc::new(std::cell::Cell::new(0));
        cx.update(|cx| {
            let changes = Rc::clone(&changes);
            cx.subscribe(host, move |_, event: &HostEvent, _| {
                if matches!(event, HostEvent::PanelsChanged) {
                    changes.set(changes.get() + 1);
                }
            })
            .detach();
        });
        changes
    }

    fn open_panel(panel: &str) -> Action {
        Action::OpenPanel {
            panel: panel.into(),
        }
    }

    /// Spec 0018, flow 5, Order and Header: the sidebar lists the panels
    /// of "an enabled, usable plugin", "each plugin's in manifest order",
    /// under the name of "the Host's record of the plugin" (TM-plug-01),
    /// with the rights in force ("the granted ones that the manifest still
    /// declares", spec 0016). A plugin that is disabled, not in the config
    /// or unusable lists none, and listing starts no process. They come
    /// and go as the user enables and disables, and the host says so.
    #[gpui::test]
    fn the_host_lists_the_panels_of_enabled_usable_plugins_in_manifest_order(
        cx: &mut TestAppContext,
    ) {
        let lab = Lab::new("panels-listed");
        let panels = concat!(
            "panels:\n",
            "  - { id: second, title: Logs, icon: scroll-text }\n",
            "  - { id: first, title: Containers }\n",
        );
        let declares = format!("rights: [terminal_write, open_tab]\n{panels}");
        let docker = lab.plugin("docker", "stay", &declares);
        let off = lab.plugin("off", "stay", panels);
        lab.plugin("unnamed", "stay", panels);
        lab.plugin("plain", "stay", "");
        let argv = serde_json::to_string(&run("stay")).expect("an argv is JSON");
        lab.folder(
            "future",
            &format!("api: 2\nid: future\nname: Future\nrun: {argv}\n{panels}"),
        );
        // Ticked: one right the manifest declares, one it doesn't.
        let ticked = [Right::TerminalWrite, Right::TerminalRead];
        let disabled = || PluginSettings {
            enabled: false,
            ..grant("stay", &[], &[])
        };
        let (host, seen) = lab.host(
            cx,
            [
                ("docker", grant("stay", &ticked, &[])),
                ("off", disabled()),
                ("plain", grant("stay", &[], &[])),
                ("future", grant("stay", &[], &[])),
            ],
        );

        let panel =
            |plugin: &str, panel: &str, title: &str, icon: Option<&str>, rights: &[Right]| {
                ListedPanel {
                    plugin: plugin.into(),
                    name: format!("Name of {plugin}"),
                    panel: panel.into(),
                    title: title.into(),
                    icon: icon.map(|name| PanelIcon::Named(name.to_owned())),
                    stopped: false,
                    rights: rights.to_vec(),
                }
            };
        let write = [Right::TerminalWrite];
        let of_docker = [
            panel("docker", "second", "Logs", Some("scroll-text"), &write),
            panel("docker", "first", "Containers", None, &write),
        ];
        let all = host.read_with(cx, |host, _| host.panels());
        assert_eq!(all, of_docker, "only the enabled, usable plugin's");

        let changes = panel_changes(&host, cx);
        regrant(
            &host,
            cx,
            [
                ("docker", disabled()),
                ("off", grant("stay", &[], &[])),
                ("plain", grant("stay", &[], &[])),
                ("future", grant("stay", &[], &[])),
            ],
        );
        assert!(changes.get() >= 1, "the workspace wasn't told");
        let all = host.read_with(cx, |host, _| host.panels());
        let of_off = [
            panel("off", "second", "Logs", Some("scroll-text"), &[]),
            panel("off", "first", "Containers", None, &[]),
        ];
        assert_eq!(all, of_off, "docker was disabled, off enabled");

        settle(cx);
        for folder in [&docker, &off] {
            assert_eq!(pids(folder), [""; 0], "listing a panel started its plugin");
        }
        assert_eq!(notices(&seen), [""; 0]);
    }

    /// Spec 0018, flow 6 [load-bearing] and AC10; spec 0016, Actions:
    /// `open_panel` is "carried out once per act of the user's on the
    /// plugin, else dropped with a log line". A panel coming on screen is
    /// no act; a click in a panel or its input field submitted is one,
    /// and lets exactly one `open_panel` through.
    #[gpui::test]
    fn open_panel_is_carried_out_once_per_act_of_the_users(cx: &mut TestAppContext) {
        let lab = Lab::new("open-panel");
        let unasked = lab.plugin("unasked", "stay", ONE_PANEL);
        let clicked = lab.plugin("clicked", "stay", ONE_PANEL);
        let typed = lab.plugin("typed", "stay", ONE_PANEL);
        let ask = "{\"action\":\"open_panel\",\"panel\":\"containers\"}\n";
        std::fs::write(unasked.join("say"), ask).expect("write say");
        std::fs::write(clicked.join("say"), format!("{ask}{ask}")).expect("write say");
        std::fs::write(typed.join("say"), ask).expect("write say");
        let enabled = || grant("stay", &[], &[]);
        let (host, seen) = lab.host(
            cx,
            [
                ("unasked", enabled()),
                ("clicked", enabled()),
                ("typed", enabled()),
            ],
        );

        // Its panel is shown, which starts it, and it asks at once.
        host.update(cx, |host, cx| {
            host.panel_opened("unasked", "containers", cx);
        });
        wait_until(cx, "the unasked open_panel to be dropped", |cx| {
            !log(&host, cx, "unasked").is_empty()
        });
        host.update(cx, |host, cx| {
            host.panel_action("clicked", "containers", "refresh", cx);
            host.panel_input("typed", "containers", "nginx", cx);
        });
        wait_until(cx, "the second open_panel to be dropped", |cx| {
            !log(&host, cx, "clicked").is_empty()
        });
        wait_until(cx, "the open_panel after an input", |_| {
            actions(&seen).iter().any(|(plugin, _)| plugin == "typed")
        });
        settle(cx);

        let mut shown = actions(&seen);
        shown.sort_by(|a, b| a.0.cmp(&b.0));
        let expected = [
            ("clicked".to_owned(), open_panel("containers")),
            ("typed".to_owned(), open_panel("containers")),
        ];
        assert_eq!(shown, expected, "one per act, none without");
        for (id, dropped) in [("unasked", 1), ("clicked", 1), ("typed", 0)] {
            let log = log(&host, cx, id);
            assert_eq!(log.len(), dropped, "{id}: {log:?}");
            assert!(
                log.iter().all(|line| line.contains("open_panel")),
                "{log:?}"
            );
        }
        assert_eq!(notices(&seen), [""; 0], "a dropped open_panel is no notice");
    }

    /// Spec 0016, Events; spec 0018, Module surface: what the user does
    /// in a panel reaches its plugin as `panel_opened`, `panel_action`
    /// (with the `id` of the row or button), `panel_input` (with the
    /// text) and `panel_closed`, each naming the panel. A disabled
    /// plugin's panel tells it nothing, so nothing starts it.
    #[gpui::test]
    fn what_the_user_does_in_a_panel_reaches_its_plugin(cx: &mut TestAppContext) {
        let lab = Lab::new("panel-events");
        let docker = lab.plugin("docker", "stay", ONE_PANEL);
        let off = lab.plugin("off", "stay", ONE_PANEL);
        let disabled = PluginSettings {
            enabled: false,
            ..grant("stay", &[], &[])
        };
        let (host, seen) = lab.host(cx, [("docker", grant("stay", &[], &[])), ("off", disabled)]);
        let typed = "nginx \"quoted\" \\ é";

        for plugin in ["docker", "off"] {
            host.update(cx, |host, cx| {
                host.panel_opened(plugin, "containers", cx);
                host.panel_action(plugin, "containers", "web.restart", cx);
                host.panel_input(plugin, "containers", typed, cx);
                host.panel_closed(plugin, "containers", cx);
            });
        }
        let got = wait_for_events(cx, &docker, 4);
        assert_eq!(
            names(&got),
            [
                "panel_opened",
                "panel_action",
                "panel_input",
                "panel_closed"
            ]
        );
        for event in &got {
            assert_eq!(event["panel"], "containers", "{event}");
            assert_eq!(event["api"], 1, "{event}");
        }
        assert_eq!(got[1]["id"], "web.restart");
        assert_eq!(got[2]["text"], typed);

        // Restart is a stopped plugin's: on a running one it sends nothing.
        host.update(cx, |host, cx| host.restart("docker", "containers", cx));
        settle(cx);
        assert_eq!(events(&docker).len(), 4, "{:?}", names(&events(&docker)));
        assert_eq!(pids(&docker).len(), 1, "one process took all four");
        assert_eq!(pids(&off), [""; 0], "a disabled plugin was started");
        assert_eq!(notices(&seen), [""; 0]);
    }

    /// Spec 0016, flow 6 and AC9; spec 0018, Body and AC9: a crashed
    /// plugin's panels "stay listed in place", as stopped, and its events
    /// are dropped "until Restart (which sends that panel's
    /// `panel_opened` again)", which starts it again.
    #[gpui::test]
    fn a_crashed_plugins_panels_stay_listed_as_stopped_until_restart(cx: &mut TestAppContext) {
        let lab = Lab::new("panel-restart");
        let panels = concat!(
            "panels:\n",
            "  - { id: containers, title: Containers }\n",
            "  - { id: logs, title: Logs }\n",
        );
        let crasher = lab.plugin("crasher", "crash", panels);
        let (host, seen) = lab.host(cx, [("crasher", grant("crash", &[], &[]))]);
        let changes = panel_changes(&host, cx);
        let ids = |listed: &[ListedPanel]| -> Vec<String> {
            listed.iter().map(|panel| panel.panel.clone()).collect()
        };
        let before = listed(&host, cx, "crasher");
        assert_eq!(ids(&before), ["containers", "logs"]);
        assert!(before.iter().all(|panel| !panel.stopped), "{before:?}");

        host.update(cx, |host, cx| {
            host.panel_opened("crasher", "containers", cx);
        });
        wait_until(cx, "the crash", |cx| {
            state(&host, cx, "crasher") == Some(State::Stopped)
        });
        let stopped = listed(&host, cx, "crasher");
        assert_eq!(ids(&stopped), ["containers", "logs"], "a panel left");
        assert!(stopped.iter().all(|panel| panel.stopped), "{stopped:?}");
        assert_eq!(stopped[0].name, "Name of crasher");
        assert!(changes.get() >= 1, "the workspace wasn't told of the crash");

        // A stopped plugin's events are dropped: nothing restarts it.
        host.update(cx, |host, cx| {
            host.panel_action("crasher", "containers", "refresh", cx);
            host.panel_closed("crasher", "containers", cx);
        });
        settle(cx);
        assert_eq!(pids(&crasher).len(), 1, "it was restarted by an event");

        let told = changes.get();
        host.update(cx, |host, cx| host.restart("crasher", "logs", cx));
        let restarted = host.read_with(cx, |host, _| host.panels());
        assert!(
            restarted.iter().all(|panel| !panel.stopped),
            "{restarted:?}"
        );
        assert!(changes.get() > told, "the workspace wasn't told of Restart");
        let got = wait_for_events(cx, &crasher, 2);
        assert_eq!(names(&got), ["panel_opened", "panel_opened"]);
        assert_eq!(got[0]["panel"], "containers");
        assert_eq!(got[1]["panel"], "logs", "Restart sends that panel's");
        assert_eq!(pids(&crasher).len(), 2, "Restart didn't start it");

        // It crashes on that event too: stopped again, one notice each.
        wait_until(cx, "the second crash", |cx| {
            state(&host, cx, "crasher") == Some(State::Stopped)
        });
        settle(cx);
        assert_eq!(notices(&seen).len(), 2, "{:?}", notices(&seen));
        assert_eq!(ids(&listed(&host, cx, "crasher")), ["containers", "logs"]);
    }

    /// What the Plugins tab lists of plugin `id`.
    fn tab_entry(host: &Entity<Host>, cx: &mut TestAppContext, id: &str) -> ListedPlugin {
        cx.run_until_parked();
        let all = host.read_with(cx, |host, _| host.plugins());
        all.into_iter()
            .find(|plugin| plugin.id == id)
            .unwrap_or_else(|| panic!("{id} isn't listed"))
    }

    fn field(key: &str, label: &str, kind: FieldKind) -> manifest::Field {
        manifest::Field {
            key: key.into(),
            label: label.into(),
            kind,
        }
    }

    /// AC1, flow 2, §Model "Disabled until enabled": the Plugins tab lists
    /// every found plugin by folder name with what enabling it would
    /// confirm (command line, folder) and what the user may tick (rights,
    /// events) or type (settings), all from the manifest. An unusable one
    /// is listed with its reason. Listing starts nothing.
    #[gpui::test]
    fn the_tab_lists_every_found_plugin_with_its_manifest(cx: &mut TestAppContext) {
        let lab = Lab::new("tab-list");
        let declares = concat!(
            "version: 0.1.0\n",
            "rights: [terminal_write, pane_info]\n",
            "events: [pane_opened, start]\n",
            "settings:\n",
            "  - { key: socket, label: Docker socket, type: text }\n",
            "  - { key: mode, label: Mode, type: choice, choices: [fast, slow] }\n",
            "  - { key: debug, label: Debug, type: bool }\n",
            "  - { key: port, label: Port, type: number }\n",
        );
        let docker = lab.plugin("docker", "stay", declares);
        let argv = serde_json::to_string(&run("stay")).expect("an argv is JSON");
        let future = lab.folder(
            "future",
            &format!("api: 2\nid: future\nname: Future\nrun: {argv}\n"),
        );
        lab.plugin("alpha", "stay", "");
        let (host, seen) = lab.host(cx, []);

        let all = host.read_with(cx, |host, _| host.plugins());
        let ids: Vec<&str> = all.iter().map(|plugin| plugin.id.as_str()).collect();
        assert_eq!(ids, ["alpha", "docker", "future"]);

        let expected = ListedPlugin {
            id: "docker".into(),
            folder: docker.clone(),
            state: State::Disabled,
            name: "Name of docker".into(),
            version: "0.1.0".into(),
            run: run("stay"),
            rights: vec![Right::TerminalWrite, Right::PaneInfo],
            events: vec![Subscription::PaneOpened, Subscription::Start],
            fields: vec![
                field("socket", "Docker socket", FieldKind::Text),
                field(
                    "mode",
                    "Mode",
                    FieldKind::Choice(vec!["fast".into(), "slow".into()]),
                ),
                field("debug", "Debug", FieldKind::Bool),
                field("port", "Port", FieldKind::Number),
            ],
            run_changed: false,
            waiting: None,
        };
        assert_eq!(tab_entry(&host, cx, "docker"), expected);

        let unusable = tab_entry(&host, cx, "future");
        assert!(
            matches!(&unusable.state, State::Unusable(why) if !why.is_empty()),
            "{:?}",
            unusable.state
        );
        assert_eq!(
            unusable.name, "future",
            "an unusable one goes by its folder"
        );
        assert_eq!(unusable.folder, future);
        assert!(unusable.run.is_empty() && unusable.fields.is_empty());

        settle(cx);
        assert_eq!(pids(&docker), [""; 0], "listing started a plugin");
        assert_eq!(notices(&seen), [""; 0]);
    }

    /// TM-plug-12, §Model: a plugin enabled for a command line its
    /// manifest no longer has is listed as needing the confirmation again,
    /// and isn't started; one enabled for the manifest's own, or a
    /// disabled one, isn't flagged.
    #[gpui::test]
    fn the_tab_flags_an_enabled_plugin_whose_command_line_changed(cx: &mut TestAppContext) {
        let lab = Lab::new("tab-run-changed");
        let changed = lab.plugin("changed", "stay", "events: [start]\n");
        let same = lab.plugin("same", "stay", "events: [start]\n");
        lab.plugin("off", "stay", "events: [start]\n");
        let start = || grant("stay", &[], &[Subscription::Start]);
        let (host, _) = lab.host(
            cx,
            [
                (
                    "changed",
                    PluginSettings {
                        run: run("once"),
                        ..start()
                    },
                ),
                ("same", start()),
                (
                    "off",
                    PluginSettings {
                        enabled: false,
                        run: run("once"),
                        ..start()
                    },
                ),
            ],
        );

        wait_for_events(cx, &same, 1);
        settle(cx);
        let flagged = tab_entry(&host, cx, "changed");
        assert!(flagged.run_changed);
        assert_eq!(flagged.run, run("stay"), "the tab shows the manifest's");
        assert_eq!(pids(&changed), [""; 0]);
        assert!(!tab_entry(&host, cx, "same").run_changed);
        assert!(!tab_entry(&host, cx, "off").run_changed);

        // The confirmation again writes the manifest's command line.
        regrant(&host, cx, [("changed", start()), ("same", start())]);
        assert!(!tab_entry(&host, cx, "changed").run_changed);
        assert_eq!(names(&wait_for_events(cx, &changed, 1)), ["start"]);
    }

    /// Flow 8: `set_settings` fields are drawn under the manifest's and a
    /// later one replaces them. One naming a key the manifest has, or one
    /// that isn't valid, is dropped whole with a log line, and the fields
    /// stay as they were. Neither reaches the workspace.
    #[gpui::test]
    fn set_settings_fields_follow_the_manifests_and_a_clash_is_dropped(cx: &mut TestAppContext) {
        let lab = Lab::new("tab-set-settings");
        let declares =
            format!("{HEARS_PANES}settings: [{{ key: socket, label: Socket, type: text }}]\n");
        let first = r#"{"action":"set_settings","fields":[{"key":"context","label":"Context","type":"text"}]}"#;
        let second = concat!(
            r#"{"action":"set_settings","fields":["#,
            r#"{"key":"host","label":"Host","type":"text"},"#,
            r#"{"key":"tls","label":"TLS","type":"bool"},"#,
            r#"{"key":"level","label":"Level","type":"choice","choices":["low","high"]}]}"#,
        );
        let clash = r#"{"action":"set_settings","fields":[{"key":"socket","label":"Socket again","type":"number"}]}"#;
        let invalid = r#"{"action":"set_settings","fields":[{"key":"Not An Id","label":"Bad","type":"text"}]}"#;

        let replaced = lab.plugin("replaced", "stay", &declares);
        let says = [first, second, clash, invalid].join("\n") + "\n";
        std::fs::write(replaced.join("say"), says).expect("write say");
        let ticked = || grant("stay", &[], PANES);
        let (host, seen) = lab.host(cx, [("replaced", ticked())]);

        open(&host, cx, 1);
        wait_until(cx, "two dropped `set_settings`", |cx| {
            log(&host, cx, "replaced").len() >= 2
        });
        wait_for_events(cx, &replaced, 1);
        settle(cx);
        let expected = [
            field("socket", "Socket", FieldKind::Text),
            field("host", "Host", FieldKind::Text),
            field("tls", "TLS", FieldKind::Bool),
            field(
                "level",
                "Level",
                FieldKind::Choice(vec!["low".into(), "high".into()]),
            ),
        ];
        assert_eq!(tab_entry(&host, cx, "replaced").fields, expected);
        let said = log(&host, cx, "replaced");
        assert_eq!(said.len(), 2, "{said:?}");
        assert!(said[0].contains("set_settings"), "{said:?}");
        assert!(actions(&seen).is_empty(), "{:?}", actions(&seen));
        assert_eq!(notices(&seen), [""; 0]);
    }

    /// Flow 6: Restart on the Plugins tab gives a crashed plugin its events
    /// again and sends `start` to one that hears it; a running one is
    /// ended first and started anew. A disabled plugin isn't started by
    /// it.
    #[gpui::test]
    fn restart_on_the_tab_starts_a_stopped_or_running_plugin_anew(cx: &mut TestAppContext) {
        let lab = Lab::new("tab-restart");
        let crasher = lab.plugin("crasher", "crash", HEARS_PANES);
        let stayer = lab.plugin("stayer", "stay", "events: [start]\n");
        let off = lab.plugin("off", "stay", "events: [start]\n");
        let start = || grant("stay", &[], &[Subscription::Start]);
        let (host, seen) = lab.host(
            cx,
            [
                ("crasher", grant("crash", &[], PANES)),
                ("stayer", start()),
                (
                    "off",
                    PluginSettings {
                        enabled: false,
                        ..start()
                    },
                ),
            ],
        );

        open(&host, cx, 1);
        wait_until(cx, "the crash", |cx| {
            state(&host, cx, "crasher") == Some(State::Stopped)
        });
        let old = first_pid(cx, &stayer);
        assert_eq!(names(&wait_for_events(cx, &stayer, 1)), ["start"]);

        host.update(cx, |host, cx| {
            host.restart_plugin("crasher", cx);
            host.restart_plugin("stayer", cx);
            host.restart_plugin("off", cx);
        });
        assert_eq!(state(&host, cx, "crasher"), Some(State::Idle));
        open(&host, cx, 2);
        assert_eq!(panes(&wait_for_events(cx, &crasher, 2)), [1, 2]);
        assert_eq!(pids(&crasher).len(), 2);

        wait_gone(&old, "the restarted plugin");
        assert_eq!(names(&wait_for_events(cx, &stayer, 2)), ["start", "start"]);
        assert_eq!(pids(&stayer).len(), 2);

        settle(cx);
        assert_eq!(pids(&off), [""; 0], "Restart started a disabled plugin");
        assert_eq!(state(&host, cx, "off"), Some(State::Disabled));
        // The second crash is a notice of its own.
        assert_eq!(notices(&seen).len(), 2, "{:?}", notices(&seen));
    }

    /// Spec 0016, Commands and AC3: an enabled plugin's manifest commands
    /// are listed for the palette under `<name>: <title>`, a disabled
    /// one's are not; running one sends exactly one `command` event. A
    /// missing plugin or command, a disabled plugin and a stopped one say
    /// why instead, and start nothing (flow 6).
    #[gpui::test]
    fn a_plugin_command_runs_only_on_an_enabled_running_plugin(cx: &mut TestAppContext) {
        let lab = Lab::new("commands");
        let commands = "commands: [{ id: show, title: Show }, { id: hide, title: Hide }]\n";
        let docker = lab.plugin("docker", "stay", commands);
        let off = lab.plugin("off", "stay", commands);
        let crasher = lab.plugin("crasher", "crash", &format!("{commands}{HEARS_PANES}"));
        let disabled = PluginSettings {
            enabled: false,
            ..grant("stay", &[], &[])
        };
        let (host, seen) = lab.host(
            cx,
            [
                ("docker", grant("stay", &[], &[])),
                ("off", disabled),
                ("crasher", grant("crash", &[], PANES)),
            ],
        );
        let listed = host.read_with(cx, |host, _| host.commands());
        let listed: Vec<(&str, &str, &str)> = listed
            .iter()
            .map(|c| (c.plugin.as_str(), c.command.as_str(), c.title.as_str()))
            .collect();
        for (plugin, command, title) in [
            ("docker", "show", "Name of docker: Show"),
            ("docker", "hide", "Name of docker: Hide"),
        ] {
            assert!(
                listed.contains(&(plugin, command, title)),
                "{listed:?} lacks {title}"
            );
        }
        assert!(
            !listed.iter().any(|(plugin, ..)| *plugin == "off"),
            "{listed:?}"
        );

        let ran = |cx: &mut TestAppContext, plugin: &str, command: &str| {
            host.update(cx, |host, cx| host.run_command(plugin, command, cx))
        };
        assert_eq!(ran(cx, "docker", "show"), Ok(()));
        let got = wait_for_events(cx, &docker, 1);
        assert_eq!(names(&got), ["command"]);
        assert_eq!(got[0]["command"], "show");

        open(&host, cx, 1);
        wait_until(cx, "the crash", |cx| {
            state(&host, cx, "crasher") == Some(State::Stopped)
        });
        let refused = [
            ("nobody", "show", "no plugin"),
            ("docker", "nothing", "no command"),
            ("off", "show", "isn't enabled"),
            ("crasher", "show", "stopped"),
        ];
        for (plugin, command, why) in refused {
            let said = ran(cx, plugin, command).expect_err(plugin);
            assert!(said.contains(why), "{plugin}.{command}: {said}");
        }
        settle(cx);
        assert_eq!(events(&docker).len(), 1, "a missing command reached it");
        assert_eq!(pids(&off), [""; 0], "a disabled plugin started");
        assert_eq!(pids(&crasher).len(), 1, "a stopped plugin started again");
        assert_eq!(notices(&seen).len(), 1, "{:?}", notices(&seen));
    }

    /// Actions, `notify`: a notice naming the plugin, "one at a time per
    /// plugin": one more while the first is up is dropped with a log line,
    /// and another plugin's still shows.
    #[gpui::test]
    fn a_plugin_has_one_notice_up_at_a_time(cx: &mut TestAppContext) {
        let lab = Lab::new("notify");
        lab.plugin("chatty", "stay", "");
        lab.plugin("quiet", "stay", "");
        let enabled = || grant("stay", &[], &[]);
        let (host, seen) = lab.host(cx, [("chatty", enabled()), ("quiet", enabled())]);
        let notify = |cx: &mut TestAppContext, plugin: &str, text: &str| {
            host.update(cx, |host, cx| host.notify(plugin, text, cx));
        };
        notify(cx, "chatty", "built");
        notify(cx, "chatty", "built again");
        notify(cx, "quiet", "done");
        cx.run_until_parked();
        assert_eq!(
            notices(&seen),
            ["Name of chatty: built", "Name of quiet: done"]
        );
        let said = log(&host, cx, "chatty");
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].contains("notify"), "{said:?}");
        assert_eq!(log(&host, cx, "quiet"), [""; 0]);
    }

    /// Two shapes-only icons, as spec 0018 accepts them.
    const WHALE: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M2 14h20c0 4-3 6-8 6H9c-4 0-7-2-7-6z"/></svg>"#;
    const FISH: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><circle cx="12" cy="12" r="5"/></svg>"#;

    /// Replaces the manifest in `folder`, as swapping the folder for
    /// another copy of the plugin does. Only `plugin.yaml` is written: the
    /// program is the same, and on Windows a running one's folder can't
    /// be replaced whole.
    fn swap(folder: &Path, name: &str, mode: &str, declares: &str) {
        let id = folder.file_name().and_then(|name| name.to_str());
        let id = id.expect("a plugin's folder has a name");
        let run = serde_json::to_string(&run(mode)).expect("an argv is JSON");
        let manifest = format!("api: 1\nid: {id}\nname: {name}\nrun: {run}\n{declares}");
        std::fs::write(folder.join("plugin.yaml"), manifest).expect("write plugin.yaml");
    }

    /// Has the host look at the folders again (flow 1, Looking again) and
    /// waits until it took in what it found: a folder that is new with
    /// this look, which no test's config names, is listed.
    fn look_again(lab: &Lab, host: &Entity<Host>, cx: &mut TestAppContext) {
        let looks = std::fs::read_dir(lab.root())
            .expect("read the plugins folder")
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().starts_with("looked-"))
            .count();
        let id = format!("looked-{looks}");
        lab.plugin(&id, "stay", "");
        host.update(cx, |host, cx| host.discover(cx));
        wait_until(cx, "the folders to be looked at again", |cx| {
            host.read_with(cx, |host, _| host.state(&id).is_some())
        });
    }

    /// What the tab lists of the test's own plugins, without the folders
    /// [`look_again`] adds.
    fn tab_entries(host: &Entity<Host>, cx: &mut TestAppContext) -> Vec<ListedPlugin> {
        cx.run_until_parked();
        let all = host.read_with(cx, |host, _| host.plugins());
        all.into_iter()
            .filter(|plugin| !plugin.id.starts_with("looked-"))
            .collect()
    }

    /// Removes a plugin's folder. On Windows a process that just exited
    /// may hold it for a moment longer.
    fn remove(folder: &Path) {
        let deadline = Instant::now() + LIMIT;
        while let Err(error) = std::fs::remove_dir_all(folder) {
            assert!(
                Instant::now() < deadline,
                "{} can't be removed: {error}",
                folder.display()
            );
            std::thread::sleep(STEP);
        }
    }

    /// Flow 1, Looking again, "unchanged: nothing happens. Its process,
    /// panels and log stay as they are; looking again never restarts a
    /// plugin by itself": after further looks at folders nobody touched, a
    /// running plugin is the same process and gets the events that were
    /// waiting for it, in order and without another `start`; a crashed
    /// one stays stopped; an idle and a disabled one still never ran.
    #[gpui::test]
    fn looking_again_at_unchanged_folders_leaves_every_plugin_as_it_is(cx: &mut TestAppContext) {
        let lab = Lab::new("look-unchanged");
        let stays = lab.plugin(
            "stays",
            "stay",
            "version: \"1.0\"\nevents: [start, pane_opened]\n\
             panels: [{ id: main, title: Main, icon: whale.svg }]\n",
        );
        std::fs::write(stays.join("whale.svg"), WHALE).expect("write whale.svg");
        std::fs::write(stays.join("err"), "warming up\n").expect("write err");
        std::fs::write(stays.join("gate"), "").expect("write gate");
        let crashed = lab.plugin("crashed", "crash", "events: [start]\n");
        let idle = lab.plugin(
            "idle",
            "stay",
            "events: [pane_closed]\npanels: [{ id: main, title: Main }]\n",
        );
        let off = lab.plugin("off", "stay", "events: [start]\n");
        let start = [Subscription::Start];
        let (host, seen) = lab.host(
            cx,
            [
                (
                    "stays",
                    grant(
                        "stay",
                        &[],
                        &[Subscription::Start, Subscription::PaneOpened],
                    ),
                ),
                ("crashed", grant("crash", &[], &start)),
                ("idle", grant("stay", &[], &[Subscription::PaneClosed])),
                (
                    "off",
                    PluginSettings {
                        enabled: false,
                        ..grant("stay", &[], &start)
                    },
                ),
            ],
        );

        let pid = first_pid(cx, &stays);
        assert_eq!(names(&wait_for_events(cx, &stays, 1)), ["start"]);
        wait_until(cx, "the crash", |cx| {
            state(&host, cx, "crashed") == Some(State::Stopped)
        });
        wait_until(cx, "its stderr in its log", |cx| {
            !log(&host, cx, "stays").is_empty()
        });
        // The plugin hasn't said `ready`: these two wait in its queue.
        open(&host, cx, 1);
        open(&host, cx, 2);
        let known = |cx: &mut TestAppContext| {
            let entries = tab_entries(&host, cx);
            let panels = host.read_with(cx, |host, _| host.panels());
            let logs = ["stays", "crashed", "idle", "off"].map(|id| log(&host, cx, id));
            (entries, panels, logs)
        };
        let before = known(cx);
        assert_eq!(before.0.len(), 4, "{:?}", before.0);
        assert_eq!(before.1.len(), 2, "{:?}", before.1);

        host.update(cx, |host, cx| host.discover(cx));
        settle(cx);
        look_again(&lab, &host, cx);
        look_again(&lab, &host, cx);
        settle(cx);

        assert_eq!(known(cx), before, "a look changed what is listed");
        assert!(alive(&pid), "the running plugin's process is gone");
        assert_eq!(pids(&stays), [pid.as_str()], "it was started again");
        assert_eq!(names(&events(&stays)), ["start"]);
        assert_eq!(state(&host, cx, "stays"), Some(State::Running));
        assert_eq!(state(&host, cx, "crashed"), Some(State::Stopped));
        assert_eq!(pids(&crashed).len(), 1, "a look restarted a crashed plugin");
        assert_eq!(notices(&seen).len(), 1, "{:?}", notices(&seen));
        assert_eq!(state(&host, cx, "idle"), Some(State::Idle));
        assert_eq!(pids(&idle), [""; 0], "a look started an idle plugin");
        assert_eq!(pids(&off), [""; 0], "a look started a disabled plugin");

        // What waited for the plugin still does, and no `start` joined it.
        for arrived in 2..=3 {
            std::fs::write(stays.join("go"), "").expect("write go");
            wait_for_events(cx, &stays, arrived);
        }
        std::fs::write(stays.join("go"), "").expect("write go");
        settle(cx);
        let got = events(&stays);
        assert_eq!(names(&got), ["start", "pane_opened", "pane_opened"]);
        assert_eq!(panes(&got[1..]), [1, 2]);
        assert_eq!(pids(&stays), [pid]);
    }

    /// AC11 and flow 1, Looking again, "changed": with `demo` running at
    /// version 1.0, a manifest saying 1.1 is listed with its new name and
    /// version after the next look; "the old process is gone and the new
    /// one runs", started with `start`; its panel stays in place and is
    /// listed from the new manifest. "A second enabled plugin whose folder
    /// didn't change keeps its process (same PID)" and its log.
    #[gpui::test]
    fn a_swapped_plugin_reads_its_new_version_and_is_started_anew(cx: &mut TestAppContext) {
        let lab = Lab::new("look-changed");
        let declares = |version: &str, title: &str| {
            format!(
                "version: \"{version}\"\nevents: [start]\n\
                 panels: [{{ id: main, title: {title} }}]\n"
            )
        };
        let demo = lab.plugin("demo", "stay", &declares("1.0", "Main"));
        let other = lab.plugin("other", "stay", &declares("1.0", "Main"));
        std::fs::write(other.join("err"), "other is up\n").expect("write err");
        let start = || grant("stay", &[], &[Subscription::Start]);
        let (host, seen) = lab.host(cx, [("demo", start()), ("other", start())]);

        let old = first_pid(cx, &demo);
        let kept = first_pid(cx, &other);
        for folder in [&demo, &other] {
            assert_eq!(names(&wait_for_events(cx, folder, 1)), ["start"]);
        }
        wait_until(cx, "its stderr in its log", |cx| {
            !log(&host, cx, "other").is_empty()
        });
        let said = log(&host, cx, "other");
        assert_eq!(tab_entry(&host, cx, "demo").version, "1.0");
        let places = |cx: &mut TestAppContext| -> Vec<(String, String)> {
            let panels = host.read_with(cx, |host, _| host.panels());
            let ids = panels.into_iter().map(|panel| (panel.plugin, panel.panel));
            ids.collect()
        };
        let before = places(cx);

        swap(&demo, "Demo two", "stay", &declares("1.1", "Main two"));
        look_again(&lab, &host, cx);

        let entry = tab_entry(&host, cx, "demo");
        assert_eq!(entry.version, "1.1");
        assert_eq!(entry.name, "Demo two");
        assert!(!entry.run_changed, "the command line is the confirmed one");
        wait_gone(&old, "the swapped plugin's old process");
        assert_eq!(names(&wait_for_events(cx, &demo, 2)), ["start", "start"]);
        let started = wait_for_lines(cx, &demo, "pids", 2);
        assert_ne!(started[1], old);
        assert!(alive(&started[1]), "the new process doesn't run");
        wait_until(cx, "the new process to be the plugin's", |cx| {
            state(&host, cx, "demo") == Some(State::Running)
        });
        settle(cx);
        assert_eq!(pids(&demo).len(), 2, "it was started more than once");
        assert_eq!(places(cx), before, "a panel moved or left");
        let panel = listed(&host, cx, "demo").remove(0);
        assert_eq!(panel.title, "Main two");
        assert_eq!(panel.name, "Demo two");
        assert!(!panel.stopped);

        assert_eq!(pids(&other), [kept.as_str()], "the other was restarted");
        assert!(alive(&kept), "the other plugin's process is gone");
        assert_eq!(names(&events(&other)), ["start"]);
        assert_eq!(log(&host, cx, "other"), said);
        assert_eq!(state(&host, cx, "other"), Some(State::Running));
        assert_eq!(tab_entry(&host, cx, "other").version, "1.0");
        assert_eq!(notices(&seen), [""; 0], "a swap isn't a crash");
    }

    /// AC11 and flow 1, Looking again: "If the new manifest's `run`
    /// differs, `demo` isn't started and the tab asks for the confirmation
    /// again": the old process is stopped, the listing shows the new
    /// command line as unconfirmed, and neither `start` nor a later event
    /// starts it until the config names that command line.
    #[gpui::test]
    fn a_swapped_plugin_with_another_run_waits_for_its_confirmation(cx: &mut TestAppContext) {
        let lab = Lab::new("look-run");
        let declares =
            |version: &str| format!("version: \"{version}\"\nevents: [start, pane_opened]\n");
        let demo = lab.plugin("demo", "stay", &declares("1.0"));
        let control = lab.plugin("control", "stay", &declares("1.0"));
        let hears = |mode: &str| grant(mode, &[], &[Subscription::Start, Subscription::PaneOpened]);
        let (host, seen) = lab.host(cx, [("demo", hears("stay")), ("control", hears("stay"))]);

        let old = first_pid(cx, &demo);
        assert_eq!(names(&wait_for_events(cx, &demo, 1)), ["start"]);
        assert!(!tab_entry(&host, cx, "demo").run_changed);

        swap(&demo, "Name of demo", "once", &declares("1.1"));
        look_again(&lab, &host, cx);

        wait_gone(&old, "the old program's process");
        let entry = tab_entry(&host, cx, "demo");
        assert_eq!(entry.version, "1.1");
        assert_eq!(entry.run, run("once"), "the tab shows the manifest's");
        assert!(entry.run_changed, "the tab doesn't ask again");
        open(&host, cx, 1);
        wait_for_events(cx, &control, 2);
        settle(cx);
        assert_eq!(pids(&demo), [old], "the unconfirmed program was started");
        assert_eq!(names(&events(&demo)), ["start"]);
        assert_ne!(state(&host, cx, "demo"), Some(State::Running));
        assert_eq!(pids(&control).len(), 1);
        assert_eq!(notices(&seen), [""; 0]);

        // The confirmation again, for the new command line.
        regrant(
            &host,
            cx,
            [("demo", hears("once")), ("control", hears("stay"))],
        );
        assert!(!tab_entry(&host, cx, "demo").run_changed);
        assert_eq!(names(&wait_for_events(cx, &demo, 2))[1], "start");
        assert_eq!(wait_for_lines(cx, &demo, "pids", 2).len(), 2);
    }

    /// Flow 1, Looking again: "a right or event the new version adds stays
    /// off". The tab lists them, but the new process's `run_command` is
    /// refused and no `pane_opened` reaches it until the user ticks them.
    #[gpui::test]
    fn what_a_swapped_plugins_manifest_adds_stays_off_until_ticked(cx: &mut TestAppContext) {
        let lab = Lab::new("look-adds");
        let demo = lab.plugin("demo", "stay", "version: \"1.0\"\nevents: [start]\n");
        let control = lab.plugin("control", "stay", "events: [start, pane_opened]\n");
        let both = [Subscription::Start, Subscription::PaneOpened];
        let (host, seen) = lab.host(
            cx,
            [
                ("demo", grant("stay", &[], &[Subscription::Start])),
                ("control", grant("stay", &[], &both)),
            ],
        );
        let old = first_pid(cx, &demo);
        assert_eq!(names(&wait_for_events(cx, &demo, 1)), ["start"]);

        // What the new version's process asks for after its first event.
        let asks = "{\"action\":\"run_command\",\"id\":7,\"text\":\"echo SECRET-TEXT\"}\n";
        std::fs::write(demo.join("say"), asks).expect("write say");
        let adds = "version: \"1.1\"\nrights: [terminal_write]\nevents: [start, pane_opened]\n\
                    panels: [{ id: main, title: Main }]\n";
        swap(&demo, "Name of demo", "stay", adds);
        look_again(&lab, &host, cx);

        wait_gone(&old, "the old program's process");
        let entry = tab_entry(&host, cx, "demo");
        assert_eq!(entry.version, "1.1");
        assert_eq!(entry.rights, [Right::TerminalWrite], "the tab lists it");
        assert_eq!(entry.events, both);
        let got = wait_for_events(cx, &demo, 3);
        assert_eq!(names(&got), ["start", "start", "action_result"]);
        assert_eq!(got[2]["id"], 7);
        assert_eq!(got[2]["result"], "refused");
        open(&host, cx, 1);
        wait_for_events(cx, &control, 2);
        settle(cx);
        assert_eq!(events(&demo).len(), 3, "an event nobody ticked came");
        assert!(actions(&seen).is_empty(), "{:?}", actions(&seen));
        let panel = listed(&host, cx, "demo").remove(0);
        assert_eq!(panel.rights, [Right::TerminalWrite; 0], "a right in force");
        let said = log(&host, cx, "demo").join("\n");
        assert!(said.contains("terminal_write"), "{said}");

        regrant(
            &host,
            cx,
            [
                ("demo", grant("stay", &[Right::TerminalWrite], &both)),
                ("control", grant("stay", &[], &both)),
            ],
        );
        open(&host, cx, 2);
        let got = wait_for_events(cx, &demo, 4);
        assert_eq!(got[3]["event"], "pane_opened");
        assert_eq!(panes(&got[3..]), [2]);
        assert_eq!(pids(&demo).len(), 2);
    }

    /// Flow 1: a manifest that no longer reads is a changed one, and "a
    /// manifest that fails … is listed as unusable with the reason": the
    /// running process is stopped, its panels leave, and nothing starts
    /// until a look finds a usable manifest again, which the enabled
    /// plugin is then started from.
    #[gpui::test]
    fn a_manifest_that_breaks_makes_the_plugin_unusable_and_ends_its_process(
        cx: &mut TestAppContext,
    ) {
        let lab = Lab::new("look-broken");
        let declares = |version: &str| {
            format!(
                "version: \"{version}\"\nevents: [start]\npanels: [{{ id: main, title: Main }}]\n"
            )
        };
        let demo = lab.plugin("demo", "stay", &declares("1.0"));
        let other = lab.plugin("other", "stay", &declares("1.0"));
        let start = || grant("stay", &[], &[Subscription::Start]);
        let (host, seen) = lab.host(cx, [("demo", start()), ("other", start())]);
        let old = first_pid(cx, &demo);
        let kept = first_pid(cx, &other);
        assert_eq!(names(&wait_for_events(cx, &demo, 1)), ["start"]);
        assert_eq!(listed(&host, cx, "demo").len(), 1);

        std::fs::write(demo.join("plugin.yaml"), "api: 1\nid: demo\nname: {oops\n")
            .expect("write plugin.yaml");
        look_again(&lab, &host, cx);

        let entry = tab_entry(&host, cx, "demo");
        assert!(
            matches!(&entry.state, State::Unusable(why) if !why.is_empty()),
            "{:?}",
            entry.state
        );
        assert_eq!(state(&host, cx, "demo"), Some(entry.state));
        wait_gone(&old, "the unusable plugin's process");
        let panels = listed(&host, cx, "demo");
        assert!(panels.is_empty(), "an unusable plugin's panel: {panels:?}");
        settle(cx);
        assert_eq!(pids(&demo), [old], "an unusable plugin was started");
        assert_eq!(pids(&other), [kept.as_str()]);
        assert!(alive(&kept), "the other plugin's process is gone");
        assert_eq!(notices(&seen), [""; 0]);

        swap(&demo, "Name of demo", "stay", &declares("1.1"));
        look_again(&lab, &host, cx);
        assert_eq!(tab_entry(&host, cx, "demo").version, "1.1");
        assert_eq!(names(&wait_for_events(cx, &demo, 2)), ["start", "start"]);
        assert_eq!(listed(&host, cx, "demo").len(), 1);
        assert_eq!(pids(&other), [kept]);
    }

    /// Flow 1, Looking again: "comparing its manifest and icon files with
    /// what was read before". An icon file written anew with the bytes it
    /// had is unchanged, and its plugin keeps its process; other bytes in
    /// it, under an untouched manifest, make the plugin a changed one: the
    /// panel is listed with the new icon and the process is a new one.
    #[gpui::test]
    fn another_icon_file_alone_makes_a_plugin_a_changed_one(cx: &mut TestAppContext) {
        let lab = Lab::new("look-icon");
        let declares = "events: [start]\npanels: [{ id: main, title: Main, icon: whale.svg }]\n";
        let demo = lab.plugin("demo", "stay", declares);
        let other = lab.plugin("other", "stay", declares);
        for folder in [&demo, &other] {
            std::fs::write(folder.join("whale.svg"), WHALE).expect("write whale.svg");
        }
        let start = || grant("stay", &[], &[Subscription::Start]);
        let (host, seen) = lab.host(cx, [("demo", start()), ("other", start())]);
        let old = first_pid(cx, &demo);
        let kept = first_pid(cx, &other);
        for folder in [&demo, &other] {
            assert_eq!(names(&wait_for_events(cx, folder, 1)), ["start"]);
        }
        let image = |svg: &str| Some(PanelIcon::Image(svg.as_bytes().into()));
        assert_eq!(listed(&host, cx, "demo")[0].icon, image(WHALE));

        std::fs::write(other.join("whale.svg"), WHALE).expect("write whale.svg");
        look_again(&lab, &host, cx);
        settle(cx);
        assert_eq!(pids(&other), [kept.as_str()], "the same icon restarted it");
        assert_eq!(pids(&demo), [old.as_str()]);

        std::fs::write(demo.join("whale.svg"), FISH).expect("write whale.svg");
        look_again(&lab, &host, cx);
        wait_gone(&old, "the changed plugin's old process");
        assert_eq!(names(&wait_for_events(cx, &demo, 2)), ["start", "start"]);
        assert_eq!(listed(&host, cx, "demo")[0].icon, image(FISH));
        settle(cx);
        assert_eq!(pids(&demo).len(), 2);
        assert_eq!(pids(&other), [kept.as_str()]);
        assert!(alive(&kept), "the other plugin's process is gone");
        assert_eq!(listed(&host, cx, "other")[0].icon, image(WHALE));
        assert_eq!(notices(&seen), [""; 0]);
    }

    /// AC11 and flow 1, Looking again, "gone": "Deleting the folder
    /// removes the entry and its panels and leaves no process", whether
    /// the plugin never ran, ran and exited, or (where a running program's
    /// folder can be deleted at all, so not on Windows) runs. "Its
    /// `plugins.<id>` stays": the folder put back is the enabled plugin it
    /// was. A plugin whose folder stayed keeps its process.
    #[gpui::test]
    fn a_removed_folder_takes_its_entry_and_panels_and_leaves_no_process(cx: &mut TestAppContext) {
        let lab = Lab::new("look-gone");
        let panels = "panels: [{ id: main, title: Main }]\n";
        let hears_start = format!("events: [start]\n{panels}");
        let idle = lab.plugin("idle", "stay", panels);
        let ran = lab.plugin("ran", "once", &hears_start);
        let runs = lab.plugin("runs", "stay", &hears_start);
        let stays = lab.plugin("stays", "stay", &hears_start);
        let start = |mode: &str| grant(mode, &[], &[Subscription::Start]);
        let (host, seen) = lab.host(
            cx,
            [
                ("idle", grant("stay", &[], &[])),
                ("ran", start("once")),
                ("runs", start("stay")),
                ("stays", start("stay")),
            ],
        );
        let running = first_pid(cx, &runs);
        let kept = first_pid(cx, &stays);
        assert_eq!(names(&wait_for_events(cx, &ran, 1)), ["start"]);
        wait_until(cx, "the plugin that reads one event to exit", |cx| {
            state(&host, cx, "ran") == Some(State::Idle)
        });
        let ended = first_pid(cx, &ran);
        wait_gone(&ended, "the plugin that exits by itself");
        let ids = |cx: &mut TestAppContext| -> Vec<String> {
            let entries = tab_entries(&host, cx);
            entries.into_iter().map(|plugin| plugin.id).collect()
        };
        assert_eq!(ids(cx), ["idle", "ran", "runs", "stays"]);
        assert_eq!(host.read_with(cx, |host, _| host.panels()).len(), 4);

        // A running program's folder is its working directory, which
        // Windows doesn't let anyone delete.
        let gone: &[(&str, &PathBuf)] = if cfg!(windows) {
            &[("idle", &idle), ("ran", &ran)]
        } else {
            &[("idle", &idle), ("ran", &ran), ("runs", &runs)]
        };
        for (_, folder) in gone {
            remove(folder);
        }
        look_again(&lab, &host, cx);

        for (id, _) in gone {
            assert_eq!(state(&host, cx, id), None, "{id} is still known");
            let panels = listed(&host, cx, id);
            assert!(panels.is_empty(), "{id}'s panel is still listed");
        }
        let left = ids(cx);
        assert!(
            gone.iter().all(|(id, _)| !left.contains(&(*id).to_owned())),
            "{left:?}"
        );
        assert!(left.contains(&"stays".to_owned()), "{left:?}");
        if cfg!(unix) {
            wait_gone(&running, "the removed plugin's process");
        }
        settle(cx);
        assert_eq!(pids(&stays), [kept.as_str()]);
        assert!(alive(&kept), "the plugin that stayed lost its process");
        assert_eq!(listed(&host, cx, "stays").len(), 1);
        assert_eq!(notices(&seen), [""; 0], "a removed folder isn't a crash");

        // The config still names it: put back, it is enabled as before.
        let back = lab.plugin("ran", "once", &hears_start);
        look_again(&lab, &host, cx);
        assert_eq!(names(&wait_for_events(cx, &back, 1)), ["start"]);
        assert_eq!(listed(&host, cx, "ran").len(), 1);
    }

    /// Flow 1, Looking again, "new: listed, disabled": a folder that
    /// appears between two looks is listed from its manifest, has no
    /// panel in the sidebar and isn't run, by `start` or by a later event.
    #[gpui::test]
    fn a_folder_that_is_new_is_listed_disabled_and_not_run(cx: &mut TestAppContext) {
        let lab = Lab::new("look-new");
        let declares = "version: \"0.1\"\nevents: [start, pane_opened]\n\
                        panels: [{ id: main, title: Main }]\n";
        let control = lab.plugin("control", "stay", declares);
        let hears = grant(
            "stay",
            &[],
            &[Subscription::Start, Subscription::PaneOpened],
        );
        let (host, seen) = lab.host(cx, [("control", hears)]);
        let kept = first_pid(cx, &control);
        assert_eq!(state(&host, cx, "fresh"), None);

        let fresh = lab.plugin("fresh", "stay", declares);
        look_again(&lab, &host, cx);

        let entry = tab_entry(&host, cx, "fresh");
        assert_eq!(entry.state, State::Disabled);
        assert_eq!(entry.version, "0.1");
        assert_eq!(entry.name, "Name of fresh");
        assert_eq!(entry.folder, fresh);
        assert_eq!(entry.run, run("stay"));
        open(&host, cx, 1);
        wait_for_events(cx, &control, 2);
        settle(cx);
        assert_eq!(pids(&fresh), [""; 0], "a plugin nobody enabled ran");
        let panels = listed(&host, cx, "fresh");
        assert!(panels.is_empty(), "a disabled plugin's panel: {panels:?}");
        assert_eq!(pids(&control), [kept]);
        assert_eq!(notices(&seen), [""; 0]);
    }

    /// Flow 1, Looking again, "changed": a plugin that isn't enabled shows
    /// its new version too, and stays as it was: the config's
    /// `enabled: false`, or no entry at all, starts nothing.
    #[gpui::test]
    fn a_swapped_disabled_plugin_reads_its_new_version_and_starts_nothing(cx: &mut TestAppContext) {
        let lab = Lab::new("look-disabled");
        let declares = |version: &str| format!("version: \"{version}\"\nevents: [start]\n");
        let off = lab.plugin("off", "stay", &declares("1.0"));
        let unnamed = lab.plugin("unnamed", "stay", &declares("1.0"));
        let control = lab.plugin("control", "stay", &declares("1.0"));
        let start = || grant("stay", &[], &[Subscription::Start]);
        let disabled = PluginSettings {
            enabled: false,
            ..start()
        };
        let (host, seen) = lab.host(cx, [("off", disabled), ("control", start())]);
        let kept = first_pid(cx, &control);
        assert_eq!(tab_entry(&host, cx, "off").version, "1.0");

        swap(&off, "Renamed", "stay", &declares("1.1"));
        swap(&unnamed, "Renamed too", "stay", &declares("1.1"));
        look_again(&lab, &host, cx);

        for (id, name) in [("off", "Renamed"), ("unnamed", "Renamed too")] {
            let entry = tab_entry(&host, cx, id);
            assert_eq!(entry.version, "1.1", "{id}");
            assert_eq!(entry.name, name);
            assert_eq!(entry.state, State::Disabled, "{id}");
            assert!(!entry.run_changed, "{id}");
        }
        settle(cx);
        assert_eq!(pids(&off), [""; 0], "a disabled plugin was started");
        assert_eq!(pids(&unnamed), [""; 0], "a plugin nobody enabled ran");
        assert_eq!(pids(&control), [kept]);
        assert_eq!(notices(&seen), [""; 0]);
    }

    /// The registry the versioned plugins of spec 0025's tests come from.
    const REGISTRY: &str = "https://plugins.example.org";

    /// `settings` for a plugin installed from [`REGISTRY`].
    fn from_registry(settings: PluginSettings) -> PluginSettings {
        PluginSettings {
            registry: Some(REGISTRY.into()),
            ..settings
        }
    }

    fn hears_start() -> PluginSettings {
        from_registry(grant("stay", &[], &[Subscription::Start]))
    }

    fn update_folder(lab: &Lab, id: &str) -> PathBuf {
        lab.root().join(".updates").join(id)
    }

    /// Spec 0025, AC2 (after quitting and starting Tern) and flow 1: at
    /// the first look, waiting updates are applied before any plugin gets
    /// its first event, so the process that gets `start` runs the new
    /// version and none of the old one ever ran. One notice names every
    /// update applied, and the updates are gone.
    #[gpui::test]
    fn waiting_updates_are_applied_at_start_before_any_first_event(cx: &mut TestAppContext) {
        let lab = Lab::new("updates-at-start");
        let demo = lab.versioned("demo", "1.0", "stay", "events: [start]\n");
        lab.update("demo", "1.1", "stay", "events: [start]\n");
        lab.versioned("lazy", "2.0", "stay", HEARS_PANES);
        lab.update("lazy", "2.1", "stay", HEARS_PANES);
        let lazy = from_registry(grant("stay", &[], PANES));
        let (host, seen) =
            lab.host_from(cx, &[REGISTRY], [("demo", hears_start()), ("lazy", lazy)]);

        assert_eq!(names(&wait_for_events(cx, &demo, 1)), ["start"]);
        wait_until(cx, "the start to be noted", |_| {
            !ran(&lab, "demo").is_empty()
        });
        settle(cx);
        assert_eq!(ran_versions(&lab, "demo"), ["1.1"], "an old version ran");
        assert_eq!(ran(&lab, "demo")[0].1, pids(&demo)[0]);
        for (id, version) in [("demo", "1.1"), ("lazy", "2.1")] {
            let entry = tab_entry(&host, cx, id);
            assert_eq!(entry.version, version, "{id}");
            assert_eq!(entry.waiting, None, "{id}");
            assert!(!update_folder(&lab, id).exists(), "{id}'s update stayed");
        }
        assert_eq!(state(&host, cx, "demo"), Some(State::Running));

        open(&host, cx, 1);
        wait_until(cx, "the lazy plugin's start", |_| {
            !ran(&lab, "lazy").is_empty()
        });
        assert_eq!(ran_versions(&lab, "lazy"), ["2.1"]);

        let notices = notices(&seen);
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert!(notices[0].starts_with("Updated: "), "{notices:?}");
        assert!(!notices[0].contains('\n'), "{notices:?}");
        for named in ["Name of demo 1.1", "Name of lazy 2.1"] {
            assert!(notices[0].contains(named), "{notices:?}");
        }
    }

    /// Spec 0025, AC8 and §Model "A registry that is off or removed": at
    /// start a waiting update is deleted and not applied when its
    /// plugin's registry isn't one that is on, when the plugin names no
    /// registry (copied in by hand: it "never updates"), or when it isn't
    /// higher than the installed version. The notice names only what was
    /// applied.
    #[gpui::test]
    fn unwanted_updates_are_deleted_at_start_and_not_applied(cx: &mut TestAppContext) {
        let lab = Lab::new("updates-unwanted");
        let start = "events: [start]\n";
        let cases = [
            ("gone", "1.0", "1.1"),
            ("by-hand", "1.0", "1.1"),
            ("equal", "1.0", "1.0.0"),
            ("lower", "1.0", "0.9"),
            ("control", "1.0", "1.1"),
        ];
        let mut folders = Vec::new();
        for (id, installed, offered) in cases {
            folders.push(lab.versioned(id, installed, "stay", start));
            lab.update(id, offered, "stay", start);
        }
        let (host, seen) = lab.host_from(
            cx,
            &[REGISTRY],
            [
                (
                    "gone",
                    PluginSettings {
                        registry: Some("https://gone.example.org".into()),
                        ..hears_start()
                    },
                ),
                (
                    "by-hand",
                    PluginSettings {
                        registry: None,
                        ..hears_start()
                    },
                ),
                ("equal", hears_start()),
                ("lower", hears_start()),
                ("control", hears_start()),
            ],
        );

        for folder in &folders {
            wait_for_events(cx, folder, 1);
        }
        wait_until(cx, "every start to be noted", |_| {
            cases.iter().all(|(id, ..)| !ran(&lab, id).is_empty())
        });
        for (id, installed, _) in cases.into_iter().take(4) {
            assert_eq!(ran_versions(&lab, id), [installed], "{id}");
            assert_eq!(tab_entry(&host, cx, id).version, installed, "{id}");
            assert_eq!(tab_entry(&host, cx, id).waiting, None, "{id}");
            assert!(!update_folder(&lab, id).exists(), "{id}'s update stayed");
        }
        assert_eq!(ran_versions(&lab, "control"), ["1.1"]);
        assert_eq!(notices(&seen), ["Updated: Name of control 1.1"]);
    }

    /// Spec 0025, §Model "Applied only when the plugin isn't running":
    /// after Tern's start, a look at the folders leaves the update of an
    /// enabled, running plugin waiting (same process, still the old
    /// version, and the tab says which version waits), but applies the
    /// update of a disabled one at once.
    #[gpui::test]
    fn a_later_look_applies_only_the_update_of_a_disabled_plugin(cx: &mut TestAppContext) {
        let lab = Lab::new("updates-later-look");
        let start = "events: [start]\n";
        let running = lab.versioned("running", "1.0", "stay", start);
        let off = lab.versioned("off", "1.0", "stay", start);
        let disabled = PluginSettings {
            enabled: false,
            ..hears_start()
        };
        let (host, seen) = lab.host_from(
            cx,
            &[REGISTRY],
            [("running", hears_start()), ("off", disabled)],
        );
        let kept = first_pid(cx, &running);
        wait_for_events(cx, &running, 1);

        lab.update("running", "1.1", "stay", start);
        lab.update("off", "1.1", "stay", start);
        look_again(&lab, &host, cx);
        settle(cx);

        let entry = tab_entry(&host, cx, "running");
        assert_eq!(entry.version, "1.0");
        assert_eq!(entry.waiting.as_deref(), Some("1.1"));
        assert_eq!(state(&host, cx, "running"), Some(State::Running));
        assert_eq!(pids(&running), [kept], "the running plugin was restarted");
        assert_eq!(ran_versions(&lab, "running"), ["1.0"]);
        assert!(update_folder(&lab, "running").join("1.1").is_dir());

        let entry = tab_entry(&host, cx, "off");
        assert_eq!(entry.version, "1.1");
        assert_eq!(entry.waiting, None);
        assert_eq!(entry.state, State::Disabled);
        assert!(!update_folder(&lab, "off").exists());
        assert_eq!(pids(&off), [""; 0], "a disabled plugin was started");
        assert_eq!(notices(&seen), ["Updated: Name of off 1.1"]);
    }

    /// Spec 0025, AC3: "Never when a plugin's process ends by itself
    /// between two events: to the user it is still running." A plugin
    /// whose process exited with status 0 gets its next event as the old
    /// version, even after another look at the folders.
    #[gpui::test]
    fn a_plugin_that_exited_by_itself_gets_its_next_event_as_the_old_version(
        cx: &mut TestAppContext,
    ) {
        let lab = Lab::new("updates-between-events");
        let once = lab.versioned("once", "1.0", "once", HEARS_PANES);
        let ticked = from_registry(grant("once", &[], PANES));
        let (host, seen) = lab.host_from(cx, &[REGISTRY], [("once", ticked)]);
        open(&host, cx, 1);
        wait_for_events(cx, &once, 1);
        wait_until(cx, "the process to exit", |cx| {
            state(&host, cx, "once") == Some(State::Idle)
        });

        lab.update("once", "1.1", "once", HEARS_PANES);
        look_again(&lab, &host, cx);
        open(&host, cx, 2);
        assert_eq!(panes(&wait_for_events(cx, &once, 2)), [1, 2]);
        wait_until(cx, "the second start to be noted", |_| {
            ran(&lab, "once").len() == 2
        });

        assert_eq!(ran_versions(&lab, "once"), ["1.0", "1.0"]);
        assert_eq!(tab_entry(&host, cx, "once").version, "1.0");
        assert_eq!(tab_entry(&host, cx, "once").waiting.as_deref(), Some("1.1"));
        assert!(update_folder(&lab, "once").join("1.1").is_dir());
        assert_eq!(notices(&seen), [""; 0]);
    }

    /// Spec 0025, AC2 and flow 3: Restart with an update waiting stops
    /// the old process, puts the update in place and starts the new
    /// version, which gets `start` again; the update is gone and one
    /// notice names it.
    #[gpui::test]
    fn restart_with_an_update_waiting_starts_the_new_version(cx: &mut TestAppContext) {
        let lab = Lab::new("updates-restart");
        let start = "events: [start]\n";
        let demo = lab.versioned("demo", "1.0", "stay", start);
        let (host, seen) = lab.host_from(cx, &[REGISTRY], [("demo", hears_start())]);
        let old = first_pid(cx, &demo);
        wait_for_events(cx, &demo, 1);
        lab.update("demo", "1.1", "stay", start);
        look_again(&lab, &host, cx);
        assert_eq!(tab_entry(&host, cx, "demo").waiting.as_deref(), Some("1.1"));

        host.update(cx, |host, cx| host.restart_plugin("demo", cx));
        // The old process's grace is polled on executor timers, which the
        // test clock fires only when it is moved.
        wait_until(cx, "the new version to start", |cx| {
            cx.executor().advance_clock(Duration::from_millis(20));
            ran(&lab, "demo").len() == 2
        });
        wait_gone(&old, "the old version");
        assert_eq!(ran_versions(&lab, "demo"), ["1.0", "1.1"]);
        // The folder is the new version's: only its own start is in it.
        assert_eq!(names(&wait_for_events(cx, &demo, 1)), ["start"]);
        assert_eq!(pids(&demo), [ran(&lab, "demo")[1].1.clone()]);
        let entry = tab_entry(&host, cx, "demo");
        assert_eq!(entry.version, "1.1");
        assert_eq!(entry.waiting, None);
        assert_eq!(state(&host, cx, "demo"), Some(State::Running));
        assert!(!update_folder(&lab, "demo").exists());
        assert_eq!(notices(&seen), ["Updated: Name of demo 1.1"]);
    }

    /// Spec 0025, AC4 and §Model: an update whose `run` differs from the
    /// confirmed one is applied at start but not started; the tab asks
    /// for the confirmation again, a right the new version adds is off,
    /// and the notice names the plugin in a second line.
    #[gpui::test]
    fn an_update_with_another_run_is_applied_but_waits_for_its_confirmation(
        cx: &mut TestAppContext,
    ) {
        let lab = Lab::new("updates-new-run");
        let start = "events: [start]\n";
        let demo = lab.versioned("demo", "1.0", "stay", start);
        lab.update(
            "demo",
            "1.1",
            "once",
            "events: [start]\nrights: [pane_info]\n",
        );
        let control = lab.versioned("control", "1.0", "stay", start);
        let (host, seen) = lab.host_from(
            cx,
            &[REGISTRY],
            [("demo", hears_start()), ("control", hears_start())],
        );
        wait_for_events(cx, &control, 1);
        settle(cx);

        let entry = tab_entry(&host, cx, "demo");
        assert_eq!(entry.version, "1.1");
        assert!(entry.run_changed);
        assert_eq!(entry.run, run("once"));
        assert!(!update_folder(&lab, "demo").exists());
        assert_eq!(pids(&demo), [""; 0], "a new command line ran unconfirmed");
        assert!(ran(&lab, "demo").is_empty(), "a new command line ran");
        let holds = host.read_with(cx, |host, _| {
            let ix = host.index("demo").expect("demo is found");
            host.holds(ix, Right::PaneInfo)
        });
        assert!(!holds, "a right the update added is on");

        let notices = notices(&seen);
        assert_eq!(notices.len(), 1, "{notices:?}");
        let lines: Vec<&str> = notices[0].lines().collect();
        assert_eq!(lines.len(), 2, "{notices:?}");
        assert_eq!(lines[0], "Updated: Name of demo 1.1");
        assert!(lines[1].contains("Name of demo"), "{notices:?}");
        assert!(!lines[1].contains("control"), "{notices:?}");
    }

    /// Spec 0025, flow 1: "A swap that fails leaves the installed version
    /// in place, keeps the update waiting and shows a notice." The plugin
    /// starts as the old version, and the tab says the update waits.
    #[gpui::test]
    fn a_swap_that_fails_at_start_keeps_the_old_version_and_the_update(cx: &mut TestAppContext) {
        let lab = Lab::new("updates-swap-fails");
        let start = "events: [start]\n";
        let demo = lab.versioned("demo", "1.0", "stay", start);
        lab.update("demo", "1.1", "stay", start);
        let Some(_blocked) = updates::tests::block_swap(&lab.root(), "demo") else {
            eprintln!("skipped: a folder can't be made to refuse a move here");
            return;
        };
        let (host, seen) = lab.host_from(cx, &[REGISTRY], [("demo", hears_start())]);

        wait_for_events(cx, &demo, 1);
        wait_until(cx, "the start to be noted", |_| {
            !ran(&lab, "demo").is_empty()
        });
        assert_eq!(ran_versions(&lab, "demo"), ["1.0"]);
        let entry = tab_entry(&host, cx, "demo");
        assert_eq!(entry.version, "1.0");
        assert_eq!(entry.waiting.as_deref(), Some("1.1"));
        assert!(update_folder(&lab, "demo").join("1.1").is_dir());
        let notices = notices(&seen);
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert!(notices[0].contains("Name of demo"), "{notices:?}");
        assert!(!notices[0].starts_with("Updated"), "{notices:?}");
    }

    /// Spec 0025, §Model, the third moment: a waiting update is put in
    /// place "at once, when the plugin is disabled", once its process is
    /// gone, without another look at the folders.
    #[gpui::test]
    fn disabling_a_plugin_applies_its_waiting_update_at_once(cx: &mut TestAppContext) {
        let lab = Lab::new("updates-on-disable");
        let start = "events: [start]\n";
        let demo = lab.versioned("demo", "1.0", "stay", start);
        let (host, _seen) = lab.host_from(cx, &[REGISTRY], [("demo", hears_start())]);
        let old = first_pid(cx, &demo);
        lab.update("demo", "1.1", "stay", start);
        look_again(&lab, &host, cx);
        assert_eq!(tab_entry(&host, cx, "demo").waiting.as_deref(), Some("1.1"));

        let disabled = PluginSettings {
            enabled: false,
            ..hears_start()
        };
        regrant(&host, cx, [("demo", disabled)]);
        wait_gone(&old, "the disabled plugin");
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && update_folder(&lab, "demo").exists() {
            settle(cx);
        }
        assert!(
            !update_folder(&lab, "demo").exists(),
            "the update still waits"
        );
        let entry = tab_entry(&host, cx, "demo");
        assert_eq!(entry.version, "1.1");
        assert_eq!(entry.waiting, None);
    }
}
