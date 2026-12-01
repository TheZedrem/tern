//! Which program runs in a pane right now (spec 0002, Clipboard): the name
//! a clipboard prompt shows and `clipboard_programs` lists. It comes from
//! the OS's process list, never from the pane's output, so output can't
//! choose it. Both lookups read the process list: call them off the UI
//! thread.

use crate::config::program_name;

/// The program in the foreground of the terminal whose first process is
/// `root`, as [`program_name`] writes it. `None` where it can't be told:
/// the process is gone, its name isn't a plain one, or the platform has
/// no lookup.
pub fn program(root: u32) -> Option<String> {
    program_name(&name(root)?)
}

/// On Linux the terminal itself knows its foreground process group; the
/// name is that group's leader's.
#[cfg(target_os = "linux")]
fn name(root: u32) -> Option<String> {
    let stat = std::fs::read_to_string(format!("/proc/{root}/stat")).ok()?;
    let group = foreground_group(&stat)?;
    let name = std::fs::read_to_string(format!("/proc/{group}/comm")).ok()?;
    Some(name.trim_end().to_owned())
}

/// The foreground process group in a `/proc/<pid>/stat` line: the sixth
/// field after the program's name, which is in brackets and may itself
/// hold spaces and brackets.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn foreground_group(stat: &str) -> Option<u32> {
    let after_name = &stat[stat.rfind(')')? + 1..];
    let group: i32 = after_name.split_ascii_whitespace().nth(5)?.parse().ok()?;
    u32::try_from(group).ok().filter(|group| *group > 0)
}

/// ConPTY has no foreground process group, so on Windows the name is a
/// best guess: the process the pane's tree leads to, see [`newest_leaf`].
#[cfg(windows)]
fn name(root: u32) -> Option<String> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };

    let mut processes = Vec::new();
    // SAFETY: the snapshot handle is checked, used only here and closed;
    // `entry` is a plain struct whose size field is set as the API asks.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(snapshot, &mut entry) != 0;
        while more {
            let name = &entry.szExeFile;
            let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
            processes.push((
                entry.th32ProcessID,
                entry.th32ParentProcessID,
                String::from_utf16_lossy(&name[..len]),
            ));
            more = Process32NextW(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
    }
    let parents: Vec<(u32, u32)> = processes
        .iter()
        .map(|(pid, parent, _)| (*pid, *parent))
        .collect();
    let leaf = newest_leaf(root, &parents, started)?;
    processes
        .into_iter()
        .find(|(pid, ..)| *pid == leaf)
        .map(|(.., name)| name)
}

/// When process `pid` started, in the OS's own ticks. `None` for a
/// process this user may not ask about.
#[cfg(windows)]
fn started(pid: u32) -> Option<u64> {
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME};
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: the process handle is checked, used only here and closed;
    // the four out-parameters are plain structs that live past the call.
    let read = unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let read = GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user);
        CloseHandle(process);
        read != 0
    };
    read.then(|| u64::from(created.dwHighDateTime) << 32 | u64::from(created.dwLowDateTime))
}

#[cfg(not(any(target_os = "linux", windows)))]
fn name(_: u32) -> Option<String> {
    None
}

/// The process the tree under `root` leads to: from `root` down, each
/// time to the child that started last, which is what a shell's
/// foreground program is. `parents` is every process with its parent. A
/// child counts only if it started no earlier than its parent, because a
/// process ID is reused after its process ends and an old process may
/// still name it as its parent. `None` when `root` is gone.
#[cfg_attr(not(windows), allow(dead_code))]
fn newest_leaf(
    root: u32,
    parents: &[(u32, u32)],
    started: impl Fn(u32) -> Option<u64>,
) -> Option<u32> {
    let mut at = (root, started(root)?);
    // Bounded: no real tree is this deep.
    for _ in 0..64 {
        let newest = parents
            .iter()
            .filter(|(pid, parent)| *parent == at.0 && *pid != at.0)
            .filter_map(|(pid, _)| Some((*pid, started(*pid)?)))
            .filter(|(_, time)| *time >= at.1)
            .max_by_key(|(_, time)| *time);
        match newest {
            Some(child) => at = child,
            None => break,
        }
    }
    Some(at.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// A `/proc/<pid>/stat` line of process 4242 named `name`, in a
    /// terminal whose foreground process group is `group`.
    fn stat(name: &str, group: i64) -> String {
        format!(
            "4242 ({name}) S 4100 4242 4242 34817 {group} 4194304 1523 0 0 0 4 2 0 0 20 0 1 0 \
             8812345 11468800 1370 18446744073709551615 1 1 0 0 0 0 65536 3670020 1266777851 \
             0 0 0 17 5 0 0 0 0 0 0 0 0 0 0 0 0 0\n"
        )
    }

    /// Spec 0002, Clipboard: on Linux the program is the leader of the
    /// terminal's foreground process group, which the shell's
    /// `/proc/<pid>/stat` line names in its eighth field.
    #[test]
    fn the_foreground_group_is_read_from_a_stat_line() {
        assert_eq!(foreground_group(&stat("bash", 5678)), Some(5678));
        // The shell itself is in the foreground at its prompt.
        assert_eq!(foreground_group(&stat("zsh", 4242)), Some(4242));
        assert_eq!(foreground_group(&stat("fish", 4_194_304)), Some(4_194_304));
    }

    /// Spec 0002, Clipboard: the name comes from the OS, never from what
    /// a program chose to look like. A process name with spaces and
    /// brackets in it, even one shaped like the fields that follow,
    /// doesn't move the field that is read.
    #[test]
    fn a_process_name_with_spaces_and_brackets_does_not_shift_the_fields() {
        for name in [
            "tmux: server",
            "Web Content",
            "a) b) c)",
            "(sd-pam)",
            "x) S 1 2 3 4 31337 6",
            ")",
            "",
        ] {
            assert_eq!(foreground_group(&stat(name, 5678)), Some(5678), "{name:?}");
        }
    }

    /// Spec 0002, Clipboard: where no name can be read there is none. A
    /// process without a terminal reports -1, and 0 is no process group.
    #[test]
    fn a_process_without_a_foreground_group_has_none() {
        assert_eq!(foreground_group(&stat("cron", -1)), None);
        assert_eq!(foreground_group(&stat("init", 0)), None);
    }

    /// Spec 0002, Clipboard: a stat line that is cut short or isn't one
    /// names no group; it never panics.
    #[test]
    fn a_stat_line_that_is_not_one_has_no_group() {
        for line in [
            "",
            "4242",
            "4242 (bash",
            "4242 (bash)",
            "4242 (bash) S 4100 4242 4242 34817",
            "4242 (bash) S 4100 4242 4242 34817 many",
            "4242 (bash) S 4100 4242 4242 34817 99999999999999999999",
        ] {
            assert_eq!(foreground_group(line), None, "{line:?}");
        }
    }

    /// The leaf under `root` when each process started at the tick
    /// `started` gives it; one without a tick can't be asked about.
    fn leaf(root: u32, parents: &[(u32, u32)], started: &[(u32, u64)]) -> Option<u32> {
        let started: HashMap<u32, u64> = started.iter().copied().collect();
        newest_leaf(root, parents, |pid| started.get(&pid).copied())
    }

    /// Spec 0002, Clipboard: on Windows the name is a best guess: from
    /// the pane's first process down, each time the child that started
    /// last. A pane whose shell runs nothing is named as its shell.
    #[test]
    fn the_leaf_is_found_through_the_newest_child_at_each_level() {
        // A shell (1) that ran `git` (2) earlier, which left a helper (6)
        // behind, and now runs a pager (3) with two children (4, 5).
        let parents = [(1, 0), (2, 1), (3, 1), (4, 3), (5, 3), (6, 2), (9, 8)];
        let started = [
            (1, 10),
            (2, 20),
            (3, 30),
            (4, 40),
            (5, 35),
            (6, 100),
            (9, 200),
        ];
        assert_eq!(leaf(1, &parents, &started), Some(4));
        // From further down, and from a process without children.
        assert_eq!(leaf(2, &parents, &started), Some(6));
        assert_eq!(leaf(3, &parents, &started), Some(4));
        assert_eq!(leaf(4, &parents, &started), Some(4));
        // A shell alone.
        assert_eq!(leaf(1, &[(1, 0)], &[(1, 10)]), Some(1));
        assert_eq!(leaf(1, &[], &[(1, 10)]), Some(1));
    }

    /// Spec 0002, Clipboard: the order processes are listed in doesn't
    /// choose the program, only when each child started.
    #[test]
    fn the_newest_child_wins_wherever_it_is_listed() {
        let started = [(1, 10), (2, 20), (3, 30), (4, 25)];
        for parents in [
            [(2, 1), (3, 1), (4, 1)],
            [(3, 1), (2, 1), (4, 1)],
            [(4, 1), (2, 1), (3, 1)],
        ] {
            assert_eq!(leaf(1, &parents, &started), Some(3), "{parents:?}");
        }
    }

    /// Spec 0002, Clipboard: a process ID is reused once its process
    /// ends, so an old process can name the pane's as its parent without
    /// being its child. A "child" that started before its parent is
    /// never the pane's program.
    #[test]
    fn a_child_older_than_its_parent_is_not_its_child() {
        let parents = [(2, 1), (3, 1), (4, 2)];
        // 2 was there before the shell (1) got its process ID.
        let started = [(1, 50), (2, 10), (3, 60), (4, 70)];
        assert_eq!(leaf(1, &parents, &started), Some(3));
        // With nothing else under it, the shell is the leaf.
        assert_eq!(leaf(1, &[(2, 1), (4, 2)], &started), Some(1));
        // The same holds further down the tree.
        let deep = [(1, 10), (3, 60), (5, 40)];
        assert_eq!(leaf(1, &[(3, 1), (5, 3)], &deep), Some(3));
    }

    /// Spec 0002, Clipboard: a child whose start can't be read (another
    /// user's process, or one that just ended) is never followed, however
    /// it is listed.
    #[test]
    fn a_child_whose_start_is_unknown_is_not_followed() {
        let parents = [(2, 1), (3, 1), (4, 3)];
        assert_eq!(leaf(1, &parents, &[(1, 10), (2, 20)]), Some(2));
        assert_eq!(leaf(1, &parents, &[(1, 10)]), Some(1));
        // What hangs under such a child isn't reached either.
        assert_eq!(leaf(1, &parents, &[(1, 10), (2, 20), (4, 90)]), Some(2));
    }

    /// Spec 0002, Clipboard: process IDs that name each other as parents,
    /// as reuse can leave them, end the walk instead of hanging it.
    #[test]
    fn a_loop_of_parents_ends_the_walk() {
        // A process listed as its own parent, as the system's first is.
        assert_eq!(leaf(0, &[(0, 0)], &[(0, 5)]), Some(0));
        assert_eq!(leaf(5, &[(5, 5), (6, 5)], &[(5, 5), (6, 9)]), Some(6));
        // Two and three that started in the same tick and name each
        // other: the walk ends on one of them.
        let pair = leaf(5, &[(5, 6), (6, 5)], &[(5, 7), (6, 7)]);
        assert!(matches!(pair, Some(5 | 6)), "{pair:?}");
        let ring = leaf(1, &[(1, 3), (2, 1), (3, 2)], &[(1, 7), (2, 7), (3, 7)]);
        assert!(matches!(ring, Some(1..=3)), "{ring:?}");
        // A loop below the root that time rules out is never entered.
        let below = [(2, 1), (3, 2), (2, 3)];
        assert_eq!(leaf(1, &below, &[(1, 10), (2, 20), (3, 30)]), Some(3));
    }

    /// Spec 0002, Clipboard: where no name can be read there is none: a
    /// pane whose first process is gone has no program, whatever still
    /// names its process ID as a parent.
    #[test]
    fn a_root_that_is_gone_has_no_leaf() {
        assert_eq!(leaf(1, &[], &[]), None);
        assert_eq!(leaf(1, &[(2, 1), (3, 2)], &[(2, 20), (3, 30)]), None);
    }

    /// Spec 0002, Clipboard: a process ID nothing runs under names no
    /// program.
    #[test]
    fn a_process_id_that_is_not_running_names_no_program() {
        // Process IDs are multiples of four on Windows, and far below
        // this on Linux.
        assert_eq!(program(u32::MAX - 2), None);
    }

    /// A `cmd.exe` running `line`, with an input that stays open so
    /// `pause` waits, and no window of its own.
    #[cfg(windows)]
    fn cmd(line: &str) -> std::process::Child {
        use std::process::{Command, Stdio};

        Command::new("cmd.exe")
            .args(["/d", "/c", line])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("cmd.exe starts")
    }

    /// Asks for the program under `root` until it is `expected`, for a
    /// few seconds; the last answer either way.
    #[cfg(windows)]
    fn program_becomes(root: u32, expected: &str) -> Option<String> {
        let waiting = std::time::Instant::now();
        loop {
            let found = program(root);
            let late = waiting.elapsed() > std::time::Duration::from_secs(20);
            if found.as_deref() == Some(expected) || late {
                return found;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    /// Spec 0002, Clipboard, on Windows with real processes: a shell that
    /// runs nothing but its own built-in is named as the shell, in
    /// lowercase without `.exe`; one that runs a program is named as that
    /// program, the child it started; and once the shell is gone its
    /// process ID names nothing.
    #[cfg(windows)]
    #[test]
    fn a_real_shell_is_named_as_the_program_it_runs_or_as_itself() {
        // `pause` is cmd's own: it waits on the input this test holds.
        let mut alone = cmd("pause");
        let named_alone = program_becomes(alone.id(), "cmd");
        // `ping` is a program of its own, ending by itself after a few
        // seconds.
        let mut running = cmd("ping -n 6 127.0.0.1");
        let named_running = program_becomes(running.id(), "ping");
        let _ = alone.kill();
        let _ = running.kill();
        let _ = alone.wait();
        let _ = running.wait();
        assert_eq!(named_alone.as_deref(), Some("cmd"));
        assert_eq!(named_running.as_deref(), Some("ping"));
        // The handle this test still holds keeps the ID from being
        // reused.
        assert_eq!(program(alone.id()), None);
    }
}
