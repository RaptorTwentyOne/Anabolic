// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! What a running distribution of WSL shares with Windows.
//!
//! WSL serves a running distribution's files at \\wsl$\<name>, /proc among
//! them. They are read here as Explorer would read them: nothing is run
//! in the distribution. Three things are minded throughout:
//!
//! - Asking a distribution that does not run for a file starts it. Only
//!   those WSL has just listed as running are asked, in one go right
//!   after that list, and the go ends at the first file that takes long:
//!   that is what a distribution going down, or one being started by the
//!   asking, looks like.
//! - Reading a distribution's files counts for WSL as using it. WSL stops
//!   a distribution a few seconds after the last program started from
//!   Windows has ended in it, but not while Windows has its share open,
//!   and Windows keeps a share open for some ten seconds after the last
//!   file was read; WSL then tries again a minute later. Read every few
//!   seconds, a distribution would run for as long as someone looked at
//!   it. So one is read freely only while a program started from Windows
//!   runs in it (WSL has a process named Relay for each), and otherwise
//!   once and then not for a minute and a half: WSL's next try finds the
//!   share closed, and the distribution stops a minute late at worst.
//! - A share that does not answer holds whoever asks. So one thread asks,
//!   whoever wants the answer waits a set time for it and goes on with
//!   the answer before, and nothing more is asked until that thread is
//!   back.

use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use windows::Win32::Storage::FileSystem::{GetCompressedFileSizeW, GetDiskFreeSpaceExW};
use windows::core::PCWSTR;

use super::procfs::{self, Processes};
use super::{DiskFile, LinuxMachine, LinuxMemory, LinuxProcess, linux_memory, share_name};

/// How long a reading of the machine's own figures is waited for.
const LINUX_TIME: Duration = Duration::from_secs(2);
/// How long that reading is kept. Looking at a machine is no reason to
/// keep its share busy.
const LINUX_EVERY: Duration = Duration::from_secs(30);
/// How long a distribution in which nothing started from Windows runs is
/// left alone after it was read. WSL tries to stop it again a minute
/// after a try that found its share open, and Windows keeps the share
/// open some ten seconds after a reading: both, and room besides.
const REST: Duration = Duration::from_secs(90);
/// How long what a distribution has in use on its disk is taken as told.
const USED_EVERY: Duration = Duration::from_secs(30);
/// How long a reading with the processes is waited for, and how long it
/// works at most: what it has not read by then is counted, not read.
const PROCESSES_TIME: Duration = Duration::from_secs(3);
const PROCESSES_WORK: Duration = Duration::from_millis(1800);
/// The most processes read of one distribution.
const PROCESSES: usize = 2000;
/// The most programs named as keeping a distribution running.
const KEPT_BY: usize = 24;
/// A file of /proc takes a few milliseconds. One that takes this long is
/// the share not answering as a running distribution's does.
const SLOW: Duration = Duration::from_millis(400);
/// How long the share is left alone after that, or after a reading that
/// did not come back in time.
const LEFT_ALONE: Duration = Duration::from_secs(60);
/// More than /proc/meminfo or /proc/stat ever is.
const FILE_MAX: u64 = 64 << 10;
/// As much as is read of a process's own files.
const LINE_MAX: u64 = 8 << 10;
/// What a page is where Linux does not let it be worked out.
const PAGE: u64 = 4096;
/// Where WSL serves the files of the distributions that run.
const SHARES: &str = r"\\wsl$";

/// What to ask besides what Linux says of the machine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Ask {
    /// Of each distribution that runs: what it is, what it uses of its
    /// disk, whether something started from Windows runs in it. Without
    /// this only one of them is asked anything.
    pub each: bool,
    /// Their processes as well.
    pub processes: bool,
}

/// What is said of one distribution.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Of {
    /// What it calls itself.
    pub os: Option<String>,
    /// What it has in use on its disk.
    pub used: Option<u64>,
    /// How many processes run in it, when they were read.
    pub processes: Option<usize>,
    /// Whether a program started from Windows runs in it.
    pub in_use: Option<bool>,
    /// Those programs by name, when the processes were read.
    pub kept_by: Vec<String>,
    /// None does, so this is from the reading before: it is left alone
    /// for a while after each.
    pub seldom: bool,
}

/// What Linux said at one reading.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Said {
    pub memory: Option<LinuxMemory>,
    pub machine: Option<LinuxMachine>,
    /// By distribution, where each was asked.
    pub of: HashMap<String, Of>,
    /// When they were asked for: those of every distribution asked, the
    /// one with most in memory first.
    pub processes: Option<Vec<LinuxProcess>>,
    /// Processes there was no time to read.
    pub more: usize,
    /// The share did not answer as one does: it is left alone for a while.
    stuck: bool,
}

/// The processes of a distribution as they were last read.
struct Rows {
    at: Instant,
    rows: Vec<LinuxProcess>,
    more: usize,
}

/// What is kept of one distribution from one reading to the next.
#[derive(Default)]
struct Known {
    processes: Processes,
    /// What it calls itself: asked once while it runs.
    os: Option<Option<String>>,
    /// What it has in use on its disk, and when that was asked.
    used: Option<(Instant, Option<u64>)>,
    /// A process of WSL's that relays for a program started from Windows,
    /// as the last reading found one.
    relay: Option<u32>,
    /// When it was last read with none in it.
    read_idle: Option<Instant>,
    rows: Option<Rows>,
}

/// What the thread that asks keeps from one reading to the next.
#[derive(Default)]
struct Work {
    /// By distribution.
    known: HashMap<String, Known>,
    /// What Linux last said of the machine.
    machine: Option<(LinuxMemory, Option<LinuxMachine>)>,
}

/// The shares of the distributions that run, and what was read of them.
#[derive(Default)]
pub(crate) struct Share {
    work: Arc<Mutex<Work>>,
    last: Arc<Mutex<Option<(Instant, Said)>>>,
    /// A reading is under way. One that did not come back in time holds
    /// this until it does.
    busy: Arc<AtomicBool>,
    left_alone_until: Option<Instant>,
}

/// Opens files of a share for as long as it answers as one does.
struct Reader<'a> {
    /// Where the shares are: `SHARES`, or a folder that stands in for it
    /// in a test.
    at: &'a str,
    until: Instant,
    /// An answer that takes longer than this is the last one asked for.
    slow: Duration,
    given_up: &'a AtomicBool,
    stuck: bool,
}

impl Reader<'_> {
    /// A distribution's share.
    fn root(&self, name: &str) -> String {
        format!(r"{}\{name}", self.at)
    }

    /// A distribution's /proc.
    fn proc(&self, name: &str) -> String {
        format!(r"{}\{name}\proc", self.at)
    }

    fn open(&self) -> bool {
        !self.stuck && !self.given_up.load(Ordering::Acquire) && Instant::now() < self.until
    }

    /// Does what asks the share, and minds how long that took.
    fn ask<T>(&mut self, what: impl FnOnce() -> Option<T>) -> Option<T> {
        if !self.open() {
            return None;
        }
        let started = Instant::now();
        let told = what();
        if started.elapsed() > self.slow {
            self.stuck = true;
        }
        told
    }

    fn bytes(&mut self, path: &str, most: u64) -> Option<Vec<u8>> {
        self.ask(|| {
            let mut bytes = Vec::new();
            File::open(path)
                .and_then(|file| file.take(most).read_to_end(&mut bytes))
                .ok()
                .map(|_| bytes)
        })
    }

    fn text(&mut self, path: &str, most: u64) -> Option<String> {
        self.bytes(path, most)
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// What a file takes on its drive: for one that is sparse or compressed,
/// less than its length. None for what is not there.
pub(crate) fn disk_file(path: &std::path::Path) -> Option<DiskFile> {
    let length = std::fs::metadata(path).ok().filter(|m| m.is_file())?.len();
    let text = path.to_string_lossy();
    let name = wide(&text);
    let mut high = 0u32;
    let low = unsafe { GetCompressedFileSizeW(PCWSTR(name.as_ptr()), Some(&mut high)) };
    // All ones is what a failure returns, and the low half of a size too.
    let size = if low == u32::MAX && high == 0 {
        length
    } else {
        (u64::from(high) << 32) | u64::from(low)
    };
    Some(DiskFile {
        // As it is written for a person: without the prefix that lifts
        // the limit on a path's length.
        path: text.trim_start_matches(r"\\?\").to_string(),
        size,
    })
}

/// What Linux has in use on the disk a share is of.
fn used(reader: &mut Reader, name: &str) -> Option<u64> {
    let root = wide(&format!(r"{}\", reader.root(name)));
    reader.ask(|| {
        let (mut total, mut free) = (0u64, 0u64);
        unsafe {
            GetDiskFreeSpaceExW(
                PCWSTR(root.as_ptr()),
                None,
                Some(&mut total),
                Some(&mut free),
            )
        }
        .ok()?;
        (total > 0).then(|| total.saturating_sub(free))
    })
}

/// The numbers of the processes of the distribution whose /proc `root`
/// is, in order.
fn listed(reader: &mut Reader, root: &str) -> Option<Vec<u32>> {
    let mut pids = reader.ask(|| {
        let entries = std::fs::read_dir(root).ok()?;
        // A process is a folder named by its number.
        Some(
            entries
                .flatten()
                .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
                .collect::<Vec<u32>>(),
        )
    })?;
    pids.sort_unstable();
    Some(pids)
}

/// What a process of the distribution whose /proc `root` is is named.
fn name_of(reader: &mut Reader, root: &str, pid: u32) -> Option<String> {
    reader
        .text(&format!(r"{root}\{pid}\stat"), LINE_MAX)
        .and_then(|line| procfs::stat(&line))
        .map(|stat| stat.name)
}

/// Whether this process is one of WSL's that relays for a program started
/// from Windows.
fn relays(reader: &mut Reader, root: &str, pid: u32) -> bool {
    name_of(reader, root, pid).is_some_and(|name| procfs::relay_of(&name).is_some())
}

/// The processes a process started that still run, as Linux lists them
/// in one file. None where it does not.
fn children(reader: &mut Reader, root: &str, pid: u32) -> Option<Vec<u32>> {
    let text = reader.text(&format!(r"{root}\{pid}\task\{pid}\children"), LINE_MAX)?;
    Some(
        text.split_ascii_whitespace()
            .filter_map(|pid| pid.parse().ok())
            .collect(),
    )
}

/// A process that relays for a program started from Windows, if one runs
/// in the distribution: the first found. WSL's own first process starts
/// one named SessionLeader for each window of Windows that programs are
/// started from, and that one a Relay for each program.
fn find_relay(reader: &mut Reader, name: &str) -> Option<u32> {
    let root = reader.proc(name);
    // WSL's own is the first process, or the second where the first is
    // systemd.
    let mut found_a_list = false;
    for init in [2u32, 1] {
        if init == 2 && !name_of(reader, &root, 2).is_some_and(|name| name.starts_with("init")) {
            continue;
        }
        let Some(started) = children(reader, &root, init) else {
            continue;
        };
        found_a_list = true;
        for leader in started {
            if name_of(reader, &root, leader).as_deref() != Some("SessionLeader") {
                continue;
            }
            let relay = children(reader, &root, leader)
                .unwrap_or_default()
                .into_iter()
                .find(|pid| relays(reader, &root, *pid));
            if relay.is_some() {
                return relay;
            }
        }
    }
    if found_a_list || !reader.open() {
        return None;
    }
    // A kernel that does not list a process's children: every process is
    // looked at.
    let pids = listed(reader, &root)?;
    pids.into_iter()
        .take(PROCESSES)
        .find(|pid| relays(reader, &root, *pid))
}

/// What a reading may ask of a distribution.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Gate {
    /// A program started from Windows runs in it: WSL keeps it running
    /// whatever is read.
    InUse,
    /// None is known to: it is read this once.
    Once,
    /// It was read without one not long ago: it is left alone.
    Rest,
}

/// Whether a distribution may be read now, see the head of this file.
fn gate(reader: &mut Reader, name: &str, known: &mut Known) -> Gate {
    // Nothing is asked any more: as it was.
    if !reader.open() {
        return Gate::Rest;
    }
    if let Some(pid) = known.relay {
        let root = reader.proc(name);
        if relays(reader, &root, pid) {
            return Gate::InUse;
        }
        // That one has ended, and the share has been asked by now: this
        // is the reading it gets.
        known.relay = None;
        known.read_idle = Some(Instant::now());
        return Gate::Once;
    }
    if known.read_idle.is_some_and(|at| at.elapsed() < REST) {
        return Gate::Rest;
    }
    known.read_idle = Some(Instant::now());
    Gate::Once
}

/// The processes of one distribution as read now.
struct Found {
    rows: Vec<LinuxProcess>,
    /// How many there was no time to read.
    more: usize,
    /// One of WSL's that relays for a program started from Windows.
    relay: Option<u32>,
    /// Those programs, by name.
    kept_by: Vec<String>,
}

/// None where the distribution did not list them.
fn processes_of(
    reader: &mut Reader,
    name: &str,
    kept: &mut Processes,
    processors: u32,
) -> Option<Found> {
    let root = reader.proc(name);
    let mut pids = listed(reader, &root)?;
    let beyond = pids.len().saturating_sub(PROCESSES);
    pids.truncate(PROCESSES);

    // How large a page is, from the first process, which every
    // distribution has.
    let page = match kept.page {
        Some(page) => page,
        None => {
            let pages = reader
                .text(&format!(r"{root}\1\stat"), LINE_MAX)
                .and_then(|line| procfs::stat(&line))
                .map(|stat| stat.pages);
            let page = reader
                .text(&format!(r"{root}\1\status"), LINE_MAX)
                .zip(pages)
                .and_then(|(status, pages)| procfs::page_size(&status, pages));
            // Not told (a first process with nothing in memory) is asked
            // again; an answer is kept.
            kept.page = page;
            page.unwrap_or(PAGE)
        }
    };

    let mut rows: Vec<(LinuxProcess, String)> = Vec::with_capacity(pids.len());
    let mut unread = 0usize;
    for (at, pid) in pids.iter().enumerate() {
        if !reader.open() {
            unread = pids.len() - at;
            break;
        }
        // One that ended since the list has no file any more.
        let Some(stat) = reader
            .text(&format!(r"{root}\{pid}\stat"), LINE_MAX)
            .and_then(|line| procfs::stat(&line))
        else {
            continue;
        };
        let cpu = kept.take(*pid, &stat, Instant::now(), processors);
        rows.push((
            LinuxProcess {
                distribution: name.to_string(),
                pid: *pid,
                parent: stat.parent,
                name: String::new(),
                command: None,
                memory: stat.pages.saturating_mul(page),
                cpu,
                threads: stat.threads,
                container: None,
            },
            stat.name,
        ));
    }
    kept.keep(&pids);

    // WSL's own, one for each program started from Windows, named after
    // the process it is there for.
    let mut relay: Option<u32> = None;
    let mut started: Vec<u32> = Vec::new();
    for (row, kernel_name) in &rows {
        if let Some(target) = procfs::relay_of(kernel_name) {
            relay = Some(relay.map_or(row.pid, |known| known.min(row.pid)));
            started.push(target);
        }
    }

    // What is asked of a process once: the container it is in, then its
    // command line, the processes with most in memory first, for as long
    // as there is time. The rest is asked at the next reading.
    rows.sort_by(|a, b| b.0.memory.cmp(&a.0.memory).then(a.0.pid.cmp(&b.0.pid)));
    for (row, _) in &rows {
        if kept.wants_container(row.pid)
            && let Some(cgroup) = reader.text(&format!(r"{root}\{}\cgroup", row.pid), LINE_MAX)
        {
            kept.set_container(row.pid, procfs::container_of(&cgroup));
        }
    }
    // Those started from Windows first: their names are told apart from
    // the list.
    let wanted = rows
        .iter()
        .filter(|(row, _)| started.contains(&row.pid))
        .chain(rows.iter())
        .map(|(row, _)| row.pid);
    for pid in wanted {
        if kept.wants_command(pid)
            && let Some(line) = reader.bytes(&format!(r"{root}\{pid}\cmdline"), LINE_MAX)
        {
            kept.set_command(pid, procfs::command_line(&line));
        }
    }
    let rows: Vec<LinuxProcess> = rows
        .into_iter()
        .map(|(mut row, kernel_name)| {
            let command = kept.command(row.pid);
            row.name = procfs::full_name(&kernel_name, command.map(|(first, _)| first));
            row.command = command.map(|(_, all)| all.to_string());
            row.container = kept.container(row.pid).map(str::to_string);
            row
        })
        .collect();
    let mut kept_by: Vec<String> = rows
        .iter()
        .filter(|row| started.contains(&row.pid))
        .map(|row| row.name.clone())
        .collect();
    kept_by.sort();
    kept_by.truncate(KEPT_BY);
    Some(Found {
        rows,
        more: unread + beyond,
        relay,
        kept_by,
    })
}

/// What Linux says of the machine, asked of one distribution: one kernel
/// runs them all, so each says the same. None where the share does not
/// answer.
fn machine_of(reader: &mut Reader, name: &str) -> Option<(LinuxMemory, Option<LinuxMachine>)> {
    let proc = reader.proc(name);
    let memory = linux_memory(&reader.text(&format!(r"{proc}\meminfo"), FILE_MAX)?)?;
    let kernel = reader.text(&format!(r"{proc}\sys\kernel\osrelease"), LINE_MAX);
    let stat = reader.text(&format!(r"{proc}\stat"), FILE_MAX);
    let load = reader.text(&format!(r"{proc}\loadavg"), LINE_MAX);
    let short_of_memory = reader.text(&format!(r"{proc}\pressure\memory"), LINE_MAX);
    let short_of_disk = reader.text(&format!(r"{proc}\pressure\io"), LINE_MAX);
    let machine = procfs::machine(
        kernel.as_deref(),
        stat.as_deref(),
        load.as_deref(),
        short_of_memory.as_deref(),
        short_of_disk.as_deref(),
    );
    Some((memory, machine))
}

/// One reading: what Linux says of the machine from the first
/// distribution that may be read, then what each says of itself.
fn read_all(work: &mut Work, reader: &mut Reader, names: &[String], ask: Ask) -> Said {
    let each = ask.each || ask.processes;
    let mut said = Said::default();
    let Work { known, machine } = work;
    known.retain(|name, _| names.contains(name));
    let mut machine_asked = false;
    let mut all = Vec::new();
    for name in names {
        let known = known.entry(name.clone()).or_default();
        let gate = gate(reader, name, known);
        if gate == Gate::Rest {
            if each {
                // As it was at the reading before, where that is not
                // long ago.
                let rows = known
                    .rows
                    .as_ref()
                    .filter(|rows| rows.at.elapsed() < REST * 2);
                said.of.insert(
                    name.clone(),
                    Of {
                        os: known.os.clone().flatten(),
                        used: known.used.and_then(|(_, used)| used),
                        processes: rows.map(|rows| rows.rows.len() + rows.more),
                        in_use: Some(known.relay.is_some()),
                        kept_by: Vec::new(),
                        seldom: known.relay.is_none(),
                    },
                );
                if ask.processes
                    && let Some(rows) = rows
                {
                    said.more += rows.more;
                    all.extend(rows.rows.iter().cloned());
                }
            }
            continue;
        }
        if !machine_asked {
            match machine_of(reader, name) {
                Some(read) => {
                    *machine = Some(read);
                    machine_asked = true;
                }
                // This one does not answer: nothing more is asked of it.
                None => continue,
            }
        }
        // Whether something started from Windows runs in it says how soon
        // it may be asked again. One that is read this once is asked
        // everything, whatever was asked for: it is the one reading it
        // gets for a while, and what is shown of it until the next.
        let once = gate == Gate::Once;
        if once {
            known.relay = find_relay(reader, name);
        }
        if !each && !once {
            break;
        }
        let os = match &known.os {
            Some(os) => os.clone(),
            None => {
                // The one in /etc is a link in most, which the share does
                // not follow; where it is a file, it is the one to read.
                let root = reader.root(name);
                let read = [r"etc\os-release", r"usr\lib\os-release"]
                    .iter()
                    .find_map(|file| reader.text(&format!(r"{root}\{file}"), LINE_MAX));
                let os = read.as_deref().and_then(procfs::os_release);
                // Kept once the share answered, with or without a name.
                if reader.open() {
                    known.os = Some(os.clone());
                }
                os
            }
        };
        let disk_used = match known.used {
            Some((at, used)) if at.elapsed() < USED_EVERY => used,
            _ => {
                let read = used(reader, name);
                if reader.open() {
                    known.used = Some((Instant::now(), read));
                }
                read
            }
        };
        let mut of = Of {
            os,
            used: disk_used,
            ..Of::default()
        };
        if ask.processes || once {
            let processors = machine
                .as_ref()
                .and_then(|(_, machine)| machine.as_ref())
                .map_or(0, |m| m.processors);
            if let Some(read) = processes_of(reader, name, &mut known.processes, processors) {
                // Where not all were read, one known of before stands.
                if read.relay.is_some() || read.more == 0 {
                    known.relay = read.relay;
                }
                of.processes = Some(read.rows.len() + read.more);
                of.kept_by = read.kept_by;
                if ask.processes {
                    said.more += read.more;
                    all.extend(read.rows.iter().cloned());
                }
                known.rows = Some(Rows {
                    at: Instant::now(),
                    rows: read.rows,
                    more: read.more,
                });
            }
        }
        of.in_use = Some(known.relay.is_some());
        of.seldom = known.relay.is_none();
        said.of.insert(name.clone(), of);
        if !each {
            break;
        }
    }
    if let Some((memory, machine)) = machine {
        said.memory = Some(*memory);
        said.machine.clone_from(machine);
    }
    if ask.processes {
        all.sort_by(|a, b| {
            b.memory
                .cmp(&a.memory)
                .then_with(|| a.distribution.cmp(&b.distribution))
                .then(a.pid.cmp(&b.pid))
        });
        said.processes = Some(all);
    }
    said.stuck = reader.stuck;
    said
}

impl Share {
    /// What Linux says, read through the shares of the distributions
    /// `running` (WSL 2's, as WSL has just listed them): the one to ask
    /// first for the machine's own figures first. None where nothing was
    /// read.
    pub(crate) fn read(&mut self, running: &[String], ask: Ask) -> Option<Said> {
        let names: Vec<String> = running
            .iter()
            .filter(|name| share_name(name))
            .cloned()
            .collect();
        let before = |fresh: Option<Duration>| -> Option<Said> {
            let last = self.last.lock().ok()?;
            let (at, said) = last.as_ref()?;
            if fresh.is_some_and(|fresh| at.elapsed() >= fresh) {
                return None;
            }
            let mut said = said.clone();
            // Of another time: not for a list that changes by the second.
            said.processes = None;
            said.more = 0;
            Some(said)
        };
        if names.is_empty() {
            if let Ok(mut last) = self.last.lock() {
                *last = None;
            }
            if let Ok(mut work) = self.work.try_lock() {
                *work = Work::default();
            }
            return None;
        }
        let light = !ask.each && !ask.processes;
        if light && let Some(said) = before(Some(LINUX_EVERY)) {
            return Some(said);
        }
        if self
            .left_alone_until
            .is_some_and(|until| Instant::now() < until)
        {
            return before(None);
        }
        if self.busy.swap(true, Ordering::AcqRel) {
            return before(None);
        }
        let given_up = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let (work, last, busy) = (self.work.clone(), self.last.clone(), self.busy.clone());
        let gave_up = given_up.clone();
        let spawned = std::thread::Builder::new()
            .name("vms-linux".into())
            .spawn(move || {
                let time = if ask.processes {
                    PROCESSES_WORK
                } else {
                    LINUX_TIME
                };
                let mut reader = Reader {
                    at: SHARES,
                    until: Instant::now() + time,
                    slow: SLOW,
                    given_up: &gave_up,
                    stuck: false,
                };
                let said = {
                    let mut work = work.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    read_all(&mut work, &mut reader, &names, ask)
                };
                // One that found nothing does not take the place of one
                // that did.
                if said.memory.is_some()
                    && let Ok(mut last) = last.lock()
                {
                    *last = Some((Instant::now(), said.clone()));
                }
                busy.store(false, Ordering::Release);
                let _ = tx.send(said);
            });
        if spawned.is_err() {
            self.busy.store(false, Ordering::Release);
            return before(None);
        }
        let wait = if ask.processes {
            PROCESSES_TIME
        } else {
            LINUX_TIME + Duration::from_millis(250)
        };
        match rx.recv_timeout(wait) {
            Ok(said) => {
                if said.stuck {
                    self.left_alone_until = Some(Instant::now() + LEFT_ALONE);
                }
                if said.memory.is_some() {
                    Some(said)
                } else {
                    before(None)
                }
            }
            Err(_) => {
                given_up.store(true, Ordering::Release);
                self.left_alone_until = Some(Instant::now() + LEFT_ALONE);
                before(None)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_files_size_on_its_drive_is_told() {
        let path = std::env::temp_dir().join(format!("anabolic-disk-{}.bin", std::process::id()));
        std::fs::write(&path, vec![7u8; 300_000]).expect("writes");
        let file = disk_file(&path).expect("is there");
        std::fs::remove_file(&path).ok();
        // What it takes is its length, rounded up to what the drive
        // gives out at once (or less, on a drive that compresses).
        assert!(file.size > 0 && file.size < 2_000_000, "{}", file.size);
        assert!(file.path.ends_with(".bin"));
        assert!(!file.path.starts_with(r"\\?\"));
        // Not there, and what is no file.
        assert_eq!(disk_file(&path), None);
        assert_eq!(disk_file(&std::env::temp_dir()), None);
    }

    #[test]
    fn nothing_runs_is_nothing_asked() {
        let mut share = Share::default();
        let all = Ask {
            each: true,
            processes: true,
        };
        assert_eq!(share.read(&[], all), None);
        // A name that could not stand in a share's path is not asked.
        assert_eq!(share.read(&[r"..\x".to_string()], Ask::default()), None);
        assert!(!share.busy.load(Ordering::Acquire));
    }

    #[test]
    fn a_distribution_nothing_runs_in_is_left_alone_after_a_reading() {
        let given_up = AtomicBool::new(false);
        let mut reader = Reader {
            at: SHARES,
            until: Instant::now() + Duration::from_secs(30),
            slow: SLOW,
            given_up: &given_up,
            stuck: false,
        };
        // Never read: it may be, once.
        let mut known = Known::default();
        assert_eq!(gate(&mut reader, "none", &mut known), Gate::Once);
        // And then not again for a while,
        assert_eq!(gate(&mut reader, "none", &mut known), Gate::Rest);
        // (A PC that has only just started has no time that far back.)
        let Some(long_ago) = Instant::now().checked_sub(REST + Duration::from_secs(1)) else {
            return;
        };
        known.read_idle = Some(long_ago + Duration::from_secs(6));
        assert_eq!(gate(&mut reader, "none", &mut known), Gate::Rest);
        // until WSL has had its next try at stopping it.
        known.read_idle = Some(long_ago);
        assert_eq!(gate(&mut reader, "none", &mut known), Gate::Once);
        assert!(
            known
                .read_idle
                .is_some_and(|at| at.elapsed() < Duration::from_secs(5))
        );
        // A reading that asks nothing any more changes nothing.
        given_up.store(true, Ordering::Release);
        let mut fresh = Known::default();
        assert_eq!(gate(&mut reader, "none", &mut fresh), Gate::Rest);
        assert!(fresh.read_idle.is_none());
    }

    /// A process's line as /proc tells it.
    fn line(pid: u32, name: &str, parent: u32) -> String {
        format!(
            "{pid} ({name}) S {parent} {pid} {pid} 0 -1 4194560 10 0 0 0 1 2 0 0 20 0 1 0 500 \
             1000000 100 18446744073709551615"
        )
    }

    /// A folder that stands in for a distribution's share: what Linux says
    /// of the machine, and one process.
    fn stand_in(at: &std::path::Path, name: &str, free_kb: u64) {
        let proc = at.join(name).join("proc");
        std::fs::create_dir_all(proc.join("sys").join("kernel")).expect("makes");
        std::fs::create_dir_all(at.join(name).join("usr").join("lib")).expect("makes");
        std::fs::write(
            at.join(name).join("usr").join("lib").join("os-release"),
            "NAME=\"One\"\nPRETTY_NAME=\"One 1.0\"\n",
        )
        .expect("writes");
        std::fs::write(
            proc.join("meminfo"),
            format!(
                "MemTotal:        8000000 kB\nMemFree:         {free_kb} kB\n\
                 MemAvailable:    6000000 kB\nBuffers:           10000 kB\n\
                 Cached:          1000000 kB\nSwapTotal:             0 kB\n\
                 SwapFree:              0 kB\nShmem:              1000 kB\n\
                 SReclaimable:      50000 kB\n"
            ),
        )
        .expect("writes");
        std::fs::write(
            proc.join("stat"),
            "cpu  1 0 1 100 0 0 0 0 0 0\ncpu0 1 0 1 50 0 0 0 0 0 0\ncpu1 0 0 0 50 0 0 0 0 0 0\n",
        )
        .expect("writes");
        std::fs::write(proc.join("loadavg"), "0.10 0.20 0.30 1/40 900\n").expect("writes");
        std::fs::write(
            proc.join("sys").join("kernel").join("osrelease"),
            "6.6.87-test\n",
        )
        .expect("writes");
        process(at, name, 1, &format!("init({name})"), 0, &[], "/init\0");
    }

    /// A process in such a folder, with those it started.
    fn process(
        at: &std::path::Path,
        name: &str,
        pid: u32,
        called: &str,
        parent: u32,
        started: &[u32],
        command: &str,
    ) {
        let own = at.join(name).join("proc").join(pid.to_string());
        let task = own.join("task").join(pid.to_string());
        std::fs::create_dir_all(&task).expect("makes");
        std::fs::write(own.join("stat"), line(pid, called, parent)).expect("writes");
        std::fs::write(own.join("status"), "Name:\tx\nVmRSS:\t     400 kB\n").expect("writes");
        std::fs::write(own.join("cmdline"), command).expect("writes");
        std::fs::write(own.join("cgroup"), "0::/\n").expect("writes");
        let started: Vec<String> = started.iter().map(u32::to_string).collect();
        std::fs::write(task.join("children"), started.join(" ")).expect("writes");
    }

    /// The whole of what the head of this file says of reading: a
    /// distribution is read at every reading while a program started
    /// from Windows runs in it, and once and then not for a while when
    /// none does.
    #[test]
    fn a_distribution_is_read_as_often_as_what_runs_in_it_allows() {
        let at = std::env::temp_dir().join(format!("anabolic-share-{}", std::process::id()));
        std::fs::remove_dir_all(&at).ok();
        let folder = at.to_string_lossy().into_owned();
        let names = vec!["one".to_string()];
        let all = Ask {
            each: true,
            processes: true,
        };
        let given_up = AtomicBool::new(false);
        let mut work = Work::default();
        // A reading of that folder, in no hurry: a busy disk is not what
        // is tried here.
        let read = |work: &mut Work, names: &[String], ask: Ask| {
            let mut reader = Reader {
                at: &folder,
                until: Instant::now() + Duration::from_secs(60),
                slow: Duration::from_secs(60),
                given_up: &given_up,
                stuck: false,
            };
            read_all(work, &mut reader, names, ask)
        };
        // A shell started from Windows: WSL's first process has a session
        // leader, that one a relay named after the shell.
        let with_a_shell = |free_kb: u64| {
            stand_in(&at, "one", free_kb);
            process(&at, "one", 1, "init(one)", 0, &[7], "/init\0");
            process(&at, "one", 7, "SessionLeader", 1, &[8], "");
            process(&at, "one", 8, "Relay(9)", 7, &[9], "");
            process(&at, "one", 9, "bash", 8, &[], "-bash\0");
        };
        let without = |free_kb: u64| {
            for pid in [7, 8, 9] {
                std::fs::remove_dir_all(at.join("one").join("proc").join(pid.to_string())).ok();
            }
            stand_in(&at, "one", free_kb);
        };

        with_a_shell(1_000_000);
        let said = read(&mut work, &names, all);
        let of = &said.of["one"];
        assert_eq!(of.os.as_deref(), Some("One 1.0"));
        assert_eq!(of.in_use, Some(true));
        assert!(!of.seldom);
        assert_eq!(of.kept_by, ["bash"]);
        assert_eq!(of.processes, Some(4));
        assert!(of.used.is_some_and(|used| used > 0));
        assert_eq!(said.memory.map(|m| m.free), Some(1_000_000 << 10));
        assert_eq!(said.machine.as_ref().map(|m| m.processors), Some(2));
        let rows = said.processes.expect("asked for");
        assert_eq!(rows.len(), 4);
        assert!(rows.iter().all(|row| row.memory == 100 * 4096));
        assert_eq!(work.known["one"].relay, Some(8));

        // While it runs, every reading reads: what changed is told.
        with_a_shell(900_000);
        let said = read(&mut work, &names, all);
        assert_eq!(said.memory.map(|m| m.free), Some(900_000 << 10));
        assert_eq!(said.of["one"].in_use, Some(true));
        // One that asks for the machine alone reads that and no more.
        with_a_shell(850_000);
        let light = read(&mut work, &names, Ask::default());
        assert_eq!(light.memory.map(|m| m.free), Some(850_000 << 10));
        assert!(light.of.is_empty() && light.processes.is_none());

        // The shell has ended. The reading that finds that out is the
        // one this distribution gets,
        without(800_000);
        let said = read(&mut work, &names, all);
        let of = &said.of["one"];
        assert_eq!(of.in_use, Some(false));
        assert!(of.seldom && of.kept_by.is_empty());
        assert_eq!(of.processes, Some(1));
        assert_eq!(said.memory.map(|m| m.free), Some(800_000 << 10));
        assert_eq!(work.known["one"].relay, None);

        // and the next ones ask nothing of it: they tell what that one
        // read, whatever has changed since, a new shell too.
        with_a_shell(700_000);
        for ask in [all, Ask::default(), all] {
            let said = read(&mut work, &names, ask);
            assert_eq!(said.memory.map(|m| m.free), Some(800_000 << 10));
            if ask == all {
                let of = &said.of["one"];
                assert_eq!(of.in_use, Some(false));
                assert!(of.seldom);
                assert_eq!(of.processes, Some(1));
                assert_eq!(said.processes.as_ref().map(Vec::len), Some(1));
            }
        }

        // Until WSL has had its next try at stopping it. (A PC that has
        // only just started has no time that far back.)
        let Some(long_ago) = Instant::now().checked_sub(REST + Duration::from_secs(1)) else {
            std::fs::remove_dir_all(&at).ok();
            return;
        };
        work.known.get_mut("one").expect("kept").read_idle = Some(long_ago);
        // That reading is whole, whatever was asked for: it is what is
        // told until the next.
        let light = read(&mut work, &names, Ask::default());
        assert_eq!(light.memory.map(|m| m.free), Some(700_000 << 10));
        assert_eq!(work.known["one"].relay, Some(8));
        let said = read(&mut work, &names, all);
        let of = &said.of["one"];
        assert_eq!(of.in_use, Some(true));
        assert!(!of.seldom);
        assert_eq!(of.kept_by, ["bash"]);

        // One that does not run any more is forgotten.
        let none: Vec<String> = Vec::new();
        let said = read(&mut work, &none, all);
        assert!(said.of.is_empty() && work.known.is_empty());
        std::fs::remove_dir_all(&at).ok();
    }

    #[test]
    fn a_reader_stops_at_the_first_slow_answer() {
        let given_up = AtomicBool::new(false);
        let mut reader = Reader {
            at: SHARES,
            until: Instant::now() + Duration::from_secs(30),
            slow: SLOW,
            given_up: &given_up,
            stuck: false,
        };
        assert_eq!(reader.ask(|| Some(1)), Some(1));
        assert!(reader.open());
        // An answer that took long is still an answer, and the last.
        let slow = reader.ask(|| {
            std::thread::sleep(SLOW + Duration::from_millis(50));
            Some(2)
        });
        assert_eq!(slow, Some(2));
        assert!(!reader.open());
        let mut asked = false;
        assert_eq!(
            reader.ask(|| {
                asked = true;
                Some(3)
            }),
            None
        );
        assert!(!asked);
        // Given up on, and out of time, likewise.
        let mut reader = Reader {
            at: SHARES,
            until: Instant::now() + Duration::from_secs(30),
            slow: SLOW,
            given_up: &given_up,
            stuck: false,
        };
        given_up.store(true, Ordering::Release);
        assert_eq!(reader.ask(|| Some(4)), None);
        given_up.store(false, Ordering::Release);
        reader.until = Instant::now();
        assert_eq!(reader.ask(|| Some(5)), None);
    }

    /// The distributions that run on this PC, as they tell themselves.
    /// Only those WSL lists as running are asked, so none is started.
    #[test]
    #[ignore = "asks the distributions of WSL that run on this PC"]
    fn reads_what_this_pcs_linux_says() {
        let listed = std::process::Command::new("wsl.exe")
            .args(["--list", "--running", "--quiet"])
            .output()
            .expect("wsl.exe runs");
        let text: String = listed
            .stdout
            .chunks(2)
            .filter_map(|pair| {
                char::from_u32(u32::from(u16::from_le_bytes([pair[0], *pair.get(1)?])))
            })
            .collect();
        let names: Vec<String> = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect();
        println!("running: {names:?}");
        if names.is_empty() {
            return;
        }
        let mut share = Share::default();
        let all = Ask {
            each: true,
            processes: true,
        };
        let started = Instant::now();
        let first = share.read(&names, all).expect("Linux answers");
        println!(
            "first reading: {:?}, {} processes, {} not read, stuck {}",
            started.elapsed(),
            first.processes.as_ref().map_or(0, |p| p.len()),
            first.more,
            first.stuck
        );
        println!("memory {:?}", first.memory);
        println!("machine {:?}", first.machine);
        for (name, of) in &first.of {
            println!("{name}: {of:?}");
        }
        std::thread::sleep(Duration::from_secs(2));
        let started = Instant::now();
        let second = share.read(&names, all).expect("Linux answers");
        for (name, of) in &second.of {
            println!("{name} at the second: {of:?}");
        }
        let rows = second.processes.expect("asked for");
        println!(
            "second reading: {:?}, {} processes",
            started.elapsed(),
            rows.len()
        );
        for p in rows.iter().take(12) {
            println!(
                "{:>8} {:<26} {:>9} kB cpu {:>5} thr {:>3} in {:<16} {} | {}",
                p.pid,
                p.name,
                p.memory / 1024,
                p.cpu.map_or_else(|| "-".to_string(), |c| format!("{c:.2}")),
                p.threads,
                p.distribution,
                p.container.as_deref().map_or("-", |c| &c[..12]),
                p.command
                    .as_deref()
                    .unwrap_or("-")
                    .chars()
                    .take(70)
                    .collect::<String>()
            );
        }
        let busiest = rows
            .iter()
            .filter(|p| p.cpu.is_some_and(|c| c > 0.0))
            .count();
        println!("{busiest} used processor time in between");
        assert!(rows.iter().all(|p| p.memory < 1 << 40));
        assert!(rows.iter().any(|p| p.cpu.is_some()));
        assert!(rows.iter().any(|p| p.command.is_some()));
        // A reading without the processes within the time the last is
        // kept asks nothing.
        let started = Instant::now();
        let light = share.read(&names, Ask::default()).expect("kept");
        assert!(light.processes.is_none());
        assert!(started.elapsed() < Duration::from_millis(50));
    }
}
