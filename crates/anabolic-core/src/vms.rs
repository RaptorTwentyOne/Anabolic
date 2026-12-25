// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! The virtual machines of this PC and what is in them.
//!
//! A virtual machine's memory belongs to no program. Windows shows a
//! process called vmmem for each (vmmemWSL for the one WSL 2 runs Linux
//! in) without a word on whose it is, and for one of Hyper-V's without a
//! size either: its memory is simply gone from the list. Here each is
//! named: Hyper-V's by the name Hyper-V Manager has for it, with the
//! memory it holds now; WSL's with the distributions running in it and the
//! most it may take; Docker's containers with the memory of each.
//!
//! And what is in WSL's is told as far as it can be read: what Linux
//! itself says of its memory, its load and its processes, the file on a
//! Windows drive that is each distribution's disk, and of each of Docker's
//! containers the processor time, the network and the disk it uses.
//!
//! All of it is read from outside: the compute service's list of what
//! runs, Hyper-V's management classes, WSL's own list and settings file,
//! the files a running distribution shares with Windows (/proc among
//! them), Docker's engine over its pipe. Nothing is run inside a virtual
//! machine and none is opened.

// What reads Windows' answers is kept here, apart from the calls, to be
// tried on any system; only Windows' side calls it.
#![cfg_attr(not(windows), allow(dead_code))]

use std::time::Duration;

use crate::model::{ProcState, ProcessInfo};

mod docker;
mod procfs;

#[cfg(windows)]
#[path = "windows/vms.rs"]
mod imp;
#[cfg(windows)]
#[path = "windows/vms_share.rs"]
mod share;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VmKind {
    /// One of Hyper-V's, as Hyper-V Manager lists them.
    HyperV,
    /// The one WSL 2 runs its Linux distributions in.
    Wsl,
    /// One that something else runs: Windows Sandbox, a container kept
    /// apart in a virtual machine of its own.
    Other,
}

impl VmKind {
    pub fn label(self) -> &'static str {
        match self {
            VmKind::HyperV => "Hyper-V",
            VmKind::Wsl => "WSL 2",
            VmKind::Other => "Other",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Vm {
    /// Its id, in capitals: its processes (vmwp.exe, vmmem) run as an
    /// account of this name, see [`id_of_sid`].
    pub id: String,
    /// Hyper-V's name for it, "WSL 2", or what runs it.
    pub name: String,
    pub kind: VmKind,
    /// "Running", "Off", "Saved", "Paused" and the states between.
    pub state: String,
    /// It is there now and holds memory: every state but off and saved.
    pub on: bool,
    /// The memory it holds now, where Windows says: Hyper-V's own. The
    /// others' is the size of their vmmem process, see [`holds`].
    pub memory: Option<u64>,
    /// How long it has run, of Hyper-V's own.
    pub up: Option<Duration>,
    /// The process that runs it (its vmwp.exe), of Hyper-V's own that are
    /// on: Hyper-V says which, also where no account is told.
    pub worker: Option<u32>,
}

/// A file on one of Windows' drives that is a virtual machine's disk.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiskFile {
    pub path: String,
    /// What it takes on the drive.
    pub size: u64,
}

/// A Linux distribution of WSL.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Distribution {
    pub name: String,
    /// 1 or 2: only those of WSL 2 run in its virtual machine.
    pub version: u32,
    pub running: bool,
    pub default: bool,
    /// What it is: in its own words while it runs to say them ("Ubuntu
    /// 24.04.5 LTS"), else as WSL noted it when it was installed.
    pub os: Option<String>,
    /// The file that is its disk. It only grows: what Linux frees in it
    /// stays the file's until the file is compacted.
    pub disk: Option<DiskFile>,
    /// What Linux has in use on that disk, while it runs to say.
    pub used: Option<u64>,
    /// How many processes run in it, when they were read.
    pub processes: Option<usize>,
    /// Whether a program started from Windows runs in it: a terminal, an
    /// editor's server, Docker's own. WSL keeps a distribution running
    /// for as long as one does, and stops it a little after the last has
    /// ended. None where that was not looked for.
    pub in_use: Option<bool>,
    /// Those programs by name, when the processes were read.
    pub kept_by: Vec<String>,
    /// None such runs in it, so it is read only now and then and what is
    /// told of it is from the reading before: WSL does not stop a
    /// distribution whose files are being read.
    pub seldom: bool,
}

impl Distribution {
    /// How much larger its disk's file is than what Linux uses in it: the
    /// most that compacting the file could give back. None where either
    /// is not told.
    pub fn slack(&self) -> Option<u64> {
        Some(self.disk.as_ref()?.size.saturating_sub(self.used?))
    }
}

/// What Linux says of the memory of the machine it runs in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LinuxMemory {
    /// All the machine has, as Linux counts it.
    pub total: u64,
    /// What its programs need: all of it but what Linux could hand to a
    /// program that asked.
    pub used: u64,
    /// Files kept in memory to be read again without the disk. Linux gives
    /// them up when something needs the room, and does not by itself.
    pub cache: u64,
    /// Used for nothing.
    pub free: u64,
    /// The swap space Linux has, and what of it is in use.
    pub swap: u64,
    pub swap_used: u64,
}

/// The share of time in which a program in Linux waited for something it
/// was short of, as Linux counts it (/proc/pressure).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Pressure {
    /// Of the last ten seconds, in percent.
    pub now: f32,
    /// Of the last minute.
    pub minute: f32,
}

/// What Linux says of the machine it runs in, besides its memory.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LinuxMachine {
    /// Its kernel: "6.6.87.2-microsoft-standard-WSL2".
    pub kernel: Option<String>,
    /// The processors it has; 0 when not told.
    pub processors: u32,
    /// How many programs ran or waited to run, over the last 1, 5 and 15
    /// minutes.
    pub load: Option<[f32; 3]>,
    /// Programs waiting for memory: Linux is short of it.
    pub memory_pressure: Option<Pressure>,
    /// Programs waiting for the disk.
    pub disk_pressure: Option<Pressure>,
}

/// A process in a distribution of WSL, as Linux tells it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LinuxProcess {
    pub distribution: String,
    /// Its number in that distribution: each counts its own.
    pub pid: u32,
    pub parent: u32,
    pub name: String,
    /// Its command line, once that was read.
    pub command: Option<String>,
    /// What it has in memory, with what it shares with others.
    pub memory: u64,
    /// The share of Linux's processors it had since the reading before, in
    /// percent; None at its first.
    pub cpu: Option<f32>,
    pub threads: u32,
    /// The id of the container it runs in.
    pub container: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Wsl {
    /// Those running first.
    pub distributions: Vec<Distribution>,
    /// The most memory its virtual machine may take, when .wslconfig sets
    /// it. When it does not, WSL takes up to half of the PC's.
    pub memory_limit: Option<u64>,
    /// How it gives memory back, when .wslconfig says: "gradual",
    /// "dropcache", "disabled".
    pub reclaim: Option<String>,
    /// What Linux says of its machine's memory, while a distribution runs
    /// to say it.
    pub linux: Option<LinuxMemory>,
    /// WSL's own version ("2.5.10.0"), where it is installed the way that
    /// notes one.
    pub version: Option<String>,
    /// What .wslconfig sets for the virtual machine, as written there:
    /// ("memory", "48GB").
    pub settings: Vec<(String, String)>,
    /// What else Linux says of its machine, while a distribution runs to
    /// say it.
    pub machine: Option<LinuxMachine>,
    /// The processes in the distributions that run, the one with most in
    /// memory first, when they were asked for.
    pub processes: Option<Vec<LinuxProcess>>,
    /// Processes there was no time to read.
    pub processes_more: usize,
}

impl Wsl {
    /// What .wslconfig sets under this name, whatever its case.
    pub fn setting(&self, name: &str) -> Option<&str> {
        self.settings
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// What a container moves in a second, since the reading before.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rates {
    /// Bytes over its networks.
    pub received: f64,
    pub sent: f64,
    /// Bytes from and to disk.
    pub read: f64,
    pub written: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Container {
    /// Docker's id for it: the name of its processes' group in Linux.
    pub id: String,
    pub name: String,
    pub image: String,
    /// As Docker says it: "Up 3 hours".
    pub status: String,
    /// Running, paused or restarting: what Docker counts as in use.
    pub running: bool,
    /// The memory it uses, without the files Linux keeps cached for it.
    pub memory: Option<u64>,
    /// The most memory it may use, where that is less than its machine
    /// has.
    pub memory_limit: Option<u64>,
    /// The share of its machine's processors it had since the reading
    /// before, in percent; None at its first.
    pub cpu: Option<f32>,
    /// None at its first reading.
    pub rates: Option<Rates>,
    /// How many threads run in it.
    pub tasks: Option<u32>,
    /// The ports it has on this PC, as `docker ps` writes them:
    /// "127.0.0.1:8080->80/tcp".
    pub ports: Vec<String>,
    /// The Compose project it is of, and its service there.
    pub project: Option<String>,
    pub service: Option<String>,
}

/// One kind of what Docker keeps on its disk, as `docker system df`
/// counts it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stored {
    pub count: usize,
    /// Those in use: an image a container was made from, a container that
    /// runs, a volume a container has.
    pub in_use: usize,
    pub size: u64,
    /// What removing those not in use would free.
    pub unused: u64,
}

/// What Docker keeps on its disk.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DockerSpace {
    pub images: Stored,
    pub containers: Stored,
    pub volumes: Stored,
    pub build_cache: Stored,
}

impl DockerSpace {
    pub fn size(&self) -> u64 {
        [self.images, self.containers, self.volumes, self.build_cache]
            .iter()
            .fold(0u64, |sum, kept| sum.saturating_add(kept.size))
    }

    pub fn unused(&self) -> u64 {
        [self.images, self.containers, self.volumes, self.build_cache]
            .iter()
            .fold(0u64, |sum, kept| sum.saturating_add(kept.unused))
    }
}

/// Where Docker's containers run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Place {
    /// In WSL's virtual machine.
    Wsl,
    /// In the virtual machine of this id.
    Machine(String),
    /// Not told: on Windows itself, or in a virtual machine not known as
    /// Docker's.
    #[default]
    Unknown,
}

/// Docker's running containers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Docker {
    /// What answered, as it names itself: "Docker/28.3.2 (linux)".
    pub engine: String,
    /// What it is part of, in its own words: "Docker Desktop 4.44.3
    /// (202357)".
    pub platform: Option<String>,
    pub place: Place,
    /// Those that run, the one using most memory first.
    pub containers: Vec<Container>,
    /// Running containers past the ones listed.
    pub more: usize,
    /// Those that do not run: stopped, or made and never started.
    pub stopped: Vec<Container>,
    /// Such containers past the ones listed.
    pub stopped_more: usize,
    /// The file on a Windows drive Docker keeps all it has in: images,
    /// volumes, containers.
    pub disk: Option<DiskFile>,
    /// What it keeps there, when that was asked for and told in time.
    pub space: Option<DockerSpace>,
}

impl Docker {
    /// What the listed containers use together.
    pub fn memory(&self) -> u64 {
        self.containers.iter().filter_map(|c| c.memory).sum()
    }

    /// The container of this id, running or not.
    pub fn by_id(&self, id: &str) -> Option<&Container> {
        self.containers
            .iter()
            .chain(&self.stopped)
            .find(|c| c.id == id)
    }
}

#[derive(Clone, Debug, Default)]
pub struct Vms {
    /// Those that are on first, then by name.
    pub machines: Vec<Vm>,
    /// WSL, when it is installed for this user.
    pub wsl: Option<Wsl>,
    /// Docker, when its engine answers.
    pub docker: Option<Docker>,
    pub notes: Vec<String>,
    pub took: Duration,
}

impl Vms {
    pub fn by_id(&self, id: &str) -> Option<&Vm> {
        self.machines.iter().find(|m| m.id.eq_ignore_ascii_case(id))
    }

    /// The machine a process is of, among those read. Without its id: the
    /// one its worker runs, or the only one that is on of the kind its
    /// name says.
    pub fn find(&self, which: &Which) -> Option<&Vm> {
        match which {
            Which::Id(id) => self.by_id(id),
            Which::Name { kind, worker } => self
                .machines
                .iter()
                .find(|m| m.on && m.worker == Some(*worker))
                .or_else(|| {
                    let kind = (*kind)?;
                    let mut of_kind = self.machines.iter().filter(|m| m.on && m.kind == kind);
                    let first = of_kind.next()?;
                    of_kind.next().is_none().then_some(first)
                }),
        }
    }

    /// The containers that run in this virtual machine.
    pub fn docker_in(&self, vm: &Vm) -> Option<&Docker> {
        let docker = self.docker.as_ref()?;
        let here = match &docker.place {
            Place::Wsl => vm.kind == VmKind::Wsl,
            Place::Machine(id) => vm.id.eq_ignore_ascii_case(id),
            Place::Unknown => false,
        };
        here.then_some(docker)
    }
}

/// What a reading is to tell beyond the machines, WSL's distributions and
/// Docker's containers: each costs time, and is asked for where it shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct More {
    /// What each distribution that runs says of itself: what it is, what
    /// it uses of its disk, whether something started from Windows runs
    /// in it. Without this, one of them is asked for what Linux says of
    /// the machine, and the others are left alone.
    pub distributions: bool,
    /// Their processes as well.
    pub processes: bool,
    /// What Docker keeps on its disk. The engine takes its time over
    /// that; where it takes long, the next reading has it.
    pub space: bool,
}

/// What one reading leaves for the next. What is a rate comes from two
/// readings (the processor time of a container or of a process in Linux,
/// what a container sends and writes), and how often a distribution's
/// files may be read depends on when they last were. Whoever reads in
/// this process reads through the same one.
#[cfg(windows)]
static KEPT: std::sync::LazyLock<std::sync::Mutex<imp::Kept>> =
    std::sync::LazyLock::new(Default::default);

/// The virtual machines, WSL's distributions and Docker's containers,
/// with as much more as is asked for. `wsl_on`: a vmmemWSL process is
/// there, so WSL's virtual machine runs (when Anabolic is not elevated,
/// nothing else says so). Rates are told from this process's second
/// reading on, where the one before is not minutes old.
pub fn read_more(wsl_on: bool, more: More) -> Vms {
    #[cfg(windows)]
    {
        let mut kept = KEPT.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        imp::read(&mut kept, wsl_on, more)
    }
    #[cfg(not(windows))]
    {
        let _ = (wsl_on, more);
        Vms::default()
    }
}

/// The same, with no more than the machines, the distributions and the
/// containers.
pub fn read(wsl_on: bool) -> Vms {
    read_more(wsl_on, More::default())
}

/// Whether WSL has a distribution for this user, running or not.
pub fn wsl_installed() -> bool {
    #[cfg(windows)]
    {
        imp::wsl_installed()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// What Docker keeps on its disk, asked now and waited for: its engine
/// may take seconds over it. None where no engine answers in time.
pub fn docker_space() -> Option<DockerSpace> {
    #[cfg(windows)]
    {
        imp::docker_space()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// What to call the virtual machine of this id in a list of processes:
/// Hyper-V's name for it, "WSL 2", or what runs it. None when it is not
/// known: Anabolic is not elevated, or this is not Windows.
pub fn label_of(id: &str) -> Option<String> {
    #[cfg(windows)]
    {
        imp::label_of(id)
    }
    #[cfg(not(windows))]
    {
        let _ = id;
        None
    }
}

/// A description for a process of a virtual machine: its file's own with
/// the machine's name, or for vmmem, which is no file, what it is.
pub fn describe(of_file: Option<&str>, label: Option<&str>) -> String {
    match (of_file, label) {
        (Some(file), Some(label)) => format!("{file}: {label}"),
        (Some(file), None) => file.to_string(),
        (None, Some(label)) => format!("Virtual machine: {label}"),
        (None, None) => "Virtual machine".to_string(),
    }
}

/// What a process is to its virtual machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// vmmem: the machine's memory and processor time, shown as a process.
    Memory,
    /// vmwp.exe: the worker that runs the machine.
    Worker,
}

/// What says which machine a process is of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Which {
    /// The machine's id: the process runs as the machine's own account.
    Id(String),
    /// Where the accounts are not told (Anabolic is not elevated): what
    /// the process's name says (vmmemWSL is WSL's machine; a plain vmmem
    /// and a vmwp.exe are some machine's), and the process id of the
    /// machine's worker: the vmwp.exe itself, or the one that started the
    /// vmmem. Hyper-V says which worker runs which of its machines.
    Name { kind: Option<VmKind>, worker: u32 },
}

fn is_vmmem(name: &str) -> bool {
    name.get(..5)
        .is_some_and(|head| head.eq_ignore_ascii_case("vmmem"))
}

/// The virtual machine a process belongs to and what it is to it. None
/// for every other process.
pub fn of_process(p: &ProcessInfo) -> Option<(Which, Role)> {
    match p.user_sid.as_deref() {
        Some(sid) => {
            let id = id_of_sid(sid)?;
            let role = if is_vmmem(&p.name) {
                Role::Memory
            } else {
                Role::Worker
            };
            Some((Which::Id(id), role))
        }
        None => {
            let (kind, role) = by_name(&p.name)?;
            let worker = match role {
                Role::Worker => p.pid,
                Role::Memory => p.ppid,
            };
            Some((Which::Name { kind, worker }, role))
        }
    }
}

/// A virtual machine's process by its name alone, for where the account it
/// runs as is not told: what it is to its machine, and the machine's kind
/// where the name says. Windows calls a machine's memory "vmmem" with or
/// without more after it and no ".exe" (it is no file), and its worker
/// vmwp.exe.
pub fn by_name(name: &str) -> Option<(Option<VmKind>, Role)> {
    if cfg!(not(windows)) {
        None
    } else if is_vmmem(name) && !name.contains('.') {
        Some((kind_of_process(name), Role::Memory))
    } else if name.eq_ignore_ascii_case("vmwp.exe") {
        Some((None, Role::Worker))
    } else {
        None
    }
}

/// The process that stands for a virtual machine's memory: the vmmem that
/// runs as the machine's account. Where the accounts are not told, the one
/// the machine's worker started, or the one whose name says its kind, if
/// there is one of that name only: two users' WSL machines are both
/// "vmmemWSL".
pub fn memory_process<'a>(vm: &Vm, processes: &'a [ProcessInfo]) -> Option<&'a ProcessInfo> {
    let mut named = None;
    let mut so_named = 0;
    for p in processes.iter().filter(|p| p.state != ProcState::Exited) {
        match of_process(p) {
            Some((Which::Id(id), Role::Memory)) if id == vm.id => return Some(p),
            Some((Which::Name { kind, worker }, Role::Memory)) => {
                if vm.worker == Some(worker) {
                    return Some(p);
                }
                if kind == Some(vm.kind) {
                    named = Some(p);
                    so_named += 1;
                }
            }
            _ => {}
        }
    }
    named.filter(|_| so_named == 1)
}

/// How long a virtual machine has run: Hyper-V's as Windows says it,
/// another's for as long as its vmmem process is old. `now`: the time in
/// the units a process's start is in (100 ns).
pub fn up(vm: &Vm, processes: &[ProcessInfo], now: i64) -> Option<Duration> {
    vm.up.or_else(|| {
        let started = memory_process(vm, processes)?.key.create_time;
        (started > 0 && now > started).then(|| Duration::from_nanos((now - started) as u64 * 100))
    })
}

/// Whether WSL's virtual machine runs: its vmmemWSL process is there.
pub fn wsl_runs(processes: &[ProcessInfo]) -> bool {
    processes
        .iter()
        .any(|p| p.state != ProcState::Exited && kind_of_process(&p.name) == Some(VmKind::Wsl))
}

/// The memory a virtual machine holds now: Hyper-V's as Windows says it,
/// another's as its vmmem process has it in memory.
pub fn holds(vm: &Vm, processes: &[ProcessInfo]) -> Option<u64> {
    vm.memory.or_else(|| {
        memory_process(vm, processes)
            .map(|p| p.working_set)
            .filter(|bytes| *bytes > 0)
    })
}

/// What Windows has set aside for a virtual machine whose memory is a
/// process's (WSL's, a sandbox's): its vmmem's private bytes. That counts
/// against the commit limit whether it is in memory or not, and Windows
/// takes out of memory what such a machine has not touched for long, as it
/// does with any process: this can be many times what `holds` tells. None
/// for Hyper-V's own, whose memory is no process's and stays in memory.
pub fn committed(vm: &Vm, processes: &[ProcessInfo]) -> Option<u64> {
    if vm.memory.is_some() {
        return None;
    }
    memory_process(vm, processes)
        .map(|p| p.private_bytes)
        .filter(|bytes| *bytes > 0)
}

/// The id of the virtual machine a process belongs to, from the account
/// it runs as: Windows runs a virtual machine's worker (vmwp.exe) and its
/// memory (vmmem) as "NT VIRTUAL MACHINE\<id>", whose SID is S-1-5-83-1
/// followed by the id's 128 bits as four numbers.
pub fn id_of_sid(sid: &[u8]) -> Option<String> {
    // Revision, count, the authority's six bytes, then the numbers.
    let (&[revision, count], rest) = sid.split_first_chunk::<2>()?;
    let (authority, rest) = rest.split_first_chunk::<6>()?;
    if revision != 1 || count != 6 || *authority != [0, 0, 0, 0, 0, 5] || rest.len() != 24 {
        return None;
    }
    let sub: Vec<u32> = rest
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| u32::from_le_bytes(*b))
        .collect();
    if sub[0] != 83 || sub[1] != 1 {
        return None;
    }
    let tail: Vec<u8> = sub[4..6].iter().flat_map(|n| n.to_le_bytes()).collect();
    Some(format!(
        "{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{}",
        sub[2],
        sub[3] & 0xFFFF,
        sub[3] >> 16,
        tail[0],
        tail[1],
        tail[2..]
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<String>()
    ))
}

/// What a vmmem process's name says of its virtual machine, for when
/// Windows is not asked: "vmmemWSL" is WSL's. None for a plain "vmmem"
/// and for what is not one.
pub fn kind_of_process(name: &str) -> Option<VmKind> {
    let suffix = name
        .get(..5)
        .filter(|head| head.eq_ignore_ascii_case("vmmem"))
        .map(|_| &name[5..])?;
    match suffix {
        "" => None,
        s if s.eq_ignore_ascii_case("WSL") => Some(VmKind::Wsl),
        _ => Some(VmKind::Other),
    }
}

/// Whether a text is an id as Windows writes one: 8-4-4-4-12 hex digits.
pub(crate) fn is_guid(text: &str) -> bool {
    text.len() == 36
        && text.bytes().enumerate().all(|(at, b)| match at {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

/// One of the compute service's systems: a virtual machine that is there
/// now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct System {
    /// In capitals.
    pub id: String,
    pub name: Option<String>,
    /// What runs it: "VMMS" (Hyper-V's management service), "WSL".
    pub owner: String,
    /// Not said of Hyper-V's own.
    pub state: Option<String>,
}

impl System {
    pub(crate) fn kind(&self) -> VmKind {
        if self.owner.eq_ignore_ascii_case("VMMS") {
            VmKind::HyperV
        } else if self.owner.eq_ignore_ascii_case("WSL") {
            VmKind::Wsl
        } else {
            VmKind::Other
        }
    }

    /// What to call it.
    pub(crate) fn label(&self) -> String {
        let named = self
            .name
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty() && !is_guid(n));
        match self.kind() {
            VmKind::HyperV => named.unwrap_or(&self.id).to_string(),
            VmKind::Wsl => "WSL 2".to_string(),
            VmKind::Other => {
                // Windows Sandbox goes by its working name there.
                if self.owner.eq_ignore_ascii_case("Madrid") {
                    "Windows Sandbox".to_string()
                } else if let Some(name) = named {
                    name.to_string()
                } else if self.owner.trim().is_empty() {
                    "Virtual machine".to_string()
                } else {
                    format!("Run by {}", self.owner.trim())
                }
            }
        }
    }
}

/// The compute service's list, as it answers: the virtual machines in
/// it. A container that runs in a virtual machine of its own goes by the
/// id of that machine, which is the one its processes carry.
pub(crate) fn systems_of(json: &str) -> Vec<System> {
    let Ok(serde_json::Value::Array(list)) = serde_json::from_str(json) else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|s| {
            let text = |key: &str| s.get(key).and_then(|v| v.as_str());
            if !text("SystemType")?.eq_ignore_ascii_case("VirtualMachine") {
                return None;
            }
            let id = text("RuntimeId")
                .filter(|id| is_guid(id))
                .or_else(|| text("Id"))?;
            Some(System {
                id: id.to_ascii_uppercase(),
                name: text("Name").map(str::to_string),
                owner: text("Owner").unwrap_or("").to_string(),
                state: text("State").map(str::to_string),
            })
        })
        .collect()
}

/// A state of one of Hyper-V's as its management class numbers it, in
/// words, and whether the machine is on in it.
pub(crate) fn hyperv_state(state: i64) -> (String, bool) {
    let (words, on) = match state {
        2 => ("Running", true),
        3 => ("Off", false),
        4 => ("Shutting down", true),
        6 | 32779 => ("Saved", false),
        9 => ("Paused", true),
        10 => ("Starting", true),
        11 => ("Resetting", true),
        32773 | 32780 => ("Saving", true),
        32776 => ("Pausing", true),
        32777 => ("Resuming", true),
        other => return (format!("State {other}"), false),
    };
    (words.to_string(), on)
}

/// What `wsl --list --running --quiet` printed, as the names among those
/// installed: it writes UTF-16 unless told otherwise, and says so in
/// words when none runs.
pub(crate) fn running_of(output: &[u8], installed: &[String]) -> Vec<String> {
    let pairs = output.as_chunks::<2>().0;
    let wide = output.len() >= 2
        && output.len().is_multiple_of(2)
        && pairs.iter().filter(|pair| pair[1] == 0).count() * 2 > output.len() / 2;
    let text = if wide {
        let units: Vec<u16> = pairs.iter().map(|pair| u16::from_le_bytes(*pair)).collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(output).into_owned()
    };
    text.lines()
        .map(|line| line.trim().trim_start_matches('\u{feff}'))
        .filter_map(|line| {
            installed
                .iter()
                .find(|name| name.eq_ignore_ascii_case(line))
        })
        .cloned()
        .collect()
}

/// Where Docker's containers are, from what runs: the distribution
/// Docker Desktop (or Rancher Desktop, or Podman) keeps in WSL, or the
/// virtual machine Docker Desktop makes in Hyper-V.
pub(crate) fn place_of(wsl: Option<&Wsl>, machines: &[Vm]) -> Place {
    let in_wsl = wsl.is_some_and(|wsl| {
        wsl.distributions.iter().any(|d| {
            let name = d.name.to_ascii_lowercase();
            d.running
                && d.version == 2
                && (name == "docker-desktop"
                    || name == "rancher-desktop"
                    || name.starts_with("podman-machine"))
        })
    });
    if in_wsl {
        return Place::Wsl;
    }
    machines
        .iter()
        .find(|m| {
            m.on && m.kind == VmKind::HyperV && m.name.eq_ignore_ascii_case("DockerDesktopVM")
        })
        .map_or(Place::Unknown, |m| Place::Machine(m.id.clone()))
}

/// A size as .wslconfig writes it: "48GB", "512MB", or bytes.
fn size(text: &str) -> Option<u64> {
    let text = text.trim();
    let digits = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    let n: u64 = text[..digits].parse().ok()?;
    let unit = text[digits..].trim().to_ascii_uppercase();
    let shift = match unit.as_str() {
        "" | "B" => 0,
        "K" | "KB" => 10,
        "M" | "MB" => 20,
        "G" | "GB" => 30,
        "T" | "TB" => 40,
        _ => return None,
    };
    n.checked_mul(1 << shift)
}

/// What a .wslconfig sets for WSL's virtual machine.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Settings {
    /// The most memory the machine may take.
    pub memory: Option<u64>,
    /// How it gives memory back.
    pub reclaim: Option<String>,
    /// All it sets for the machine, each name as written there, with its
    /// value.
    pub set: Vec<(String, String)>,
}

/// The most settings kept of a .wslconfig, and the longest value.
const SETTINGS: usize = 40;
const SETTING: usize = 80;

pub(crate) fn wsl_settings(text: &str) -> Settings {
    let mut settings = Settings::default();
    let mut section = String::new();
    for line in text.lines() {
        let line = line.trim().trim_start_matches('\u{feff}');
        if line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = name.trim().to_ascii_lowercase();
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        // A comment may follow the value.
        let value = value.split('#').next().unwrap_or(value).trim();
        let key = key.trim();
        if !matches!(section.as_str(), "wsl2" | "experimental") || key.is_empty() {
            continue;
        }
        match key.to_ascii_lowercase().as_str() {
            "memory" if section == "wsl2" => settings.memory = size(value),
            "automemoryreclaim" => settings.reclaim = Some(value.to_ascii_lowercase()),
            _ => {}
        }
        // The file is anyone's to write: no more of it than shows.
        let value: String = value
            .chars()
            .filter(|c| !c.is_control())
            .take(SETTING)
            .collect();
        let known = settings
            .set
            .iter()
            .position(|(known, _)| known.eq_ignore_ascii_case(key));
        match known {
            // Written twice: the later line is the one WSL takes.
            Some(at) => settings.set[at].1 = value,
            None if settings.set.len() < SETTINGS => {
                let key: String = key
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(SETTING)
                    .collect();
                settings.set.push((key, value));
            }
            None => {}
        }
    }
    settings
}

/// What WSL noted of a distribution when it was installed, its kind and
/// its version ("ubuntu", "24.04"), as a name: "Ubuntu 24.04". None for
/// one it noted nothing of.
pub(crate) fn noted_os(flavor: Option<&str>, version: Option<&str>) -> Option<String> {
    let flavor = flavor.map(str::trim).filter(|f| !f.is_empty())?;
    let mut name: String = flavor
        .chars()
        .take(1)
        .flat_map(char::to_uppercase)
        .chain(flavor.chars().skip(1))
        .collect();
    if let Some(version) = version.map(str::trim).filter(|v| !v.is_empty()) {
        name.push(' ');
        name.push_str(version);
    }
    Some(clip(&name))
}

/// Linux's /proc/meminfo: what the machine has, what programs need of it
/// and what is only files kept cached.
pub(crate) fn linux_memory(text: &str) -> Option<LinuxMemory> {
    // Sizes are in kB there; a line without the unit counts something else.
    let field = |name: &str| -> Option<u64> {
        text.lines().find_map(|line| {
            let mut parts = line
                .strip_prefix(name)?
                .strip_prefix(':')?
                .split_whitespace();
            let kb: u64 = parts.next()?.parse().ok()?;
            (parts.next() == Some("kB")).then(|| kb.saturating_mul(1024))
        })
    };
    let total = field("MemTotal")?;
    let available = field("MemAvailable")?;
    // As `free` counts its "buff/cache", without what lives in memory only
    // (tmpfs), which cannot be given up.
    let cache = field("Buffers")
        .unwrap_or(0)
        .saturating_add(field("Cached").unwrap_or(0))
        .saturating_add(field("SReclaimable").unwrap_or(0))
        .saturating_sub(field("Shmem").unwrap_or(0));
    let swap = field("SwapTotal").unwrap_or(0);
    Some(LinuxMemory {
        total,
        used: total.saturating_sub(available),
        cache: cache.min(total),
        free: field("MemFree").unwrap_or(0).min(total),
        swap,
        swap_used: swap.saturating_sub(field("SwapFree").unwrap_or(0)),
    })
}

/// Whether a distribution's name can stand in the path of its file share
/// as it is: WSL allows letters, digits, '.', '-' and '_' in one.
pub(crate) fn share_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name != "."
        && name != ".."
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

/// An HTTP answer's status and body; a body sent in chunks is put
/// together. None for one that is cut short.
pub(crate) fn http_body(answer: &[u8]) -> Option<(u16, Vec<u8>)> {
    let split = answer.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = String::from_utf8_lossy(&answer[..split]);
    let status = head.split(' ').nth(1)?.parse().ok()?;
    let mut body = &answer[split + 4..];
    let chunked = head.lines().any(|l| {
        let l = l.to_ascii_lowercase();
        l.starts_with("transfer-encoding:") && l.contains("chunked")
    });
    if !chunked {
        return Some((status, body.to_vec()));
    }
    let mut out = Vec::new();
    loop {
        let line = body.windows(2).position(|w| w == b"\r\n")?;
        let digits = String::from_utf8_lossy(&body[..line]);
        let n = usize::from_str_radix(digits.split(';').next()?.trim(), 16).ok()?;
        body = &body[line + 2..];
        if n == 0 {
            break;
        }
        out.extend_from_slice(body.get(..n)?);
        // The chunk, then its line end.
        body = body.get(n + 2..).unwrap_or(&[]);
    }
    Some((status, out))
}

/// The value of a header, "Server" say.
pub(crate) fn http_header(answer: &[u8], name: &str) -> Option<String> {
    let split = answer.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = String::from_utf8_lossy(&answer[..split]);
    head.lines().find_map(|l| {
        let (key, value) = l.split_once(':')?;
        key.trim()
            .eq_ignore_ascii_case(name)
            .then(|| value.trim().to_string())
    })
}

/// The longest name or image shown of a container: they are another
/// program's words.
const WORDS: usize = 120;

pub(crate) fn clip(text: &str) -> String {
    let clean: String = text.chars().filter(|c| !c.is_control()).collect();
    if clean.chars().count() <= WORDS {
        return clean;
    }
    let mut cut: String = clean.chars().take(WORDS - 1).collect();
    cut.push('\u{2026}');
    cut
}

/// Docker's answer to /containers/json: what is told of each container
/// there, those that do not run among them when they were asked for.
pub(crate) fn containers_of(json: &[u8]) -> Vec<Container> {
    let Ok(serde_json::Value::Array(list)) = serde_json::from_slice(json) else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|c| {
            let text = |key: &str| c.get(key).and_then(|v| v.as_str()).unwrap_or("");
            let id = text("Id");
            // An id goes into the next question's address.
            if id.is_empty() || id.len() > 128 || !id.bytes().all(|b| b.is_ascii_alphanumeric()) {
                return None;
            }
            let name = c
                .get("Names")
                .and_then(|n| n.as_array())
                .and_then(|n| n.first())
                .and_then(|n| n.as_str())
                .map(|n| n.trim_start_matches('/'))
                .filter(|n| !n.is_empty())
                .map_or_else(|| id.chars().take(12).collect(), clip);
            let label = |key: &str| {
                c.get("Labels")
                    .and_then(|labels| labels.get(key))
                    .and_then(|v| v.as_str())
                    .filter(|v| !v.is_empty())
                    .map(clip)
            };
            Some(Container {
                id: id.to_string(),
                name,
                image: clip(text("Image")),
                status: clip(text("Status")),
                // What Docker counts as in use. An engine that tells no
                // state lists only what runs.
                running: matches!(text("State"), "" | "running" | "paused" | "restarting"),
                ports: docker::ports(c.get("Ports")),
                project: label("com.docker.compose.project"),
                service: label("com.docker.compose.service"),
                ..Container::default()
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ProcKey;

    /// A SID as its bytes: S-1-5-(the numbers).
    fn sid(numbers: &[u32]) -> Vec<u8> {
        let mut out = vec![1, numbers.len() as u8, 0, 0, 0, 0, 0, 5];
        for n in numbers {
            out.extend_from_slice(&n.to_le_bytes());
        }
        out
    }

    const LAB: [u32; 6] = [83, 1, 1532989621, 1197368433, 2402881462, 2631818566];
    const LINUX: [u32; 6] = [83, 1, 651684201, 1151562352, 5589433, 3763783194];

    #[test]
    fn a_virtual_machines_id_is_read_from_its_account() {
        // As Windows names the accounts of two that ran here.
        assert_eq!(
            id_of_sid(&sid(&LAB)).as_deref(),
            Some("5B5F90B5-6471-475E-B60F-398F465DDE9C")
        );
        assert_eq!(
            id_of_sid(&sid(&LINUX)).as_deref(),
            Some("26D7E969-7270-44A3-B949-55001AC656E0")
        );
        // SYSTEM, a user, a service: not a virtual machine's.
        assert_eq!(id_of_sid(&sid(&[18])), None);
        assert_eq!(id_of_sid(&sid(&[21, 1, 2, 3, 1001])), None);
        assert_eq!(id_of_sid(&sid(&[80, 1, 2, 3, 4, 5])), None);
        assert_eq!(id_of_sid(&[]), None);
        assert_eq!(id_of_sid(&[1, 6, 0, 0, 0, 0, 0, 5, 83]), None);
        assert!(is_guid("5B5F90B5-6471-475E-B60F-398F465DDE9C"));
        assert!(!is_guid("5B5F90B5-6471-475E-B60F-398F465DDE9"));
        assert!(!is_guid("5B5F90B5x6471-475E-B60F-398F465DDE9C"));
        assert!(!is_guid("DESKTOP-ABCDEFG"));
    }

    fn process(pid: u32, name: &str, sid: Option<&[u32]>, working_set: u64) -> ProcessInfo {
        let key = ProcKey {
            pid,
            create_time: 1,
        };
        ProcessInfo {
            user_sid: sid.map(|numbers| self::sid(numbers).into()),
            working_set,
            // Set aside for it: five times what it has in memory.
            private_bytes: working_set * 5,
            ..ProcessInfo::blank(key, 4, name.into())
        }
    }

    #[test]
    fn a_process_says_whose_it_is() {
        assert_eq!(kind_of_process("vmmemWSL"), Some(VmKind::Wsl));
        assert_eq!(kind_of_process("vmmemCmZygote"), Some(VmKind::Other));
        assert_eq!(kind_of_process("vmmem"), None);
        assert_eq!(kind_of_process("vmwp.exe"), None);
        assert_eq!(kind_of_process("vm"), None);

        let lab = "5B5F90B5-6471-475E-B60F-398F465DDE9C".to_string();
        let processes = [
            process(8, "vmwp.exe", Some(&LAB), 30 << 20),
            process(12, "vmmem", Some(&LAB), 0),
            process(16, "vmmemWSL", Some(&LINUX), 7 << 30),
            process(20, "notepad.exe", Some(&[21, 1, 2, 3, 1001]), 9 << 20),
            process(24, "System", None, 1 << 20),
        ];
        assert_eq!(
            of_process(&processes[0]),
            Some((Which::Id(lab.clone()), Role::Worker))
        );
        assert_eq!(
            of_process(&processes[1]),
            Some((Which::Id(lab.clone()), Role::Memory))
        );
        assert_eq!(of_process(&processes[3]), None);
        assert_eq!(of_process(&processes[4]), None);
        assert!(wsl_runs(&processes));
        assert!(!wsl_runs(&processes[..2]));

        // Hyper-V's own holds what Windows says, not its process's nothing;
        // WSL's holds what its process has in memory.
        let mut vm = Vm {
            id: lab,
            name: "Lab".into(),
            kind: VmKind::HyperV,
            state: "Running".into(),
            on: true,
            memory: Some(4 << 30),
            up: None,
            worker: None,
        };
        assert_eq!(memory_process(&vm, &processes).map(|p| p.pid), Some(12));
        assert_eq!(holds(&vm, &processes), Some(4 << 30));
        assert_eq!(committed(&vm, &processes), None);
        vm.memory = None;
        assert_eq!(holds(&vm, &processes), None);
        assert_eq!(committed(&vm, &processes), None);
        vm.id = "26D7E969-7270-44A3-B949-55001AC656E0".into();
        assert_eq!(holds(&vm, &processes), Some(7 << 30));
        // What is set aside for it is its process's own, in memory or not.
        assert_eq!(committed(&vm, &processes), Some(35 << 30));
        // It has run for as long as its process is old (started at 1), or
        // as Windows says where it does.
        assert_eq!(
            up(&vm, &processes, 30_000_001),
            Some(Duration::from_secs(3))
        );
        assert_eq!(up(&vm, &processes, 0), None);
        vm.up = Some(Duration::from_secs(60));
        assert_eq!(
            up(&vm, &processes, 30_000_001),
            Some(Duration::from_secs(60))
        );

        assert_eq!(describe(None, Some("Lab")), "Virtual machine: Lab");
        assert_eq!(
            describe(Some("Virtual Machine Worker Process"), Some("Lab")),
            "Virtual Machine Worker Process: Lab"
        );
        assert_eq!(describe(None, None), "Virtual machine");
        assert_eq!(describe(Some("Worker"), None), "Worker");
    }

    /// Without administrator rights no process says which account it runs
    /// as: what a name says has to do.
    #[cfg(windows)]
    #[test]
    fn a_name_says_enough_where_the_accounts_are_not_told() {
        assert_eq!(by_name("vmmemWSL"), Some((Some(VmKind::Wsl), Role::Memory)));
        assert_eq!(by_name("vmmem"), Some((None, Role::Memory)));
        assert_eq!(by_name("vmwp.exe"), Some((None, Role::Worker)));
        // A file somebody called so is a program like any other.
        assert_eq!(by_name("vmmem.exe"), None);
        assert_eq!(by_name("vmmemWSL.exe"), None);
        assert_eq!(by_name("notepad.exe"), None);

        let machine = |id: &str, kind: VmKind, memory: Option<u64>, worker: Option<u32>| Vm {
            id: id.into(),
            name: kind.label().into(),
            kind,
            state: "Running".into(),
            on: true,
            memory,
            up: None,
            worker,
        };
        let lab = "5B5F90B5-6471-475E-B60F-398F465DDE9C";
        let mut read = Vms {
            machines: vec![
                // Hyper-V says which process runs its machine.
                machine(lab, VmKind::HyperV, Some(4 << 30), Some(8)),
                machine(
                    "4C0D7B3A-ACF1-4A52-B854-96713F4DFBAA",
                    VmKind::HyperV,
                    None,
                    None,
                ),
                // As WSL's is listed for one who is no administrator.
                machine("", VmKind::Wsl, None, None),
            ],
            ..Default::default()
        };
        // Started by: the worker 8 its machine's memory, 12; another
        // worker, 40, of a machine Hyper-V said no worker of, its memory.
        let started_by = |mut p: ProcessInfo, ppid: u32| {
            p.ppid = ppid;
            p
        };
        let mut processes = vec![
            process(8, "vmwp.exe", None, 30 << 20),
            started_by(process(12, "vmmem", None, 0), 8),
            started_by(process(16, "vmmemWSL", None, 7 << 30), 36),
            process(20, "notepad.exe", None, 9 << 20),
            process(40, "vmwp.exe", None, 30 << 20),
            started_by(process(44, "vmmem", None, 0), 40),
        ];
        let wsl = Which::Name {
            kind: Some(VmKind::Wsl),
            worker: 36,
        };
        assert_eq!(of_process(&processes[2]), Some((wsl.clone(), Role::Memory)));
        assert_eq!(of_process(&processes[3]), None);
        // WSL's machine is found by its process's name, and the process by
        // the machine's kind.
        assert_eq!(read.find(&wsl).map(|m| m.kind), Some(VmKind::Wsl));
        assert_eq!(
            memory_process(&read.machines[2], &processes).map(|p| p.pid),
            Some(16)
        );
        assert_eq!(holds(&read.machines[2], &processes), Some(7 << 30));
        assert_eq!(
            up(&read.machines[2], &processes, 30_000_001),
            Some(Duration::from_secs(3))
        );
        // Hyper-V's by the worker: the worker itself and the memory it
        // started are that machine's. Without a worker told, none is
        // guessed at.
        for at in [0, 1] {
            let (which, _) = of_process(&processes[at]).unwrap();
            assert_eq!(read.find(&which).map(|m| m.id.as_str()), Some(lab));
        }
        assert_eq!(
            memory_process(&read.machines[0], &processes).map(|p| p.pid),
            Some(12)
        );
        assert_eq!(holds(&read.machines[0], &processes), Some(4 << 30));
        for at in [4, 5] {
            let (which, _) = of_process(&processes[at]).unwrap();
            assert_eq!(read.find(&which), None);
        }
        assert!(memory_process(&read.machines[1], &processes).is_none());
        // Two of WSL's (two users are signed in): whose is whose is not
        // known.
        processes.push(started_by(process(24, "vmmemWSL", None, 2 << 30), 48));
        assert!(memory_process(&read.machines[2], &processes).is_none());
        read.machines.push(machine("", VmKind::Wsl, None, None));
        assert_eq!(read.find(&wsl), None);
        // An account that is told goes before a name.
        let own = process(28, "vmmemWSL", Some(&LINUX), 5 << 30);
        assert_eq!(
            of_process(&own),
            Some((
                Which::Id("26D7E969-7270-44A3-B949-55001AC656E0".into()),
                Role::Memory
            ))
        );
    }

    #[test]
    fn reads_the_compute_services_list() {
        // As it answered here, with other names.
        let json = r#"[{"Id":"26D7E969-7270-44A3-B949-55001AC656E0","SystemType":"VirtualMachine",
            "Owner":"WSL","RuntimeId":"26d7e969-7270-44a3-b949-55001ac656e0","State":"Running"},
            {"Id":"5B5F90B5-6471-475E-B60F-398F465DDE9C","SystemType":"VirtualMachine","Name":"Lab",
            "Owner":"VMMS","RuntimeId":"5b5f90b5-6471-475e-b60f-398f465dde9c",
            "MemoryTopology":{"GpaMappingSizeInPages":0}},
            {"Id":"0f3a9c","SystemType":"Container","Owner":"docker","State":"Running"},
            {"Id":"9be1c2d3","SystemType":"VirtualMachine","Owner":"containerd-shim-runhcs-v1",
            "RuntimeId":"11111111-2222-3333-4444-555555555555","State":"Running"},
            {"Id":"AAAAAAAA-2222-3333-4444-555555555555","SystemType":"VirtualMachine","Owner":"Madrid",
            "RuntimeId":"aaaaaaaa-2222-3333-4444-555555555555","State":"Running"}]"#;
        let systems = systems_of(json);
        assert_eq!(systems.len(), 4);
        assert_eq!(systems[0].kind(), VmKind::Wsl);
        assert_eq!(systems[0].label(), "WSL 2");
        assert_eq!(systems[0].state.as_deref(), Some("Running"));
        assert_eq!(systems[1].kind(), VmKind::HyperV);
        assert_eq!(systems[1].label(), "Lab");
        assert_eq!(systems[1].id, "5B5F90B5-6471-475E-B60F-398F465DDE9C");
        assert_eq!(systems[1].state, None);
        // A container in a virtual machine of its own: by that machine's id.
        assert_eq!(systems[2].id, "11111111-2222-3333-4444-555555555555");
        assert_eq!(systems[2].kind(), VmKind::Other);
        assert_eq!(systems[2].label(), "Run by containerd-shim-runhcs-v1");
        assert_eq!(systems[3].label(), "Windows Sandbox");
        assert!(systems_of("").is_empty());
        assert!(systems_of("{}").is_empty());

        assert_eq!(hyperv_state(2), ("Running".to_string(), true));
        assert_eq!(hyperv_state(3), ("Off".to_string(), false));
        assert_eq!(hyperv_state(6), ("Saved".to_string(), false));
        assert_eq!(hyperv_state(9), ("Paused".to_string(), true));
        assert_eq!(hyperv_state(777), ("State 777".to_string(), false));
    }

    #[test]
    fn reads_which_distributions_run() {
        let installed = [
            "docker-desktop".to_string(),
            "Ubuntu-22.04".to_string(),
            "Old".to_string(),
        ];
        let utf16 =
            |text: &str| -> Vec<u8> { text.encode_utf16().flat_map(|u| u.to_le_bytes()).collect() };
        assert_eq!(
            running_of(&utf16("docker-desktop\r\nUbuntu-22.04\r\n"), &installed),
            ["docker-desktop", "Ubuntu-22.04"]
        );
        // Told to write UTF-8 (WSL_UTF8), it does.
        assert_eq!(running_of(b"ubuntu-22.04\n", &installed), ["Ubuntu-22.04"]);
        // Its words when none runs are no distribution.
        assert!(
            running_of(
                &utf16("There are no running distributions.\r\n"),
                &installed
            )
            .is_empty()
        );
        assert!(running_of(b"", &installed).is_empty());

        let wsl = |names: &[(&str, bool)]| Wsl {
            distributions: names
                .iter()
                .map(|(name, running)| Distribution {
                    name: name.to_string(),
                    version: 2,
                    running: *running,
                    ..Distribution::default()
                })
                .collect(),
            ..Wsl::default()
        };
        let vm = |name: &str, on: bool| Vm {
            worker: None,
            id: "11111111-2222-3333-4444-555555555555".into(),
            name: name.into(),
            kind: VmKind::HyperV,
            state: String::new(),
            on,
            memory: None,
            up: None,
        };
        let running = wsl(&[("docker-desktop", true), ("Ubuntu", true)]);
        assert_eq!(place_of(Some(&running), &[]), Place::Wsl);
        let stopped = wsl(&[("docker-desktop", false), ("Ubuntu", true)]);
        assert_eq!(place_of(Some(&stopped), &[]), Place::Unknown);
        assert_eq!(
            place_of(Some(&stopped), &[vm("DockerDesktopVM", true)]),
            Place::Machine("11111111-2222-3333-4444-555555555555".into())
        );
        assert_eq!(
            place_of(None, &[vm("DockerDesktopVM", false)]),
            Place::Unknown
        );
    }

    #[test]
    fn reads_what_wslconfig_says_of_memory() {
        let text = "[wsl2]\n# 48 GB is enough.\nmemory=48GB\nprocessors = 8\n\n\
                    [experimental]\nautoMemoryReclaim=gradual  # slowly\n";
        let read = wsl_settings(text);
        assert_eq!(
            (read.memory, read.reclaim.as_deref()),
            (Some(48 << 30), Some("gradual"))
        );
        // All it sets for the machine, as written.
        let set = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        };
        assert_eq!(
            read.set,
            set(&[
                ("memory", "48GB"),
                ("processors", "8"),
                ("autoMemoryReclaim", "gradual")
            ])
        );
        let read = wsl_settings("[wsl2]\nMemory = 512MB # small\nmemory=1GB\n=3\nswap=0");
        assert_eq!((read.memory, read.reclaim), (Some(1 << 30), None));
        // Written twice: once, with the later value.
        assert_eq!(read.set, set(&[("Memory", "1GB"), ("swap", "0")]));
        // A memory line of another section is not the limit, and what is
        // for a distribution is not for the machine.
        assert_eq!(
            wsl_settings("[other]\nmemory=4GB\n[boot]\nsystemd=true"),
            Settings::default()
        );
        assert_eq!(wsl_settings(""), Settings::default());
        // No more of a value than shows.
        let long = wsl_settings(&format!("[wsl2]\nkernel={}\u{7}", "k".repeat(500)));
        assert_eq!(long.set[0].1.chars().count(), SETTING);
        let wsl = Wsl {
            settings: set(&[("networkingMode", "mirrored")]),
            ..Wsl::default()
        };
        assert_eq!(wsl.setting("networkingmode"), Some("mirrored"));
        assert_eq!(wsl.setting("swap"), None);

        assert_eq!(
            noted_os(Some("ubuntu"), Some("24.04")).as_deref(),
            Some("Ubuntu 24.04")
        );
        assert_eq!(noted_os(Some(" debian "), None).as_deref(), Some("Debian"));
        assert_eq!(
            noted_os(Some("Alpine"), Some(" ")).as_deref(),
            Some("Alpine")
        );
        assert_eq!(noted_os(None, Some("24.04")), None);
        assert_eq!(noted_os(Some(""), Some("1")), None);
        assert_eq!(size("8G"), Some(8 << 30));
        assert_eq!(size("1048576"), Some(1 << 20));
        assert_eq!(size("lots"), None);
        assert_eq!(size("99999999999TB"), None);
    }

    #[test]
    fn reads_what_linux_says_of_its_memory() {
        // As a WSL kernel writes it: 47 GB, most of it files kept cached.
        let text = "MemTotal:       49326180 kB\nMemFree:        16302036 kB\n\
                    MemAvailable:   46362232 kB\nBuffers:         1767044 kB\n\
                    Cached:         27149088 kB\nSwapCached:          656 kB\n\
                    SwapTotal:      12582912 kB\nSwapFree:       12570284 kB\n\
                    Shmem:             35900 kB\nSReclaimable:    1689856 kB\n\
                    HugePages_Total:       0\nHugepagesize:       2048 kB\n";
        let m = linux_memory(text).unwrap();
        assert_eq!(m.total, 49326180 * 1024);
        assert_eq!(m.used, (49326180 - 46362232) * 1024);
        assert_eq!(m.cache, (1767044 + 27149088 + 1689856 - 35900) * 1024);
        assert_eq!(m.free, 16302036 * 1024);
        assert_eq!(m.swap, 12582912 * 1024);
        assert_eq!(m.swap_used, (12582912 - 12570284) * 1024);
        // SwapCached is not Cached, and a count of pages is not a size.
        assert_eq!(
            linux_memory("MemTotal: 8 kB\nMemAvailable: 8 kB\nSwapCached: 4 kB\nCached: 2"),
            Some(LinuxMemory {
                total: 8192,
                ..LinuxMemory::default()
            })
        );
        // Not that file at all.
        assert_eq!(linux_memory("MemTotal: 8 kB"), None);
        assert_eq!(linux_memory(""), None);

        assert!(share_name("Ubuntu-22.04"));
        assert!(share_name("docker-desktop"));
        assert!(!share_name(""));
        assert!(!share_name(".."));
        assert!(!share_name(r"a\b"));
        assert!(!share_name("a b"));
        assert!(!share_name("ä"));
    }

    #[test]
    fn puts_an_answer_sent_in_chunks_together() {
        let answer = b"HTTP/1.1 200 OK\r\nServer: Docker/28.3.2 (linux)\r\n\
                       Transfer-Encoding: chunked\r\n\r\n5\r\n[{\"Id\r\n3;x=1\r\n\":1\r\n2\r\n}]\r\n0\r\n\r\n";
        let (status, body) = http_body(answer).unwrap();
        assert_eq!(status, 200);
        assert_eq!(body, b"[{\"Id\":1}]");
        assert_eq!(
            http_header(answer, "server").as_deref(),
            Some("Docker/28.3.2 (linux)")
        );
        // One sent whole.
        let plain = b"HTTP/1.1 404 Not Found\r\nContent-Length: 2\r\n\r\nno";
        assert_eq!(http_body(plain), Some((404, b"no".to_vec())));
        // Cut short: what there is of it is not taken for all of it.
        assert_eq!(
            http_body(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n9\r\nabc"),
            None
        );
        assert_eq!(http_body(b"nothing"), None);
    }

    #[test]
    fn reads_dockers_containers_and_their_memory() {
        let list = br#"[{"Id":"3fb1c46c4e237c5ead976d42bb568ba8951ab09052b962afbc00deb75c44e441",
            "Names":["/web-1"],"Image":"web:local","State":"running","Status":"Up About an hour",
            "Ports":[{"IP":"127.0.0.1","PrivatePort":80,"PublicPort":8080,"Type":"tcp"}],
            "Labels":{"com.docker.compose.project":"shop","com.docker.compose.service":"web"}},
            {"Id":"aa11","Names":[],"Image":"db:16","State":"exited","Status":"Exited (0) 3 hours ago"},
            {"Id":"bb22","Names":["/old"],"Image":"x","Status":"Up 2 days"},
            {"Id":"../version","Names":["/sly"],"Image":"x","Status":"Up"}]"#;
        let containers = containers_of(list);
        // One whose id is no id is left out: the id goes into an address.
        assert_eq!(containers.len(), 3);
        assert_eq!(containers[0].id.len(), 64);
        assert_eq!(
            containers[0],
            Container {
                id: "3fb1c46c4e237c5ead976d42bb568ba8951ab09052b962afbc00deb75c44e441".into(),
                name: "web-1".into(),
                image: "web:local".into(),
                status: "Up About an hour".into(),
                running: true,
                ports: vec!["127.0.0.1:8080\u{2192}80".into()],
                project: Some("shop".into()),
                service: Some("web".into()),
                ..Container::default()
            }
        );
        // One without a name goes by its id; one that has ended does not
        // run, and one of an engine that tells no state does.
        assert_eq!(containers[1].name, "aa11");
        assert!(!containers[1].running);
        assert!(containers[2].running);
        assert_eq!(containers[1].project, None);
        assert!(containers_of(b"{\"message\":\"no\"}").is_empty());
        assert_eq!(clip(&"n".repeat(500)).chars().count(), WORDS);
        assert_eq!(clip("a\u{1b}[31mb\r\n"), "a[31mb");

        let docker = Docker {
            containers: vec![
                Container {
                    id: "a".into(),
                    memory: Some(5),
                    ..Container::default()
                },
                Container::default(),
                Container {
                    memory: Some(7),
                    ..Container::default()
                },
            ],
            stopped: vec![Container {
                id: "s".into(),
                name: "ended".into(),
                ..Container::default()
            }],
            ..Docker::default()
        };
        assert_eq!(docker.memory(), 12);
        assert_eq!(docker.by_id("a").and_then(|c| c.memory), Some(5));
        assert_eq!(docker.by_id("s").map(|c| c.name.as_str()), Some("ended"));
        assert!(docker.by_id("none").is_none());
    }

    #[test]
    fn a_disks_file_may_be_larger_than_what_linux_uses_in_it() {
        let with = |size: Option<u64>, used: Option<u64>| Distribution {
            disk: size.map(|size| DiskFile {
                path: r"C:\wsl\ext4.vhdx".into(),
                size,
            }),
            used,
            ..Distribution::default()
        };
        assert_eq!(with(Some(88), Some(74)).slack(), Some(14));
        // Never less than nothing: Linux counts what the file has not
        // been given yet.
        assert_eq!(with(Some(10), Some(12)).slack(), Some(0));
        // Not running: Linux does not say.
        assert_eq!(with(Some(88), None).slack(), None);
        assert_eq!(with(None, Some(74)).slack(), None);
    }
}
