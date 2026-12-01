//! A program's clipboard writes (OSC 52; spec 0002, Clipboard): off until
//! the user allows them, for one write, for the pane, for the program or
//! for every program. Reads are never answered (TM-escape-05); they don't
//! even reach this module.

use super::{PaneEvent, State, TerminalPane, foreground};
use crate::config::ClipboardWrite;
use gpui::{AppContext, ClipboardItem, Context, IntoElement, ParentElement, Styled, div, px};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::{ActiveTheme, Sizable};
use std::time::{Duration, Instant};

/// The longest text a program may write, decoded.
pub const MAX_BYTES: usize = 100 * 1024;
/// How long the prompt ignores clicks after it appears, so a click meant
/// for the terminal doesn't answer a prompt that came up under it.
const GUARD: Duration = Duration::from_millis(500);

/// What the user said for this pane, until it closes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Answer {
    #[default]
    None,
    Allowed,
    Forbidden,
}

/// What a write meets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Copy,
    Drop,
    /// The user decides, unless the program turns out to be a listed one.
    Ask,
}

/// What a write by `program` (`None`: not known) meets under
/// `clipboard_write: setting`, the pane's `answer` and the listed
/// `programs`. `never` and a pane kept forbidden outrank the list.
pub fn verdict(
    setting: ClipboardWrite,
    answer: Answer,
    programs: &[String],
    program: Option<&str>,
) -> Verdict {
    match (setting, answer) {
        (ClipboardWrite::Never, _) | (_, Answer::Forbidden) => Verdict::Drop,
        (ClipboardWrite::Always, _) | (_, Answer::Allowed) => Verdict::Copy,
        (ClipboardWrite::Ask, Answer::None) => match program {
            Some(program) if programs.iter().any(|listed| listed == program) => Verdict::Copy,
            _ => Verdict::Ask,
        },
    }
}

/// What the clipboard gets for a program's `text`: the text without
/// control characters, by the paste rules (TM-escape-07). `None` for
/// nothing to write: more than [`MAX_BYTES`], or nothing left.
pub fn cleaned(text: &str) -> Option<String> {
    if text.len() > MAX_BYTES {
        return None;
    }
    let clean = super::select::without_controls(text);
    (!clean.is_empty()).then_some(clean)
}

/// A write waiting on the user.
struct Request {
    text: String,
    program: Option<String>,
    since: Instant,
}

/// Where a pane is with its program's clipboard writes.
#[derive(Default)]
pub struct Clipboard {
    answer: Answer,
    /// A write whose program is being looked up; a later one replaces it.
    looking: Option<String>,
    request: Option<Request>,
}

/// The prompt's buttons.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Choice {
    Once,
    Pane,
    Program,
    Everything,
    Forbid,
}

impl TerminalPane {
    /// A program wrote `text` to the clipboard. What needs no look at the
    /// process list is decided at once; otherwise the program's name is
    /// read off the UI thread first.
    pub(super) fn clipboard_write(&mut self, text: &str, cx: &mut Context<Self>) {
        let Some(text) = cleaned(text) else {
            return;
        };
        let settings = &self.settings;
        let asked = verdict(
            settings.clipboard_write,
            self.clipboard.answer,
            &settings.clipboard_programs,
            None,
        );
        match asked {
            Verdict::Copy => return cx.write_to_clipboard(ClipboardItem::new_string(text)),
            Verdict::Drop => return,
            Verdict::Ask => {}
        }
        // One prompt at a time: writes behind it are dropped.
        if self.clipboard.request.is_some() {
            return;
        }
        if self.clipboard.looking.replace(text).is_some() {
            return;
        }
        let pid = match &self.state {
            State::Running(running) => running.child_pid,
            _ => None,
        };
        cx.spawn(async move |this, cx| {
            let program = cx
                .background_spawn(async move { pid.and_then(foreground::program) })
                .await;
            let _ = this.update(cx, |pane, cx| pane.clipboard_asked(program, cx));
        })
        .detach();
    }

    /// The writing program's name is known (or can't be): a listed
    /// program's write goes through, any other opens the prompt.
    pub(super) fn clipboard_asked(&mut self, program: Option<String>, cx: &mut Context<Self>) {
        let Some(text) = self.clipboard.looking.take() else {
            return;
        };
        let settings = &self.settings;
        let asked = verdict(
            settings.clipboard_write,
            self.clipboard.answer,
            &settings.clipboard_programs,
            program.as_deref(),
        );
        match asked {
            Verdict::Copy => cx.write_to_clipboard(ClipboardItem::new_string(text)),
            Verdict::Drop => {}
            Verdict::Ask => {
                self.clipboard.request = Some(Request {
                    text,
                    program,
                    since: Instant::now(),
                });
                cx.notify();
            }
        }
    }

    /// The user's answer to the prompt. The lasting ones are also
    /// written to the config by the workspace; the pane takes them at
    /// once, without waiting for that file to come back.
    pub(super) fn answer_clipboard(&mut self, choice: Choice, cx: &mut Context<Self>) {
        if self
            .clipboard
            .request
            .as_ref()
            .is_none_or(|request| request.since.elapsed() < GUARD)
        {
            return;
        }
        let Some(request) = self.clipboard.request.take() else {
            return;
        };
        match (choice, request.program) {
            (Choice::Forbid, _) => {
                self.clipboard.answer = Answer::Forbidden;
                return cx.notify();
            }
            (Choice::Once, _) => {}
            (Choice::Pane, _) => self.clipboard.answer = Answer::Allowed,
            (Choice::Program, Some(program)) => {
                self.settings.clipboard_programs.push(program.clone());
                cx.emit(PaneEvent::ClipboardProgramAllowed(program));
            }
            // Not offered without a name.
            (Choice::Program, None) => return cx.notify(),
            (Choice::Everything, _) => {
                self.settings.clipboard_write = ClipboardWrite::Always;
                cx.emit(PaneEvent::ClipboardAlwaysAllowed);
            }
        }
        cx.write_to_clipboard(ClipboardItem::new_string(request.text));
        cx.notify();
    }

    /// A reloaded config that no longer asks takes the prompt with it:
    /// under `never` nothing may be written, and under `always` the
    /// program's next write goes through.
    pub(super) fn clipboard_setting_changed(&mut self) {
        if self.settings.clipboard_write != ClipboardWrite::Ask {
            self.clipboard.request = None;
        }
    }

    /// The prompt's bar along the pane's bottom. It takes no keys: the
    /// shell keeps the keyboard. It shows the program's name, read from
    /// the OS, and the size of what it wants to copy, never the text.
    pub(super) fn render_clipboard(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let request = self.clipboard.request.as_ref()?;
        let theme = cx.theme();
        let size = crate::files::human_size(request.text.len() as u64);
        let question = match &request.program {
            Some(program) => format!("{program} wants to copy {size} to the clipboard."),
            None => format!("A program in this pane wants to copy {size} to the clipboard."),
        };
        let button = |id: &'static str, label: String, choice: Choice| {
            Button::new(id)
                .label(label)
                .xsmall()
                .on_click(cx.listener(move |pane, _, _, cx| pane.answer_clipboard(choice, cx)))
        };
        let program = request.program.as_ref().map(|program| {
            button(
                "clipboard-program",
                format!("Always allow {program}"),
                Choice::Program,
            )
            .ghost()
        });
        Some(
            div()
                .absolute()
                .bottom(px(6.))
                .left(px(6.))
                .right(px(6.))
                .p(px(8.))
                .flex()
                .flex_col()
                .gap(px(6.))
                .rounded(px(6.))
                .border_1()
                .border_color(theme.border)
                .bg(theme.popover)
                .text_color(theme.popover_foreground)
                .text_sm()
                .shadow_md()
                .child(question)
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .justify_end()
                        .gap(px(6.))
                        .child(
                            button("clipboard-forbid", "Keep forbidden".into(), Choice::Forbid)
                                .ghost(),
                        )
                        .child(
                            button(
                                "clipboard-everything",
                                "Always allow all programs".into(),
                                Choice::Everything,
                            )
                            .ghost(),
                        )
                        .children(program)
                        .child(
                            button("clipboard-pane", "Allow in this panel".into(), Choice::Pane)
                                .ghost(),
                        )
                        .child(
                            button("clipboard-once", "Allow once".into(), Choice::Once).primary(),
                        ),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Profile;
    use crate::terminal::pty::{self, Command, GridSize};
    use crate::terminal::tests::default_settings;
    use crate::terminal::{Launch, PaneSettings, Start};
    use crate::timing::Timing;
    use gpui::{Entity, TestAppContext, VisualTestContext};
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::rc::Rc;
    use std::sync::Arc;

    const SETTINGS: [ClipboardWrite; 3] = [
        ClipboardWrite::Ask,
        ClipboardWrite::Always,
        ClipboardWrite::Never,
    ];
    const ANSWERS: [Answer; 3] = [Answer::None, Answer::Allowed, Answer::Forbidden];

    fn listed(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    /// Spec 0002, Clipboard: `never` drops every write: a listed
    /// program's, one in a pane the user allowed, and any other.
    #[test]
    fn never_drops_every_write_whatever_the_list_and_the_pane_say() {
        let programs = listed(&["sofka", "k9s"]);
        for answer in ANSWERS {
            for program in [Some("sofka"), Some("vim"), None] {
                for programs in [&programs[..], &[]] {
                    assert_eq!(
                        verdict(ClipboardWrite::Never, answer, programs, program),
                        Verdict::Drop,
                        "{answer:?}, {program:?}, {programs:?}"
                    );
                }
            }
        }
    }

    /// Spec 0002, Clipboard: `always` allows every program, listed or
    /// not, named or not, with no answer needed.
    #[test]
    fn always_copies_for_every_program() {
        let programs = listed(&["sofka"]);
        for answer in [Answer::None, Answer::Allowed] {
            for program in [Some("sofka"), Some("vim"), None] {
                for programs in [&programs[..], &[]] {
                    assert_eq!(
                        verdict(ClipboardWrite::Always, answer, programs, program),
                        Verdict::Copy,
                        "{answer:?}, {program:?}, {programs:?}"
                    );
                }
            }
        }
    }

    /// Spec 0002, Clipboard: under `ask` a listed program's write is
    /// allowed from any pane; an unlisted program's and one whose name
    /// can't be read wait on the user.
    #[test]
    fn ask_copies_for_a_listed_program_and_asks_for_any_other() {
        let programs = listed(&["sofka", "k9s"]);
        let ask = |programs: &[String], program| {
            verdict(ClipboardWrite::Ask, Answer::None, programs, program)
        };
        assert_eq!(ask(&programs, Some("sofka")), Verdict::Copy);
        assert_eq!(ask(&programs, Some("k9s")), Verdict::Copy);
        assert_eq!(ask(&programs, Some("vim")), Verdict::Ask);
        assert_eq!(ask(&programs, None), Verdict::Ask);
        assert_eq!(ask(&[], Some("sofka")), Verdict::Ask);
        assert_eq!(ask(&[], None), Verdict::Ask);
    }

    /// Spec 0002, Clipboard: a listed name is the whole name, in the form
    /// the OS lookup gives it; a name that only starts or ends like a
    /// listed one, or differs in case, is another program.
    #[test]
    fn a_program_is_listed_only_by_its_whole_name() {
        let programs = listed(&["sofka"]);
        for program in ["sofk", "sofka2", "xsofka", "Sofka", "sofka.exe", ""] {
            assert_eq!(
                verdict(ClipboardWrite::Ask, Answer::None, &programs, Some(program)),
                Verdict::Ask,
                "{program:?}"
            );
        }
    }

    /// Spec 0002, Clipboard: under `ask`, **Allow in this panel** lets
    /// every later write of the pane through, and a pane kept forbidden
    /// outranks the list: even a listed program's write is dropped.
    #[test]
    fn under_ask_the_panes_answer_decides_before_the_list() {
        let programs = listed(&["sofka"]);
        for program in [Some("sofka"), Some("vim"), None] {
            for programs in [&programs[..], &[]] {
                assert_eq!(
                    verdict(ClipboardWrite::Ask, Answer::Allowed, programs, program),
                    Verdict::Copy,
                    "{program:?}, {programs:?}"
                );
                assert_eq!(
                    verdict(ClipboardWrite::Ask, Answer::Forbidden, programs, program),
                    Verdict::Drop,
                    "{program:?}, {programs:?}"
                );
            }
        }
    }

    /// Spec 0002, Clipboard: only `ask` with no answer yet turns a write
    /// into a prompt, so a pane the user answered for is never asked
    /// again, and `always` and `never` never ask.
    #[test]
    fn only_ask_without_an_answer_prompts() {
        for setting in SETTINGS {
            for answer in ANSWERS {
                let asks = verdict(setting, answer, &[], Some("vim")) == Verdict::Ask;
                let expected = setting == ClipboardWrite::Ask && answer == Answer::None;
                assert_eq!(asks, expected, "{setting:?}, {answer:?}");
            }
        }
    }

    /// Spec 0002, Clipboard: a payload of exactly 100 KiB decoded passes,
    /// one byte more is dropped.
    #[test]
    fn text_up_to_100_kib_passes_and_one_byte_more_is_dropped() {
        assert_eq!(MAX_BYTES, 100 * 1024);
        let most = "a".repeat(100 * 1024);
        assert_eq!(cleaned(&most).as_deref(), Some(most.as_str()));
        assert_eq!(cleaned(&"a".repeat(100 * 1024 + 1)), None);
        // The cap counts bytes, not characters: 51 200 two-byte letters
        // fit, one more doesn't.
        let wide = "é".repeat(100 * 1024 / 2);
        assert_eq!(cleaned(&wide).as_deref(), Some(wide.as_str()));
        assert_eq!(cleaned(&"é".repeat(100 * 1024 / 2 + 1)), None);
    }

    /// Spec 0002, Clipboard: the cap is on what the program sent, decoded:
    /// text over it is dropped even when cleaning would bring it under.
    #[test]
    fn the_cap_counts_the_decoded_text_before_cleaning() {
        let padded = format!("{}{}", "\x1b".repeat(100), "a".repeat(100 * 1024));
        assert_eq!(cleaned(&padded), None);
    }

    /// Spec 0002, Clipboard and TM-escape-07: the text goes through the
    /// paste filter's rules. ESC, BEL, DEL, the C1 controls and every
    /// other control character are dropped; tab, `\n` and `\r` stay, and
    /// so does everything else.
    #[test]
    fn control_characters_are_dropped_but_tab_and_line_breaks_stay() {
        let controls = ('\0'..='\x1f').chain('\x7f'..='\u{9f}');
        for c in controls.filter(|c| !matches!(c, '\t' | '\n' | '\r')) {
            let text = format!("rm{c} -rf{c}");
            assert_eq!(cleaned(&text).as_deref(), Some("rm -rf"), "{c:?}");
        }
        assert_eq!(
            cleaned("a\tb\nc\r\nd").as_deref(),
            Some("a\tb\nc\r\nd"),
            "tab and line breaks"
        );
        // An escape sequence loses its ESC and BEL, so it can't run when
        // pasted; a bracketed-paste end is plain text.
        assert_eq!(
            cleaned("\x1b]0;title\x07ls\x1b[201~").as_deref(),
            Some("]0;titlels[201~")
        );
        assert_eq!(cleaned("\u{9b}31mred\u{9c}").as_deref(), Some("31mred"));
        let plain = "kubectl get pods -n prod | grep 'web' # ünï 日本 🦀";
        assert_eq!(cleaned(plain).as_deref(), Some(plain));
    }

    /// Spec 0002, Clipboard: text with nothing left after cleaning is
    /// dropped: empty, or only control characters.
    #[test]
    fn text_that_is_empty_or_only_control_characters_is_dropped() {
        for text in ["", "\x1b", "\x07", "\0\0\0", "\x1b\x07\x7f\u{9b}\u{85}"] {
            assert_eq!(cleaned(text), None, "{text:?}");
        }
        // Tab and line breaks are kept, so they are something to write.
        assert_eq!(cleaned("\n").as_deref(), Some("\n"));
    }

    /// The prompt takes clicks once its first 0.5 s are over (spec 0002,
    /// Clipboard).
    fn wait_out_the_guard() {
        std::thread::sleep(Duration::from_millis(600));
    }

    fn settings(clipboard_write: ClipboardWrite, programs: &[&str]) -> PaneSettings {
        PaneSettings {
            clipboard_write,
            clipboard_programs: listed(programs),
            ..default_settings()
        }
    }

    /// A pane in a test window under `settings`, beginning as `start`.
    fn pane_of<'a>(
        start: Start,
        command: Command,
        settings: PaneSettings,
        cx: &'a mut TestAppContext,
    ) -> Rig<'a> {
        cx.update(gpui_component::init);
        let (pane, cx) = cx.add_window_view(|window, cx| {
            let launch = Launch {
                command,
                cwd: None,
                timing: Arc::new(Timing::new(Instant::now())),
            };
            let profile = (&Profile::shell()).into();
            TerminalPane::new(start, launch, profile, settings, false, window, cx)
        });
        let events = Rc::new(RefCell::new(Vec::new()));
        cx.update(|_, cx| {
            let events = events.clone();
            cx.subscribe(&pane, move |_, event: &PaneEvent, _| {
                let told = match event {
                    PaneEvent::ClipboardProgramAllowed(program) => format!("program {program}"),
                    PaneEvent::ClipboardAlwaysAllowed => "always".to_owned(),
                    _ => return,
                };
                events.borrow_mut().push(told);
            })
            .detach();
        });
        Rig { pane, cx, events }
    }

    /// A pane that runs nothing (it waits for Enter) under
    /// `clipboard_write` and `clipboard_programs`.
    fn pane<'a>(
        clipboard_write: ClipboardWrite,
        programs: &[&str],
        cx: &'a mut TestAppContext,
    ) -> Rig<'a> {
        let start = Start::OnEnter(String::new());
        let settings = settings(clipboard_write, programs);
        pane_of(start, Command::bench(), settings, cx)
    }

    struct Rig<'a> {
        pane: Entity<TerminalPane>,
        cx: &'a mut VisualTestContext,
        /// The lasting answers the pane told its owner: `program <name>`
        /// and `always`.
        events: Rc<RefCell<Vec<String>>>,
    }

    impl Rig<'_> {
        /// The pane's program, which the OS names `program`, writes
        /// `text` to the clipboard. The name stands in for the look at
        /// the process list, whose own answer then finds nothing waiting.
        fn writes(&mut self, text: &str, program: Option<&str>) {
            self.pane.update(self.cx, |pane, cx| {
                pane.clipboard_write(text, cx);
                pane.clipboard_asked(program.map(str::to_owned), cx);
            });
            self.cx.run_until_parked();
        }

        /// A click on the prompt's button for `choice`.
        fn answers(&mut self, choice: Choice) {
            self.pane
                .update(self.cx, |pane, cx| pane.answer_clipboard(choice, cx));
            self.cx.run_until_parked();
        }

        /// The open prompt: the program it names, `None` inside for "A
        /// program in this pane".
        fn prompt(&mut self) -> Option<Option<String>> {
            self.pane.read_with(self.cx, |pane, _| {
                let request = pane.clipboard.request.as_ref();
                request.map(|request| request.program.clone())
            })
        }

        fn prompts(&mut self) -> bool {
            self.prompt().is_some()
        }

        /// What the clipboard holds.
        fn copied(&mut self) -> Option<String> {
            self.cx.read_from_clipboard().and_then(|item| item.text())
        }

        fn told(&self) -> Vec<String> {
            self.events.borrow().clone()
        }

        /// A reloaded config reaches the pane.
        fn reloads(&mut self, settings: PaneSettings) {
            self.pane
                .update(self.cx, |pane, cx| pane.apply(settings, cx));
            self.cx.run_until_parked();
        }

        fn draw(&mut self) {
            self.cx.update(|window, cx| window.draw(cx).clear(cx));
            self.cx.run_until_parked();
        }
    }

    /// Spec 0002, Clipboard: under `ask`, a write by a program that isn't
    /// listed copies nothing; it opens the prompt, which names the
    /// program and waits, however long, until it's answered.
    #[gpui::test]
    fn under_ask_a_write_waits_on_the_prompt_and_copies_nothing(cx: &mut TestAppContext) {
        let mut rig = pane(ClipboardWrite::Ask, &[], cx);
        assert!(!rig.prompts());
        rig.writes("rm -rf ~", Some("vim"));
        assert_eq!(rig.prompt(), Some(Some("vim".to_owned())));
        assert_eq!(rig.copied(), None);
        // The prompt is drawn in the pane, and drawing answers nothing.
        rig.draw();
        wait_out_the_guard();
        rig.draw();
        assert!(rig.prompts());
        assert_eq!(rig.copied(), None);
        assert!(rig.told().is_empty());
    }

    /// Spec 0002, Clipboard: **Allow once** copies this write, cleaned by
    /// the paste rules, and nothing more: the next write prompts again
    /// and copies nothing until it's answered too.
    #[gpui::test]
    fn allow_once_copies_this_write_and_the_next_one_prompts_again(cx: &mut TestAppContext) {
        let mut rig = pane(ClipboardWrite::Ask, &[], cx);
        rig.writes("kubectl \x1b[31mget\x07 pods\r\n\tweb-1", Some("sofka"));
        wait_out_the_guard();
        rig.answers(Choice::Once);
        let first = "kubectl [31mget pods\r\n\tweb-1";
        assert_eq!(rig.copied().as_deref(), Some(first));
        assert!(!rig.prompts());
        assert!(rig.told().is_empty(), "{:?}", rig.told());

        rig.writes("second", Some("sofka"));
        assert_eq!(rig.prompt(), Some(Some("sofka".to_owned())));
        assert_eq!(rig.copied().as_deref(), Some(first));
        wait_out_the_guard();
        rig.answers(Choice::Once);
        assert_eq!(rig.copied().as_deref(), Some("second"));
    }

    /// Spec 0002, Clipboard: **Allow in this panel** copies this write
    /// and every later one of the pane, whatever program writes it,
    /// without another prompt. Nothing is written to the config.
    #[gpui::test]
    fn allow_in_this_panel_copies_later_writes_without_a_prompt(cx: &mut TestAppContext) {
        let mut rig = pane(ClipboardWrite::Ask, &[], cx);
        rig.writes("first", Some("sofka"));
        wait_out_the_guard();
        rig.answers(Choice::Pane);
        assert_eq!(rig.copied().as_deref(), Some("first"));
        assert!(!rig.prompts());
        for (text, program) in [("second", Some("sofka")), ("third", Some("vim"))] {
            rig.writes(text, program);
            assert_eq!(rig.copied().as_deref(), Some(text));
            assert!(!rig.prompts(), "{text}");
        }
        // A write whose program is still being looked up isn't held back
        // either: the pane's answer needs no name.
        rig.pane
            .update(rig.cx, |pane, cx| pane.clipboard_write("fourth", cx));
        assert_eq!(rig.copied().as_deref(), Some("fourth"));
        assert!(rig.told().is_empty(), "{:?}", rig.told());
    }

    /// Spec 0002, Clipboard: **Keep forbidden** drops this write, and the
    /// pane's later writes neither copy nor prompt, a listed program's
    /// included: a pane kept forbidden outranks the list.
    #[gpui::test]
    fn keep_forbidden_drops_the_write_and_ends_the_prompts_for_the_pane(cx: &mut TestAppContext) {
        let mut rig = pane(ClipboardWrite::Ask, &["k9s"], cx);
        rig.writes("first", Some("sofka"));
        wait_out_the_guard();
        rig.answers(Choice::Forbid);
        assert_eq!(rig.copied(), None);
        assert!(!rig.prompts());
        for program in [Some("sofka"), Some("vim"), Some("k9s"), None] {
            rig.writes("later", program);
            assert_eq!(rig.copied(), None, "{program:?}");
            assert!(!rig.prompts(), "{program:?}");
        }
        assert!(rig.told().is_empty(), "{:?}", rig.told());
    }

    /// Spec 0002, Clipboard: **Always allow this program** copies this
    /// write, tells the workspace the program's name for
    /// `clipboard_programs`, and applies to the answering pane at once:
    /// that program's later writes copy unasked, another program's still
    /// prompt.
    #[gpui::test]
    fn always_allow_this_program_copies_and_lists_the_program(cx: &mut TestAppContext) {
        let mut rig = pane(ClipboardWrite::Ask, &["k9s"], cx);
        rig.writes("first", Some("sofka"));
        wait_out_the_guard();
        rig.answers(Choice::Program);
        assert_eq!(rig.copied().as_deref(), Some("first"));
        assert_eq!(rig.told(), ["program sofka"]);
        assert!(!rig.prompts());

        rig.writes("second", Some("sofka"));
        assert_eq!(rig.copied().as_deref(), Some("second"));
        assert!(!rig.prompts());
        rig.writes("third", Some("k9s"));
        assert_eq!(rig.copied().as_deref(), Some("third"));

        rig.writes("fourth", Some("vim"));
        assert_eq!(rig.prompt(), Some(Some("vim".to_owned())));
        assert_eq!(rig.copied().as_deref(), Some("third"));
        assert_eq!(rig.told(), ["program sofka"]);
    }

    /// Spec 0002, Clipboard: **Always allow all programs** copies this
    /// write, tells the workspace to set `always`, and applies to the
    /// answering pane at once: every later write copies unasked.
    #[gpui::test]
    fn always_allow_all_programs_copies_and_sets_always(cx: &mut TestAppContext) {
        let mut rig = pane(ClipboardWrite::Ask, &[], cx);
        rig.writes("first", Some("sofka"));
        wait_out_the_guard();
        rig.answers(Choice::Everything);
        assert_eq!(rig.copied().as_deref(), Some("first"));
        assert_eq!(rig.told(), ["always"]);
        assert!(!rig.prompts());
        for (text, program) in [("second", Some("vim")), ("third", None)] {
            rig.writes(text, program);
            assert_eq!(rig.copied().as_deref(), Some(text));
            assert!(!rig.prompts(), "{text}");
        }
        assert_eq!(rig.told(), ["always"]);
    }

    /// Spec 0002, Clipboard: the prompt ignores clicks for its first
    /// 0.5 s, so a click meant for the terminal answers nothing: the
    /// request stays, nothing is copied and nothing is made lasting.
    /// After that the same click answers.
    #[gpui::test]
    fn a_click_in_the_prompts_first_half_second_answers_nothing(cx: &mut TestAppContext) {
        let choices = [
            Choice::Once,
            Choice::Pane,
            Choice::Program,
            Choice::Everything,
            Choice::Forbid,
        ];
        let mut rig = pane(ClipboardWrite::Ask, &[], cx);
        let shown = Instant::now();
        rig.writes("first", Some("sofka"));
        for choice in choices {
            rig.answers(choice);
        }
        std::thread::sleep(Duration::from_millis(250));
        for choice in choices {
            rig.answers(choice);
        }
        // Only where the clicks really came that early: a stalled test
        // machine proves nothing.
        if shown.elapsed() < Duration::from_millis(450) {
            assert_eq!(rig.prompt(), Some(Some("sofka".to_owned())));
            assert_eq!(rig.copied(), None);
            assert!(rig.told().is_empty(), "{:?}", rig.told());
        } else {
            eprintln!("the early clicks came late: only the late one is checked");
        }
        if rig.prompts() {
            wait_out_the_guard();
            rig.answers(Choice::Once);
            assert_eq!(rig.copied().as_deref(), Some("first"));
            assert!(!rig.prompts());
        }
    }

    /// Spec 0002, Clipboard: while a prompt is open, later writes from
    /// the pane are dropped without a second prompt: the answer is for
    /// the first write, and nothing waits behind it.
    #[gpui::test]
    fn a_write_behind_an_open_prompt_is_dropped(cx: &mut TestAppContext) {
        let mut rig = pane(ClipboardWrite::Ask, &[], cx);
        rig.writes("first", Some("sofka"));
        rig.writes("second", Some("sofka"));
        rig.writes("third", Some("vim"));
        assert_eq!(rig.prompt(), Some(Some("sofka".to_owned())));
        assert_eq!(rig.copied(), None);
        wait_out_the_guard();
        rig.answers(Choice::Once);
        assert_eq!(rig.copied().as_deref(), Some("first"));
        assert!(!rig.prompts(), "a second prompt opened");
        rig.cx.run_until_parked();
        assert_eq!(rig.copied().as_deref(), Some("first"));
    }

    /// Spec 0002, Clipboard: a write from behind an open prompt is
    /// dropped even when its program is a listed one ("later writes from
    /// that pane are dropped"), so it can't overtake the write the user
    /// is being asked about.
    #[gpui::test]
    fn a_listed_programs_write_behind_an_open_prompt_is_dropped_too(cx: &mut TestAppContext) {
        let mut rig = pane(ClipboardWrite::Ask, &["k9s"], cx);
        rig.writes("first", Some("vim"));
        rig.writes("second", Some("k9s"));
        assert_eq!(rig.prompt(), Some(Some("vim".to_owned())));
        assert_eq!(rig.copied(), None);
    }

    /// Spec 0002, Clipboard: under `ask`, a write by a program in
    /// `clipboard_programs` copies without a prompt.
    #[gpui::test]
    fn a_listed_programs_write_copies_without_a_prompt(cx: &mut TestAppContext) {
        let mut rig = pane(ClipboardWrite::Ask, &["sofka", "k9s"], cx);
        rig.writes("first", Some("k9s"));
        assert_eq!(rig.copied().as_deref(), Some("first"));
        assert!(!rig.prompts());
        rig.writes("second", Some("sofka"));
        assert_eq!(rig.copied().as_deref(), Some("second"));
        assert!(!rig.prompts());
        assert!(rig.told().is_empty(), "{:?}", rig.told());
    }

    /// Spec 0002, Clipboard: `never` drops every write without a prompt,
    /// a listed program's too.
    #[gpui::test]
    fn under_never_nothing_copies_and_no_prompt_opens(cx: &mut TestAppContext) {
        let mut rig = pane(ClipboardWrite::Never, &["sofka"], cx);
        for program in [Some("sofka"), Some("vim"), None] {
            rig.writes("rm -rf ~", program);
            assert_eq!(rig.copied(), None, "{program:?}");
            assert!(!rig.prompts(), "{program:?}");
        }
    }

    /// Spec 0002, Clipboard: `always` allows every program, at once and
    /// without a prompt, and still by the paste rules.
    #[gpui::test]
    fn under_always_a_write_copies_at_once(cx: &mut TestAppContext) {
        let mut rig = pane(ClipboardWrite::Always, &[], cx);
        // Before any look at the process list could answer.
        rig.pane
            .update(rig.cx, |pane, cx| pane.clipboard_write("fir\x1bst", cx));
        assert_eq!(rig.copied().as_deref(), Some("first"));
        rig.writes("second", None);
        assert_eq!(rig.copied().as_deref(), Some("second"));
        assert!(!rig.prompts());
    }

    /// Spec 0002, Clipboard: a write that is over 100 KiB, or has nothing
    /// left after cleaning, is dropped before anyone is asked, and under
    /// `always` it leaves the clipboard as it was.
    #[gpui::test]
    fn a_write_with_nothing_to_copy_opens_no_prompt(cx: &mut TestAppContext) {
        let over = "a".repeat(MAX_BYTES + 1);
        let mut rig = pane(ClipboardWrite::Ask, &[], cx);
        for text in [over.as_str(), "", "\x1b\x07"] {
            rig.writes(text, Some("sofka"));
            assert!(!rig.prompts(), "{} bytes", text.len());
            assert_eq!(rig.copied(), None);
        }
        rig.reloads(settings(ClipboardWrite::Always, &[]));
        rig.writes("kept", Some("sofka"));
        for text in [over.as_str(), "", "\x1b\x07"] {
            rig.writes(text, Some("sofka"));
            assert_eq!(rig.copied().as_deref(), Some("kept"), "{}", text.len());
        }
    }

    /// Spec 0002, Clipboard: a config reload that no longer says `ask`
    /// closes the prompt without copying, under `never`; a late click on
    /// the closed prompt copies nothing either.
    #[gpui::test]
    fn a_reload_to_never_closes_the_prompt_without_copying(cx: &mut TestAppContext) {
        let mut rig = pane(ClipboardWrite::Ask, &[], cx);
        rig.writes("first", Some("sofka"));
        assert!(rig.prompts());
        rig.reloads(settings(ClipboardWrite::Never, &[]));
        assert!(!rig.prompts());
        assert_eq!(rig.copied(), None);
        wait_out_the_guard();
        rig.answers(Choice::Once);
        assert_eq!(rig.copied(), None);
        rig.writes("second", Some("sofka"));
        assert_eq!(rig.copied(), None);
        assert!(!rig.prompts());
    }

    /// Spec 0002, Clipboard: a config reload to `always` closes the
    /// prompt without copying what it asked about; the program's next
    /// write goes through.
    #[gpui::test]
    fn a_reload_to_always_closes_the_prompt_without_copying(cx: &mut TestAppContext) {
        let mut rig = pane(ClipboardWrite::Ask, &[], cx);
        rig.writes("first", Some("sofka"));
        assert!(rig.prompts());
        rig.reloads(settings(ClipboardWrite::Always, &[]));
        assert!(!rig.prompts());
        assert_eq!(rig.copied(), None);
        wait_out_the_guard();
        rig.answers(Choice::Once);
        assert_eq!(rig.copied(), None);
        rig.writes("second", Some("sofka"));
        assert_eq!(rig.copied().as_deref(), Some("second"));
        assert!(!rig.prompts());
    }

    /// Spec 0002, Clipboard: only a reload that no longer says `ask`
    /// closes the prompt. One that still does, with another setting
    /// changed, leaves it open and answerable.
    #[gpui::test]
    fn a_reload_that_still_asks_keeps_the_prompt(cx: &mut TestAppContext) {
        let mut rig = pane(ClipboardWrite::Ask, &[], cx);
        rig.writes("first", Some("sofka"));
        let reloaded = PaneSettings {
            scrollback: 123,
            copy_on_select: true,
            ..settings(ClipboardWrite::Ask, &[])
        };
        rig.reloads(reloaded);
        assert_eq!(rig.prompt(), Some(Some("sofka".to_owned())));
        assert_eq!(rig.copied(), None);
        wait_out_the_guard();
        rig.answers(Choice::Once);
        assert_eq!(rig.copied().as_deref(), Some("first"));
    }

    /// Spec 0002, Clipboard: where no name can be read, as in a pane
    /// whose program isn't running, the prompt is for "A program in this
    /// pane" and has no per-program choice: nothing can be listed from
    /// it. The name comes from the look at the process list alone, never
    /// from what was written.
    #[gpui::test]
    fn a_write_without_a_readable_program_prompts_without_a_name(cx: &mut TestAppContext) {
        let mut rig = pane(ClipboardWrite::Ask, &["sofka"], cx);
        rig.pane
            .update(rig.cx, |pane, cx| pane.clipboard_write("sofka", cx));
        assert_eq!(rig.copied(), None);
        rig.cx.run_until_parked();
        assert_eq!(rig.prompt(), Some(None));
        assert_eq!(rig.copied(), None);
        rig.draw();
        wait_out_the_guard();
        rig.answers(Choice::Program);
        assert_eq!(rig.copied(), None);
        assert!(rig.told().is_empty(), "{:?}", rig.told());
    }

    /// A program that writes "primary" to the primary selection, then
    /// "hello" to the clipboard, both with OSC 52, and stays for a while:
    /// `sh` on Unix, `pwsh` on Windows, where the writes cross ConPTY.
    fn writer() -> Command {
        #[cfg(unix)]
        let (program, args) = (
            "sh",
            vec![
                "-c".to_owned(),
                concat!(
                    r"printf '\033]52;p;cHJpbWFyeQ==\a'; sleep 2; ",
                    r"printf '\033]52;c;aGVsbG8=\a'; sleep 30"
                )
                .to_owned(),
            ],
        );
        #[cfg(windows)]
        let (program, args) = (
            "pwsh",
            ["-NoProfile", "-NonInteractive", "-Command"]
                .map(String::from)
                .into_iter()
                .chain([concat!(
                    "[Console]::Write([char]27+']52;p;cHJpbWFyeQ=='+[char]7);Start-Sleep 2;",
                    "[Console]::Write([char]27+']52;c;aGVsbG8='+[char]7);Start-Sleep 30"
                )
                .to_owned()])
                .collect(),
        );
        Command {
            program: program.into(),
            args,
            env: BTreeMap::new(),
        }
    }

    /// Spec 0002, Clipboard, end to end: a running program's OSC 52
    /// write to `c` reaches the pane through the terminal's parser and
    /// opens the prompt, copying nothing by itself; its write to the
    /// primary selection before it is never honored. The prompt names
    /// the program as the OS does, and **Allow once** copies what was
    /// written.
    #[cfg(any(unix, windows))]
    #[gpui::test]
    fn a_running_programs_osc_52_write_opens_the_prompt(cx: &mut TestAppContext) {
        #[cfg(windows)]
        if !pty::on_path("pwsh.exe") {
            eprintln!("pwsh isn't on PATH: skipped");
            return;
        }
        // The program runs on a PTY thread of its own.
        cx.executor().allow_parking();
        let size = GridSize {
            cols: 80,
            rows: 24,
            cell_width: 8,
            cell_height: 16,
        };
        let command = writer();
        let timing = Arc::new(Timing::new(Instant::now()));
        let session = pty::spawn(&command, size, None, 100, false, timing);
        let start = Start::Started(session);
        let mut rig = pane_of(start, command, settings(ClipboardWrite::Ask, &[]), cx);
        let waiting = Instant::now();
        while !rig.prompts() && waiting.elapsed() < Duration::from_secs(60) {
            std::thread::sleep(Duration::from_millis(50));
            rig.cx.run_until_parked();
        }
        let prompt = rig.prompt();
        assert_eq!(rig.copied(), None);
        wait_out_the_guard();
        rig.answers(Choice::Once);
        let copied = rig.copied();
        rig.pane.update(rig.cx, |pane, _| pane.shutdown());
        assert!(prompt.is_some(), "no prompt for the program's write");
        assert_eq!(copied.as_deref(), Some("hello"));
        // The pane's first process is the program itself.
        if cfg!(windows) {
            assert_eq!(prompt, Some(Some("pwsh".to_owned())));
        }
    }
}
