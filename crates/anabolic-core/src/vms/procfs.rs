// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! What Linux says of itself in /proc, as the text it is.
//!
//! WSL shares the files of a running distribution with Windows, /proc
//! among them, so a distribution's processes can be read as Explorer
//! would read a folder: nothing is run in it. This file is only the
//! reading of that text; what opens the files is on Windows' side.

use std::collections::HashMap;
use std::time::Instant;

use super::{LinuxMachine, Pressure};

/// Linux counts a process's processor time in ticks of a hundredth of a
/// second wherever /proc is read, whatever the kernel's own clock is.
const TICKS: f64 = 100.0;
/// The longest command line kept of a process: it is another program's
/// words, and some are pages long.
const COMMAND: usize = 400;
/// The longest name kept of a process or a system.
const NAME: usize = 64;
/// How long a name the kernel keeps: one this long may be cut.
const KERNEL_NAME: usize = 15;
/// Between two readings closer than this the share is not worked out: a
/// tick is a hundredth of a second.
const APART: f64 = 0.2;
/// Between two readings further apart than this none is worked out
/// either: it would be of a time long past.
const STALE: f64 = 120.0;

/// Text of another program without what would break a line, and no longer
/// than `most` characters.
fn clean(text: &str, most: usize) -> String {
    let mut out: String = text
        .chars()
        .filter(|c| !c.is_control())
        .take(most + 1)
        .collect();
    if out.chars().count() > most {
        out = out.chars().take(most - 1).collect();
        out.push('\u{2026}');
    }
    out
}

/// A process as its /proc/<pid>/stat tells it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Stat {
    /// As the kernel keeps it: no more than 15 characters of it.
    pub name: String,
    pub parent: u32,
    /// The processor time it has had, in ticks.
    pub ticks: u64,
    pub threads: u32,
    /// When it started, in ticks since Linux did. With its number this
    /// tells a process from the next one to be given that number.
    pub started: u64,
    /// The pages it has in memory.
    pub pages: u64,
}

pub(crate) fn stat(text: &str) -> Option<Stat> {
    // The name stands in brackets and may hold anything, a bracket too
    // ("init(docker-des"): the last one closes it.
    let (open, close) = (text.find('(')?, text.rfind(')')?);
    let name = clean(text.get(open + 1..close)?, NAME);
    // After the name: the state, the parent, and so on; the numbers in
    // the comments are the fields' as proc(5) counts them.
    let mut rest = text.get(close + 1..)?.split_ascii_whitespace();
    let parent = rest.nth(1)?.parse().ok()?; // 4
    let user: u64 = rest.nth(9)?.parse().ok()?; // 14
    let kernel: u64 = rest.next()?.parse().ok()?; // 15
    let threads = rest.nth(4)?.parse().ok()?; // 20
    let started = rest.nth(1)?.parse().ok()?; // 22
    let pages: i64 = rest.nth(1)?.parse().ok()?; // 24
    Some(Stat {
        name,
        parent,
        ticks: user.saturating_add(kernel),
        threads,
        started,
        pages: pages.max(0) as u64,
    })
}

/// How large a page is, from one process's memory told both ways: in kB
/// (its status file) and in pages (its stat line). None where that does
/// not come to a size a page has.
pub(crate) fn page_size(status: &str, pages: u64) -> Option<u64> {
    let kb: u64 = status.lines().find_map(|line| {
        let mut parts = line.strip_prefix("VmRSS:")?.split_whitespace();
        let kb = parts.next()?.parse().ok()?;
        (parts.next() == Some("kB")).then_some(kb)
    })?;
    if pages == 0 || kb == 0 {
        return None;
    }
    // The two are read a moment apart, so the quotient is near a size,
    // not on it.
    let each = (kb as f64) * 1024.0 / (pages as f64);
    [4096u64, 16384, 65536]
        .into_iter()
        .find(|size| (each / *size as f64 - 1.0).abs() < 0.25)
}

/// A process's command line as /proc has it (each argument ended by a
/// zero byte): the first argument, and all of them in one line. None for
/// what has none: a zombie, a thread of the kernel.
pub(crate) fn command_line(bytes: &[u8]) -> Option<(String, String)> {
    let mut arguments = bytes
        .split(|b| *b == 0)
        .map(String::from_utf8_lossy)
        .collect::<Vec<_>>();
    while arguments.last().is_some_and(|a| a.is_empty()) {
        arguments.pop();
    }
    let first = clean(arguments.first()?, COMMAND);
    if first.is_empty() {
        return None;
    }
    Some((first, clean(&arguments.join(" "), COMMAND)))
}

/// What to call a process: the kernel's name for it, or the whole name of
/// its program where the kernel's is that name cut short.
pub(crate) fn full_name(name: &str, first_argument: Option<&str>) -> String {
    let file = first_argument
        .map(|path| path.rsplit('/').next().unwrap_or(path))
        .unwrap_or("");
    if name.len() >= KERNEL_NAME && file.len() > name.len() && file.starts_with(name) {
        clean(file, NAME)
    } else {
        name.to_string()
    }
}

/// The container a process runs in, from its cgroup file: the id Docker
/// (or containerd, or Podman) gave it, which names its group. None for a
/// process in none.
pub(crate) fn container_of(cgroup: &str) -> Option<String> {
    cgroup.lines().find_map(|line| {
        // "0::/docker/<id>", "5:memory:/system.slice/docker-<id>.scope".
        let path = line.splitn(3, ':').nth(2)?;
        path.split('/').find_map(|part| {
            let bytes = part.as_bytes();
            let hex = |b: &u8| b.is_ascii_digit() || (b'a'..=b'f').contains(b);
            let mut from = 0;
            while from + 64 <= bytes.len() {
                let run = bytes[from..].iter().take_while(|b| hex(b)).count();
                if run == 64 {
                    return Some(part[from..from + 64].to_string());
                }
                from += run.max(1);
            }
            None
        })
    })
}

/// What a system calls itself, from its os-release: "Ubuntu 24.04.5 LTS".
pub(crate) fn os_release(text: &str) -> Option<String> {
    let value = |key: &str| {
        text.lines().find_map(|line| {
            let value = line.trim().strip_prefix(key)?.strip_prefix('=')?.trim();
            let value = value
                .strip_prefix('"')
                .and_then(|v| v.strip_suffix('"'))
                .or_else(|| value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
                .unwrap_or(value);
            (!value.is_empty()).then(|| clean(value, NAME))
        })
    };
    value("PRETTY_NAME").or_else(|| {
        let name = value("NAME")?;
        Some(match value("VERSION") {
            Some(version) => clean(&format!("{name} {version}"), NAME),
            None => name,
        })
    })
}

/// /proc/loadavg: how many programs ran or waited to, over the last 1, 5
/// and 15 minutes.
pub(crate) fn load(text: &str) -> Option<[f32; 3]> {
    let mut parts = text.split_whitespace().map(|p| p.parse::<f32>().ok());
    let load = [parts.next()??, parts.next()??, parts.next()??];
    load.iter()
        .all(|l| l.is_finite() && *l >= 0.0)
        .then_some(load)
}

/// One of /proc/pressure's files: the share of the last 10 seconds, and of
/// the last minute, in which a program waited.
pub(crate) fn pressure(text: &str) -> Option<Pressure> {
    let line = text.lines().find(|l| l.starts_with("some "))?;
    let share = |key: &str| -> Option<f32> {
        line.split_whitespace()
            .find_map(|part| part.strip_prefix(key)?.strip_prefix('=')?.parse().ok())
            .filter(|share: &f32| share.is_finite())
            .map(|share| share.clamp(0.0, 100.0))
    };
    Some(Pressure {
        now: share("avg10")?,
        minute: share("avg60")?,
    })
}

/// How many processors Linux has, from /proc/stat: one line for each.
pub(crate) fn processors(text: &str) -> u32 {
    text.lines()
        .filter(|line| {
            line.strip_prefix("cpu")
                .and_then(|rest| rest.bytes().next())
                .is_some_and(|b| b.is_ascii_digit())
        })
        .count() as u32
}

/// What Linux says of its machine, from the files that say it; each may
/// be missing.
pub(crate) fn machine(
    kernel: Option<&str>,
    stat: Option<&str>,
    loadavg: Option<&str>,
    memory: Option<&str>,
    disk: Option<&str>,
) -> Option<LinuxMachine> {
    let machine = LinuxMachine {
        kernel: kernel
            .map(|k| clean(k.trim(), NAME))
            .filter(|k| !k.is_empty()),
        processors: stat.map_or(0, processors),
        load: loadavg.and_then(load),
        memory_pressure: memory.and_then(pressure),
        disk_pressure: disk.and_then(pressure),
    };
    (machine != LinuxMachine::default()).then_some(machine)
}

/// The process WSL runs for a program started from Windows, to carry
/// what it reads and writes: it is named "Relay(513)" after the process
/// it is there for. The number of that process, for one so named.
pub(crate) fn relay_of(name: &str) -> Option<u32> {
    name.strip_prefix("Relay(")?.strip_suffix(')')?.parse().ok()
}

/// What is kept of a process from one reading to the next.
#[derive(Clone, Debug)]
struct Seen {
    started: u64,
    ticks: u64,
    at: Instant,
    /// The share it was last told to have had.
    told: Option<f32>,
    /// The first argument and the whole line; the outer None until it was
    /// asked for.
    command: Option<Option<(String, String)>>,
    /// The outer None until it was asked for.
    container: Option<Option<String>>,
}

/// The processes of one distribution as the last reading left them: what
/// the next one is held against for the processor time used in between,
/// and what is asked of a process only once.
#[derive(Debug, Default)]
pub(crate) struct Processes {
    seen: HashMap<u32, Seen>,
    /// How large a page is there, once it is known.
    pub page: Option<u64>,
}

impl Processes {
    /// Takes a process's line as read at `at`: says what share of the
    /// `processors` it had since the line before, and keeps this one.
    /// None at a process's first reading.
    pub(crate) fn take(
        &mut self,
        pid: u32,
        stat: &Stat,
        at: Instant,
        processors: u32,
    ) -> Option<f32> {
        match self.seen.get_mut(&pid) {
            Some(seen) if seen.started == stat.started => {
                let apart = at.saturating_duration_since(seen.at).as_secs_f64();
                // Lines closer than that are held against the older one,
                // and tell what that one told.
                if apart < APART {
                    return seen.told;
                }
                // What it used over minutes is not what it uses now.
                let cpu = (apart <= STALE && processors > 0).then(|| {
                    let used = stat.ticks.saturating_sub(seen.ticks) as f64 / TICKS;
                    (used / apart / f64::from(processors) * 100.0).clamp(0.0, 100.0) as f32
                });
                seen.ticks = stat.ticks;
                seen.at = at;
                seen.told = cpu;
                cpu
            }
            _ => {
                self.seen.insert(
                    pid,
                    Seen {
                        started: stat.started,
                        ticks: stat.ticks,
                        at,
                        told: None,
                        command: None,
                        container: None,
                    },
                );
                None
            }
        }
    }

    /// Whether a process's container still has to be asked for.
    pub(crate) fn wants_container(&self, pid: u32) -> bool {
        self.seen.get(&pid).is_some_and(|s| s.container.is_none())
    }

    /// Whether a process's command line still has to be asked for.
    pub(crate) fn wants_command(&self, pid: u32) -> bool {
        self.seen.get(&pid).is_some_and(|s| s.command.is_none())
    }

    pub(crate) fn set_container(&mut self, pid: u32, container: Option<String>) {
        if let Some(seen) = self.seen.get_mut(&pid) {
            seen.container = Some(container);
        }
    }

    pub(crate) fn set_command(&mut self, pid: u32, command: Option<(String, String)>) {
        if let Some(seen) = self.seen.get_mut(&pid) {
            seen.command = Some(command);
        }
    }

    pub(crate) fn container(&self, pid: u32) -> Option<&str> {
        self.seen.get(&pid)?.container.as_ref()?.as_deref()
    }

    /// The first argument of a process and its whole command line.
    pub(crate) fn command(&self, pid: u32) -> Option<(&str, &str)> {
        let (first, all) = self.seen.get(&pid)?.command.as_ref()?.as_ref()?;
        Some((first, all))
    }

    /// Forgets the processes that are not among `pids`: they have ended.
    pub(crate) fn keep(&mut self, pids: &[u32]) {
        let alive: std::collections::HashSet<u32> = pids.iter().copied().collect();
        self.seen.retain(|pid, _| alive.contains(pid));
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn reads_a_processs_line() {
        // As a WSL distribution's /proc had them.
        let line = "1748 (server) S 1747 1748 1748 34821 1748 4194560 4092 0 7 0 475 307 0 0 \
                    20 0 14 0 569367 1287831552 6374 18446744073709551615 4194304 15608465 \
                    140733448620080 0 0 0 0 0 2143420159 0 0 0 17 17 0 0 0 0 ";
        assert_eq!(
            stat(line),
            Some(Stat {
                name: "server".into(),
                parent: 1747,
                ticks: 475 + 307,
                threads: 14,
                started: 569_367,
                pages: 6374,
            })
        );
        // A name with a bracket in it, and one with spaces.
        let init = "1 (init(docker-des) S 0 0 0 0 -1 4194560 215 487 0 19 0 6 0 0 20 0 2 0 \
                    1763 3133440 512 18446744073709551615 2879024";
        let read = stat(init).expect("reads");
        assert_eq!(
            (read.name.as_str(), read.parent, read.ticks),
            ("init(docker-des", 0, 6)
        );
        assert_eq!((read.threads, read.started, read.pages), (2, 1763, 512));
        let spaced = "77 (Web Content) R 1 77 77 0 -1 0 0 0 0 0 10 5 0 0 20 0 3 0 900 1 250 1";
        assert_eq!(stat(spaced).expect("reads").name, "Web Content");
        // Cut short, or not a line of this kind.
        assert_eq!(stat("1748 (server) S 1747 1748"), None);
        assert_eq!(stat("MemTotal: 1 kB"), None);
        assert_eq!(stat(""), None);
    }

    #[test]
    fn a_pages_size_comes_from_one_process_told_both_ways() {
        let status = "Name:\tsystemd\nVmPeak:\t   23000 kB\nVmRSS:\t   12800 kB\nThreads:\t1\n";
        assert_eq!(page_size(status, 3200), Some(4096));
        // Read a moment apart: near enough.
        assert_eq!(page_size(status, 3150), Some(4096));
        assert_eq!(page_size(status, 800), Some(16384));
        assert_eq!(page_size(status, 200), Some(65536));
        // Nothing a page is, or nothing told.
        assert_eq!(page_size(status, 12_800), None);
        assert_eq!(page_size(status, 0), None);
        assert_eq!(page_size("Name:\tkthreadd\n", 10), None);
    }

    #[test]
    fn a_command_line_is_put_in_one_line() {
        assert_eq!(
            command_line(b"/usr/lib/systemd/systemd\0--system\0--deserialize=100\0"),
            Some((
                "/usr/lib/systemd/systemd".to_string(),
                "/usr/lib/systemd/systemd --system --deserialize=100".to_string()
            ))
        );
        assert_eq!(
            command_line(b"/init\0"),
            Some(("/init".to_string(), "/init".to_string()))
        );
        // A program that wrote its own over it, with no zero bytes.
        assert_eq!(
            command_line(b"postgres: writer process"),
            Some((
                "postgres: writer process".to_string(),
                "postgres: writer process".to_string()
            ))
        );
        // A zombie, a thread of the kernel.
        assert_eq!(command_line(b""), None);
        assert_eq!(command_line(b"\0\0"), None);
        // A line that would break one is kept in one, and a long one cut.
        let (_, all) = command_line(b"sh\0-c\0echo a\nb\0").expect("reads");
        assert_eq!(all, "sh -c echo ab");
        let long = vec![b'x'; 5000];
        let (first, all) = command_line(&long).expect("reads");
        assert_eq!(first.chars().count(), COMMAND);
        assert!(all.ends_with('\u{2026}'));
    }

    #[test]
    fn a_name_the_kernel_cut_is_told_whole() {
        assert_eq!(
            full_name(
                "docker-desktop-",
                Some("/usr/local/bin/docker-desktop-user-distro")
            ),
            "docker-desktop-user-distro"
        );
        // Not cut, or a name the program gave itself.
        assert_eq!(
            full_name("chrome", Some("/opt/google/chrome/chrome")),
            "chrome"
        );
        assert_eq!(
            full_name("unattended-upgr", Some("/usr/bin/python3")),
            "unattended-upgr"
        );
        assert_eq!(full_name("kworker/0:1", None), "kworker/0:1");
    }

    #[test]
    fn a_cgroup_names_the_container() {
        let id = "e4c8384c6e89d3da7c905626530ff6104b77a0be9263e6732e301f0b96c3d840";
        assert_eq!(
            container_of(&format!("0::/docker/{id}\n")).as_deref(),
            Some(id)
        );
        // As systemd names the group, and as the first kind of cgroups
        // lists one line for each controller.
        assert_eq!(
            container_of(&format!("0::/system.slice/docker-{id}.scope\n")).as_deref(),
            Some(id)
        );
        assert_eq!(
            container_of(&format!(
                "12:pids:/docker/{id}\n11:memory:/docker/{id}\n0::/docker/{id}\n"
            ))
            .as_deref(),
            Some(id)
        );
        // One started in a container that is in a container: the outer
        // one is the one the engine here knows.
        let inner = "1".repeat(64);
        assert_eq!(
            container_of(&format!("0::/docker/{id}/docker/{inner}\n")).as_deref(),
            Some(id)
        );
        // In none: a service, a session, the root.
        assert_eq!(container_of("0::/init.scope\n"), None);
        assert_eq!(container_of("0::/\n"), None);
        assert_eq!(
            container_of("0::/user.slice/user-1000.slice/session-3.scope\n"),
            None
        );
        // Not an id: too short, too long, not hex.
        assert_eq!(container_of(&format!("0::/docker/{}\n", &id[..63])), None);
        assert_eq!(container_of(&format!("0::/docker/{id}a\n")), None);
        assert_eq!(
            container_of(&format!("0::/docker/{}\n", "g".repeat(64))),
            None
        );
        assert_eq!(container_of(""), None);
    }

    #[test]
    fn a_system_says_what_it_is() {
        let ubuntu = "PRETTY_NAME=\"Ubuntu 24.04.5 LTS\"\nNAME=\"Ubuntu\"\nVERSION_ID=\"24.04\"\n\
                      VERSION=\"24.04.5 LTS (Noble Numbat)\"\nID=ubuntu\n";
        assert_eq!(os_release(ubuntu).as_deref(), Some("Ubuntu 24.04.5 LTS"));
        assert_eq!(
            os_release("PRETTY_NAME=\"Docker Desktop\"\n").as_deref(),
            Some("Docker Desktop")
        );
        // Without the name made for showing, and without quotes.
        assert_eq!(
            os_release("NAME=Alpine\nVERSION=3.20\n").as_deref(),
            Some("Alpine 3.20")
        );
        assert_eq!(
            os_release("NAME='Arch Linux'\n").as_deref(),
            Some("Arch Linux")
        );
        assert_eq!(os_release("ID=void\n"), None);
        assert_eq!(os_release(""), None);
    }

    #[test]
    fn reads_load_pressure_and_processors() {
        assert_eq!(
            load("2.44 2.35 2.15 3/1159 13021\n"),
            Some([2.44, 2.35, 2.15])
        );
        assert_eq!(load("2.44 2.35\n"), None);
        assert_eq!(load("a b c\n"), None);
        let waited = "some avg10=12.50 avg60=3.10 avg300=0.70 total=617312\n\
                      full avg10=4.00 avg60=1.00 avg300=0.20 total=610892\n";
        assert_eq!(
            pressure(waited),
            Some(Pressure {
                now: 12.5,
                minute: 3.1
            })
        );
        // Processors have no "full" line; one without "some" says nothing.
        assert_eq!(
            pressure("some avg10=0.00 avg60=0.00 avg300=0.00 total=1\n"),
            Some(Pressure {
                now: 0.0,
                minute: 0.0
            })
        );
        assert_eq!(pressure("full avg10=4.00 avg60=1.00\n"), None);
        assert_eq!(pressure(""), None);
        let stat = "cpu  20788540 753 3269727 325617549 209877 0 564461 0 0 0\n\
                    cpu0 1 2 3 4 5 6 7 8 9 10\ncpu1 1 2 3 4 5 6 7 8 9 10\n\
                    cpu10 1 2 3 4 5 6 7 8 9 10\nintr 5 4 3\nctxt 7\n";
        assert_eq!(processors(stat), 3);
        assert_eq!(processors(""), 0);
    }

    #[test]
    fn the_machine_is_what_its_files_say() {
        let read = machine(
            Some("6.6.87.2-microsoft-standard-WSL2\n"),
            Some("cpu  1 2 3 4\ncpu0 1 2 3 4\ncpu1 1 2 3 4\n"),
            Some("0.50 0.40 0.30 1/200 99\n"),
            Some("some avg10=0.00 avg60=0.00 avg300=0.00 total=1\n"),
            None,
        )
        .expect("something was said");
        assert_eq!(
            read.kernel.as_deref(),
            Some("6.6.87.2-microsoft-standard-WSL2")
        );
        assert_eq!(read.processors, 2);
        assert_eq!(read.load, Some([0.5, 0.4, 0.3]));
        assert!(read.memory_pressure.is_some());
        assert_eq!(read.disk_pressure, None);
        // Nothing read is nothing said.
        assert_eq!(machine(None, None, None, None, None), None);
        assert_eq!(machine(Some("\n"), Some(""), Some(""), None, None), None);
    }

    #[test]
    fn processor_time_is_a_share_between_two_readings() {
        let line = |ticks: u64, started: u64| Stat {
            name: "worker".into(),
            parent: 1,
            ticks,
            threads: 1,
            started,
            pages: 10,
        };
        let mut kept = Processes::default();
        let t0 = Instant::now();
        // The first reading has nothing to be held against.
        assert_eq!(kept.take(7, &line(1000, 50), t0, 4), None);
        // 200 ticks are two seconds of one processor: over ten seconds on
        // four of them, a twentieth.
        let cpu = kept
            .take(7, &line(1200, 50), t0 + Duration::from_secs(10), 4)
            .expect("a share");
        assert!((cpu - 5.0).abs() < 0.01, "{cpu}");
        // From there on: nothing used is none.
        assert_eq!(
            kept.take(7, &line(1200, 50), t0 + Duration::from_secs(20), 4),
            Some(0.0)
        );
        // Readings too close tell what the one before told, and the
        // older one stays the one held against.
        assert_eq!(
            kept.take(7, &line(1210, 50), t0 + Duration::from_millis(20_050), 4),
            Some(0.0)
        );
        let cpu = kept
            .take(7, &line(1300, 50), t0 + Duration::from_secs(21), 4)
            .expect("a share");
        assert!((cpu - 25.0).abs() < 0.01, "{cpu}");
        // Readings minutes apart say nothing of now; the next counts
        // from the later one.
        assert_eq!(
            kept.take(7, &line(9000, 50), t0 + Duration::from_secs(400), 4),
            None
        );
        let cpu = kept
            .take(7, &line(9200, 50), t0 + Duration::from_secs(410), 4)
            .expect("a share");
        assert!((cpu - 5.0).abs() < 0.01, "{cpu}");
        let t0 = t0 + Duration::from_secs(400);
        // Another process was given the number: nothing to compare.
        assert_eq!(
            kept.take(7, &line(5, 9000), t0 + Duration::from_secs(30), 4),
            None
        );
        assert_eq!(relay_of("Relay(513)"), Some(513));
        assert_eq!(relay_of("Relay"), None);
        assert_eq!(relay_of("Relay(x)"), None);
        assert_eq!(relay_of("SessionLeader"), None);
        // More than there is cannot be: a clock that jumped.
        assert_eq!(
            kept.take(7, &line(100_000, 9000), t0 + Duration::from_secs(31), 4),
            Some(100.0)
        );
    }

    #[test]
    fn what_is_asked_once_is_kept_with_the_process() {
        let line = Stat {
            name: "chrome".into(),
            parent: 1,
            ticks: 1,
            threads: 1,
            started: 5,
            pages: 1,
        };
        let mut kept = Processes::default();
        let now = Instant::now();
        // Not known of: nothing to ask.
        assert!(!kept.wants_container(3) && !kept.wants_command(3));
        kept.take(3, &line, now, 1);
        assert!(kept.wants_container(3) && kept.wants_command(3));
        kept.set_container(3, Some("abc".into()));
        kept.set_command(3, None);
        assert!(!kept.wants_container(3) && !kept.wants_command(3));
        assert_eq!(kept.container(3), Some("abc"));
        assert_eq!(kept.command(3), None);
        kept.set_command(3, Some(("/bin/chrome".into(), "/bin/chrome --x".into())));
        assert_eq!(kept.command(3), Some(("/bin/chrome", "/bin/chrome --x")));
        // Still there at the next reading.
        kept.take(3, &line, now + Duration::from_secs(5), 1);
        assert_eq!(kept.container(3), Some("abc"));
        // Its number given to another: asked anew.
        kept.take(
            3,
            &Stat {
                started: 6,
                ..line.clone()
            },
            now,
            1,
        );
        assert!(kept.wants_container(3));
        assert_eq!(kept.container(3), None);
        // Ended: forgotten.
        kept.take(4, &line, now, 1);
        kept.keep(&[4]);
        assert!(!kept.wants_command(3));
        assert!(kept.wants_command(4));
    }
}
