// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! Where the virtual machines are read from.
//!
//! - What runs now, with Hyper-V's names: the compute service's list, the
//!   one `hcsdiag list` prints. A few milliseconds.
//! - Hyper-V's own, running or not, with the memory each holds: its
//!   management classes in WMI.
//! - WSL's distributions: its registry key for the names, `wsl --list
//!   --running` for which run, .wslconfig for the limit.
//! - Docker's containers: its engine, asked over its pipe as `docker ps`
//!   and `docker stats` ask it.

use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{E_ACCESSDENIED, HANDLE, HLOCAL, LocalFree};
use windows::Win32::System::IO::CancelIoEx;
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
use windows::core::{HRESULT, PCSTR, PCWSTR, PWSTR, s, w};

use super::docker::{Before, figures_of, memory_of_machine, platform_of, space_of};
use super::share::{Ask, Share, disk_file};
use super::{
    Container, DiskFile, Distribution, Docker, DockerSpace, More, System, Vm, VmKind, Vms, Wsl,
    clip, containers_of, http_body, http_header, hyperv_state, is_guid, noted_os, place_of,
    running_of, systems_of, wsl_settings,
};
use crate::reg;
use crate::wmi::Wmi;

/// How long the compute service may take over its list.
const LIST_MS: u32 = 5_000;
/// How long `wsl --list` may take: with its service stuck it never ends.
const WSL_TIME: Duration = Duration::from_secs(4);
/// How long Docker's engine may take over all that is asked of it.
const DOCKER_TIME: Duration = Duration::from_secs(4);
/// How long the engine's word on what it is, and on what its machine has,
/// is kept.
const ENGINE_EVERY: Duration = Duration::from_secs(300);
/// How long what the engine keeps on its disk is taken as told: it takes
/// its time over that, and it changes slowly.
const SPACE_EVERY: Duration = Duration::from_secs(60);
/// How long a reading waits for that, and how long the engine may take.
const SPACE_WAIT: Duration = Duration::from_millis(1500);
const SPACE_TIME: Duration = Duration::from_secs(20);
/// Docker's engine as Docker Desktop, Docker's own service, Rancher
/// Desktop and Podman's stand-in for it all answer.
const DOCKER: &str = r"\\.\pipe\docker_engine";
/// The most of one answer that is read.
const ANSWER_MAX: usize = 8 << 20;
/// The most containers listed, each asked for what it uses.
const CONTAINERS: usize = 100;
/// The most listed of those that do not run.
const STOPPED: usize = 20;
const LXSS: &str = r"Software\Microsoft\Windows\CurrentVersion\Lxss";
/// Where WSL, installed as it is now, notes its version.
const LXSS_INSTALLED: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Lxss\MSI";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// SECURITY_IDENTIFICATION: what answers on a pipe may learn who asks,
/// and may not act as them. Anabolic runs elevated; a pipe's name is
/// anyone's to take.
const IDENTIFY_ONLY: u32 = 0x0001_0000;
const ERROR_PIPE_BUSY: i32 = 231;

/// What Docker's engine said it is.
struct Engine {
    at: Instant,
    /// Its "Server" header then: when another answers, it is asked anew.
    server: String,
    platform: Option<String>,
    /// All the memory its machine has.
    memory: Option<u64>,
}

/// What one reading leaves for the next.
#[derive(Default)]
pub(super) struct Kept {
    share: Share,
    containers: Before,
    engine: Option<Engine>,
    space: Arc<Mutex<Option<(Instant, DockerSpace)>>>,
    asking_space: Arc<AtomicBool>,
}

type CreateOperation = unsafe extern "system" fn(*const c_void, *const c_void) -> *mut c_void;
type CloseOperation = unsafe extern "system" fn(*mut c_void);
type Enumerate = unsafe extern "system" fn(PCWSTR, *mut c_void) -> HRESULT;
type WaitForResult = unsafe extern "system" fn(*mut c_void, u32, *mut PWSTR) -> HRESULT;

/// The compute service's interface, as much of it as lists.
struct Compute {
    create: CreateOperation,
    close: CloseOperation,
    enumerate: Enumerate,
    wait: WaitForResult,
}

/// From System32 only. Not there on a Windows older than 10 1809: no
/// virtual machines are listed then.
fn compute() -> Option<&'static Compute> {
    static LOADED: OnceLock<Option<Compute>> = OnceLock::new();
    LOADED
        .get_or_init(|| unsafe {
            type Raw = unsafe extern "system" fn() -> isize;
            let library =
                LoadLibraryExW(w!("computecore.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
            let symbol = |name: PCSTR| GetProcAddress(library, name);
            Some(Compute {
                create: std::mem::transmute::<Raw, CreateOperation>(symbol(s!(
                    "HcsCreateOperation"
                ))?),
                close: std::mem::transmute::<Raw, CloseOperation>(symbol(s!("HcsCloseOperation"))?),
                enumerate: std::mem::transmute::<Raw, Enumerate>(symbol(s!(
                    "HcsEnumerateComputeSystems"
                ))?),
                wait: std::mem::transmute::<Raw, WaitForResult>(symbol(s!(
                    "HcsWaitForOperationResult"
                ))?),
            })
        })
        .as_ref()
}

/// Why the compute service gave no list.
enum Refused {
    /// Only an administrator may ask.
    Denied,
    Other(String),
}

/// The virtual machines that are there now, as the compute service lists
/// them.
fn systems() -> Result<Vec<System>, Refused> {
    let Some(api) = compute() else {
        return Ok(Vec::new());
    };
    let refused = |result: HRESULT| {
        if result == E_ACCESSDENIED {
            Refused::Denied
        } else {
            Refused::Other(crate::util::error_text(&windows::core::Error::from(result)))
        }
    };
    unsafe {
        let operation = (api.create)(std::ptr::null(), std::ptr::null());
        if operation.is_null() {
            return Err(Refused::Other("no operation could be made".into()));
        }
        let asked = (api.enumerate)(PCWSTR::null(), operation);
        if asked.is_err() {
            (api.close)(operation);
            return Err(refused(asked));
        }
        let mut document = PWSTR::null();
        let waited = (api.wait)(operation, LIST_MS, &mut document);
        let text = if document.is_null() {
            String::new()
        } else {
            let text = document.to_string().unwrap_or_default();
            let _ = LocalFree(Some(HLOCAL(document.0.cast())));
            text
        };
        (api.close)(operation);
        if waited.is_err() {
            return Err(refused(waited));
        }
        Ok(systems_of(&text))
    }
}

/// Hyper-V's own, running or not, as its management classes have them.
/// None when Hyper-V is not there or its classes may not be read.
fn hyperv() -> Option<Vec<Vm>> {
    let wmi = Wmi::connect(r"ROOT\virtualization\v2")?;
    let mut machines = Vec::new();
    wmi.query(
        "SELECT Name, ElementName, EnabledState, OnTimeInMilliseconds, ProcessID \
         FROM Msvm_ComputerSystem",
        |row| {
            // The PC itself is in the list too, under its own name.
            let Some(id) = row.text("Name").filter(|name| is_guid(name)) else {
                return;
            };
            let (state, on) = hyperv_state(row.number("EnabledState").unwrap_or(0));
            let up = row
                .number("OnTimeInMilliseconds")
                .filter(|ms| on && *ms > 0)
                .map(|ms| Duration::from_millis(ms as u64));
            machines.push(Vm {
                name: row
                    .text("ElementName")
                    .map(|name| clip(&name))
                    .filter(|name| !name.is_empty())
                    .unwrap_or_else(|| id.clone()),
                id: id.to_ascii_uppercase(),
                kind: VmKind::HyperV,
                state,
                on,
                memory: None,
                up,
                // Its vmwp.exe.
                worker: row
                    .number("ProcessID")
                    .filter(|pid| on && *pid > 0)
                    .and_then(|pid| u32::try_from(pid).ok()),
            });
        },
    )?;
    for vm in machines.iter_mut().filter(|vm| vm.on) {
        // One for the machine; where there is one for each of its memory
        // nodes as well, the machine's is the largest.
        let mut most = 0u64;
        wmi.query(
            &format!(
                "SELECT BlockSize, NumberOfBlocks FROM Msvm_Memory WHERE SystemName = '{}'",
                vm.id
            ),
            |row| {
                let of = |name: &str| row.number(name).unwrap_or(0).max(0) as u64;
                most = most.max(of("BlockSize").saturating_mul(of("NumberOfBlocks")));
            },
        );
        vm.memory = (most > 0).then_some(most);
    }
    Some(machines)
}

/// The names WSL lists as running, among those installed.
fn running_distributions(installed: &[String]) -> Vec<String> {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let Ok(mut child) = Command::new(format!(r"{root}\System32\wsl.exe"))
        .args(["--list", "--running", "--quiet"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
    else {
        return Vec::new();
    };
    let Some(out) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Vec::new();
    };
    let (tx, rx) = mpsc::channel();
    let reader = std::thread::Builder::new()
        .name("vms-wsl".into())
        .spawn(move || {
            let mut bytes = Vec::new();
            let _ = out.take(1 << 20).read_to_end(&mut bytes);
            let _ = tx.send(bytes);
        });
    let listed = rx.recv_timeout(WSL_TIME);
    // Ended already, or stuck: either way it is not left behind.
    let _ = child.kill();
    let _ = child.wait();
    match listed {
        Ok(bytes) => {
            if let Ok(reader) = reader {
                let _ = reader.join();
            }
            running_of(&bytes, installed)
        }
        // The reader ends by itself when the pipe closes.
        Err(_) => Vec::new(),
    }
}

pub(super) fn wsl_installed() -> bool {
    reg::open(HKEY_CURRENT_USER, LXSS, false).is_some_and(|key| !reg::subkeys(&key).is_empty())
}

/// The file that is a distribution's disk, from what WSL keeps of the
/// distribution in the registry.
fn disk_of(entry: &reg::Key) -> Option<DiskFile> {
    let base = reg::text(entry, "BasePath")?;
    let file = reg::text(entry, "VhdFileName")
        // A name, not a way out of the folder: the key is the user's to
        // write.
        .filter(|name| !name.is_empty() && !name.contains(['\\', '/', ':']))
        .unwrap_or_else(|| "ext4.vhdx".to_string());
    disk_file(&Path::new(&base).join(file))
}

/// WSL for this user: the distributions installed with the file each
/// keeps its disk in, which of them run, what .wslconfig sets, and what
/// Linux says of itself; with `processes`, its processes too. None
/// without any distribution.
fn wsl(kept: &mut Kept, on: bool, more: More) -> Option<Wsl> {
    let mut distributions = Vec::new();
    if let Some(key) = reg::open(HKEY_CURRENT_USER, LXSS, false) {
        let default = reg::text(&key, "DefaultDistribution");
        for id in reg::subkeys(&key) {
            let Some(entry) = reg::open(HKEY_CURRENT_USER, &format!(r"{LXSS}\{id}"), false) else {
                continue;
            };
            let Some(name) = reg::text(&entry, "DistributionName") else {
                continue;
            };
            // One from before WSL 2 has no version written.
            let version = reg::number(&entry, "Version").unwrap_or(1) as u32;
            distributions.push(Distribution {
                name: clip(&name),
                version,
                running: false,
                default: default
                    .as_deref()
                    .is_some_and(|d| d.eq_ignore_ascii_case(&id)),
                os: noted_os(
                    reg::text(&entry, "Flavor").as_deref(),
                    reg::text(&entry, "OsVersion").as_deref(),
                ),
                // One of WSL 1 has no disk of its own: its files are files
                // of Windows.
                disk: (version == 2).then(|| disk_of(&entry)).flatten(),
                ..Distribution::default()
            });
        }
    }
    if distributions.is_empty() {
        return None;
    }
    // What Linux says is asked right after WSL's list of what runs, and
    // of nothing that is not on it: asking a distribution that does not
    // run for a file starts it.
    let mut said = None;
    if on {
        let names: Vec<String> = distributions.iter().map(|d| d.name.clone()).collect();
        for name in running_distributions(&names) {
            if let Some(d) = distributions.iter_mut().find(|d| d.name == name) {
                d.running = true;
            }
        }
        // The machine's own figures from Docker's distribution where
        // there is one: while Docker runs, that one is in use throughout.
        let mut running: Vec<String> = distributions
            .iter()
            .filter(|d| d.running && d.version == 2)
            .map(|d| d.name.clone())
            .collect();
        running.sort_by_key(|name| !matches!(name.as_str(), "docker-desktop" | "rancher-desktop"));
        let ask = Ask {
            each: more.distributions || more.processes,
            processes: more.processes,
        };
        said = kept.share.read(&running, ask);
    }
    distributions.sort_by(|a, b| {
        b.running
            .cmp(&a.running)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    let settings = std::env::var_os("USERPROFILE")
        .and_then(|home| std::fs::read(Path::new(&home).join(".wslconfig")).ok())
        .map(|bytes| wsl_settings(&String::from_utf8_lossy(&bytes)))
        .unwrap_or_default();
    let mut wsl = Wsl {
        distributions,
        memory_limit: settings.memory,
        reclaim: settings.reclaim,
        settings: settings.set,
        version: reg::text_at(HKEY_LOCAL_MACHINE, LXSS_INSTALLED, "Version").map(|v| clip(&v)),
        ..Wsl::default()
    };
    if let Some(said) = said {
        for d in &mut wsl.distributions {
            if let Some(of) = said.of.get(&d.name) {
                // Its own words for itself are better than a note.
                if of.os.is_some() {
                    d.os.clone_from(&of.os);
                }
                d.used = of.used;
                d.processes = of.processes;
                d.in_use = of.in_use;
                d.kept_by.clone_from(&of.kept_by);
                d.seldom = of.seldom;
            }
        }
        wsl.linux = said.memory;
        wsl.machine = said.machine;
        wsl.processes = said.processes;
        wsl.processes_more = said.more;
    }
    Some(wsl)
}

/// Until when Docker's engine may take: past it, whatever still waits on
/// its pipe is stopped, so an engine that does not answer holds nothing.
struct Deadline {
    at: Instant,
    /// The pipe now waited on, 0 for none. Held while that is stopped, so
    /// it is never a handle closed already.
    waiting: Arc<Mutex<isize>>,
    done: Option<mpsc::Sender<()>>,
    watch: Option<std::thread::JoinHandle<()>>,
}

impl Deadline {
    fn new(at: Instant) -> Self {
        let waiting = Arc::new(Mutex::new(0isize));
        let (done, over) = mpsc::channel::<()>();
        let seen = waiting.clone();
        let watch = std::thread::Builder::new()
            .name("vms-deadline".into())
            .spawn(move || {
                let mut wait = at.saturating_duration_since(Instant::now());
                // Until it is over: the sender is dropped.
                while over.recv_timeout(wait) == Err(RecvTimeoutError::Timeout) {
                    if let Ok(pipe) = seen.lock()
                        && *pipe != 0
                    {
                        let _ = unsafe { CancelIoEx(HANDLE(*pipe as *mut c_void), None) };
                    }
                    // What starts to wait after this is stopped as well.
                    wait = Duration::from_millis(25);
                }
            })
            .ok();
        Self {
            at,
            waiting,
            done: Some(done),
            watch,
        }
    }

    fn passed(&self) -> bool {
        Instant::now() >= self.at
    }

    /// Marks a pipe as the one waited on, for as long as what is returned
    /// lives.
    fn hold<'a>(&'a self, pipe: &'a File) -> Held<'a> {
        if let Ok(mut waiting) = self.waiting.lock() {
            *waiting = pipe.as_raw_handle() as isize;
        }
        Held {
            deadline: self,
            _pipe: pipe,
        }
    }
}

impl Drop for Deadline {
    fn drop(&mut self) {
        drop(self.done.take());
        if let Some(watch) = self.watch.take() {
            let _ = watch.join();
        }
    }
}

struct Held<'a> {
    deadline: &'a Deadline,
    /// The pipe outlives this, so it is open for as long as it is marked.
    _pipe: &'a File,
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        if let Ok(mut waiting) = self.deadline.waiting.lock() {
            *waiting = 0;
        }
    }
}

/// Asks what answers HTTP on a pipe for an address; the whole answer, as
/// it came.
fn ask(pipe: &str, address: &str, deadline: &Deadline) -> std::io::Result<Vec<u8>> {
    let pipe = loop {
        if deadline.passed() {
            return Err(ErrorKind::TimedOut.into());
        }
        match OpenOptions::new()
            .read(true)
            .write(true)
            .security_qos_flags(IDENTIFY_ONLY)
            .open(pipe)
        {
            Ok(pipe) => break pipe,
            // Every end of it is taken: one comes free in a moment.
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => return Err(e),
        }
    };
    let _held = deadline.hold(&pipe);
    let mut io = &pipe;
    io.write_all(
        format!(
            "GET {address} HTTP/1.1\r\nHost: localhost\r\nUser-Agent: Anabolic\r\n\
             Accept: application/json\r\nConnection: close\r\n\r\n"
        )
        .as_bytes(),
    )?;
    let mut answer = Vec::new();
    let mut buffer = vec![0u8; 64 << 10];
    loop {
        match io.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => {
                answer.extend_from_slice(&buffer[..n]);
                if answer.len() > ANSWER_MAX {
                    return Err(ErrorKind::InvalidData.into());
                }
            }
            // The other end closed it: that was all.
            Err(e) if e.kind() == ErrorKind::BrokenPipe => break,
            Err(_) if deadline.passed() => return Err(ErrorKind::TimedOut.into()),
            Err(e) => return Err(e),
        }
    }
    Ok(answer)
}

/// What the engine answers to a GET, when it answers that it has it.
fn get(pipe: &str, address: &str, deadline: &Deadline) -> Option<Vec<u8>> {
    let answer = ask(pipe, address, deadline).ok()?;
    match http_body(&answer)? {
        (200, body) => Some(body),
        _ => None,
    }
}

/// Docker's containers, each that runs with what it uses. None when no
/// engine is there.
fn docker(pipe: &str, kept: &mut Kept, notes: &mut Vec<String>) -> Option<Docker> {
    let deadline = Deadline::new(Instant::now() + DOCKER_TIME);
    // Those that do not run as well.
    let answer = match ask(pipe, "/containers/json?all=true", &deadline) {
        Ok(answer) => answer,
        // No pipe: no Docker here, or it does not run.
        Err(e) if e.kind() == ErrorKind::NotFound => return None,
        Err(e) => {
            notes.push(match e.kind() {
                ErrorKind::PermissionDenied => {
                    "Docker's engine does not let this account ask it for its containers".into()
                }
                ErrorKind::TimedOut => "Docker's engine did not answer in time".into(),
                _ => format!("Docker's engine could not be asked for its containers: {e}"),
            });
            return None;
        }
    };
    let Some((200, body)) = http_body(&answer) else {
        notes.push("Docker's engine did not answer with its containers".into());
        return None;
    };
    let engine = http_header(&answer, "Server")
        .map(|server| clip(&server))
        .unwrap_or_default();
    let (mut containers, mut stopped): (Vec<Container>, Vec<Container>) =
        containers_of(&body).into_iter().partition(|c| c.running);
    let more = containers.len().saturating_sub(CONTAINERS);
    containers.truncate(CONTAINERS);
    let stopped_more = stopped.len().saturating_sub(STOPPED);
    stopped.truncate(STOPPED);

    // What the engine is and what its machine has: asked once in a while,
    // and again when another engine answers.
    let known = kept
        .engine
        .as_ref()
        .is_some_and(|e| e.server == engine && e.at.elapsed() < ENGINE_EVERY);
    if !known {
        let platform = get(pipe, "/version", &deadline).and_then(|body| platform_of(&body));
        let memory = get(pipe, "/info", &deadline).and_then(|body| memory_of_machine(&body));
        // Out of time, it was not told: asked again at the next reading.
        kept.engine = (!deadline.passed()).then(|| Engine {
            at: Instant::now(),
            server: engine.clone(),
            platform,
            memory,
        });
    }
    let (platform, all_memory) = kept
        .engine
        .as_ref()
        .map_or((None, None), |e| (e.platform.clone(), e.memory));

    for container in &mut containers {
        // Out of time, the rest go without their figures.
        if deadline.passed() {
            break;
        }
        let address = format!(
            "/containers/{}/stats?stream=false&one-shot=true",
            container.id
        );
        let Some(figures) = get(pipe, &address, &deadline).and_then(|body| figures_of(&body))
        else {
            continue;
        };
        container.memory = figures.memory;
        container.tasks = figures.tasks;
        // Where none is set the engine tells all its machine has.
        container.memory_limit = figures
            .limit
            .filter(|limit| all_memory.is_some_and(|all| *limit < all));
        let (cpu, rates) = kept
            .containers
            .take(&container.id, &figures, Instant::now());
        container.cpu = cpu;
        container.rates = rates;
    }
    let ids: Vec<&str> = containers.iter().map(|c| c.id.as_str()).collect();
    kept.containers.keep(&ids);
    // The largest first.
    containers.sort_by(|a, b| b.memory.cmp(&a.memory).then_with(|| a.name.cmp(&b.name)));
    Some(Docker {
        engine,
        platform,
        place: super::Place::Unknown,
        containers,
        more,
        stopped,
        stopped_more,
        disk: None,
        space: None,
    })
}

/// The file on a Windows drive that Docker keeps what it has in. None
/// where it is none of the places Docker Desktop and Rancher Desktop use.
fn docker_disk(wsl: Option<&Wsl>) -> Option<DiskFile> {
    let of = |name: &str| {
        wsl?.distributions
            .iter()
            .find(|d| d.name.eq_ignore_ascii_case(name))?
            .disk
            .clone()
    };
    // Its data had a distribution of its own once, and Rancher Desktop's
    // has one.
    if let Some(disk) = of("docker-desktop-data").or_else(|| of("rancher-desktop-data")) {
        return Some(disk);
    }
    // Now a file beside the folder of Docker's own distribution.
    if let Some(own) = of("docker-desktop")
        && let Some(folder) = Path::new(&own.path).parent().and_then(Path::parent)
        && let Some(disk) = disk_file(&folder.join("disk").join("docker_data.vhdx"))
    {
        return Some(disk);
    }
    // Or the disk of the virtual machine Docker Desktop makes in Hyper-V.
    let data = std::env::var_os("ProgramData")?;
    disk_file(&Path::new(&data).join(r"DockerDesktop\vm-data\DockerDesktop.vhdx"))
}

/// What the engine keeps on its disk, asked now.
fn ask_space(pipe: &str) -> Option<DockerSpace> {
    let deadline = Deadline::new(Instant::now() + SPACE_TIME);
    get(pipe, "/system/df", &deadline).and_then(|body| space_of(&body))
}

/// What the engine keeps on its disk: as told within the last minute,
/// else asked on a thread of its own and waited for a moment. The engine
/// may take long over it; what comes late is there for the next reading.
fn space(kept: &Kept, pipe: &str) -> Option<DockerSpace> {
    let told = || kept.space.lock().ok().and_then(|told| *told);
    if let Some((at, space)) = told()
        && at.elapsed() < SPACE_EVERY
    {
        return Some(space);
    }
    if !kept.asking_space.swap(true, Ordering::AcqRel) {
        let (keep, asking) = (kept.space.clone(), kept.asking_space.clone());
        let pipe = pipe.to_string();
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("vms-docker-space".into())
            .spawn(move || {
                if let Some(read) = ask_space(&pipe)
                    && let Ok(mut keep) = keep.lock()
                {
                    *keep = Some((Instant::now(), read));
                }
                asking.store(false, Ordering::Release);
                let _ = tx.send(());
            });
        match spawned {
            Ok(_) => {
                let _ = rx.recv_timeout(SPACE_WAIT);
            }
            Err(_) => kept.asking_space.store(false, Ordering::Release),
        }
    }
    told().map(|(_, space)| space)
}

pub(super) fn docker_space() -> Option<DockerSpace> {
    ask_space(DOCKER)
}

pub(super) fn read(kept: &mut Kept, wsl_on: bool, more: More) -> Vms {
    let started = Instant::now();
    let mut notes = Vec::new();
    let running = match systems() {
        Ok(running) => running,
        Err(Refused::Denied) => {
            notes.push(
                "Only an administrator is told which virtual machines run and what Hyper-V \
                 calls them: run Anabolic as administrator for their names"
                    .to_string(),
            );
            Vec::new()
        }
        Err(Refused::Other(why)) => {
            // Without one running, that is every PC without Hyper-V.
            if wsl_on {
                notes.push(format!(
                    "Windows did not say which virtual machines run: {why}"
                ));
            }
            Vec::new()
        }
    };
    let mut machines = hyperv().unwrap_or_default();
    for system in &running {
        match machines.iter_mut().find(|m| m.id == system.id) {
            Some(known) => {
                if !known.on {
                    known.on = true;
                    known.state = "Running".into();
                }
            }
            None => machines.push(Vm {
                id: system.id.clone(),
                name: clip(&system.label()),
                kind: system.kind(),
                state: system
                    .state
                    .as_deref()
                    .map_or_else(|| "Running".to_string(), clip),
                on: true,
                memory: None,
                up: None,
                worker: None,
            }),
        }
    }
    // WSL's machine runs (its vmmemWSL is there) and the list does not have
    // it: only an administrator is given the list.
    if wsl_on && !machines.iter().any(|m| m.on && m.kind == VmKind::Wsl) {
        machines.push(Vm {
            id: String::new(),
            name: VmKind::Wsl.label().to_string(),
            kind: VmKind::Wsl,
            state: "Running".into(),
            on: true,
            memory: None,
            up: None,
            worker: None,
        });
    }
    machines.sort_by(|a, b| {
        b.on.cmp(&a.on)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    let wsl = wsl(
        kept,
        wsl_on || running.iter().any(|s| s.kind() == VmKind::Wsl),
        more,
    );
    let mut docker = docker(DOCKER, kept, &mut notes);
    if let Some(docker) = &mut docker {
        docker.place = place_of(wsl.as_ref(), &machines);
        docker.disk = docker_disk(wsl.as_ref());
        if more.space {
            docker.space = space(kept, DOCKER);
        }
    }
    Vms {
        machines,
        wsl,
        docker,
        notes,
        took: started.elapsed(),
    }
}

/// How long the compute service's list answers for before it is asked
/// again.
const FRESH: Duration = Duration::from_secs(5);
/// A machine not in the list is looked for anew, but not more often than
/// this: a virtual machine's processes come as it starts.
const AGAIN: Duration = Duration::from_millis(250);

pub(super) fn label_of(id: &str) -> Option<String> {
    static KNOWN: Mutex<Option<(Instant, Vec<System>)>> = Mutex::new(None);
    let mut known = KNOWN
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let find = |list: &[System]| {
        list.iter()
            .find(|s| s.id.eq_ignore_ascii_case(id))
            .map(|s| clip(&s.label()))
    };
    if let Some((at, list)) = known.as_ref() {
        let found = find(list);
        let age = at.elapsed();
        if (found.is_some() && age < FRESH) || age < AGAIN {
            return found;
        }
    }
    let list = systems().unwrap_or_default();
    let found = find(&list);
    *known = Some((Instant::now(), list));
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::Storage::FileSystem::{PIPE_ACCESS_DUPLEX, ReadFile, WriteFile};
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE, PIPE_WAIT,
    };

    /// Something that answers on a pipe of its own once: it takes the
    /// question, then hands over each part, waiting before it as told.
    /// Gives the pipe's name and what was asked.
    fn server(parts: Vec<(Duration, Vec<u8>)>) -> (String, mpsc::Receiver<String>) {
        let name = format!(r"\\.\pipe\anabolic-test-{}", crate::random_hex(8));
        let wide = crate::util::wide(&name);
        let pipe = unsafe {
            CreateNamedPipeW(
                PCWSTR(wide.as_ptr()),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                1,
                65536,
                65536,
                0,
                None,
            )
        };
        assert!(!pipe.is_invalid(), "the test's pipe could not be made");
        let pipe = pipe.0 as isize;
        let (asked, question) = mpsc::channel();
        std::thread::spawn(move || unsafe {
            let pipe = HANDLE(pipe as *mut c_void);
            // An error here is the asker having connected already.
            let _ = ConnectNamedPipe(pipe, None);
            let mut heard = Vec::new();
            let mut buffer = [0u8; 4096];
            while !heard.windows(4).any(|w| w == b"\r\n\r\n") {
                let mut got = 0u32;
                if ReadFile(pipe, Some(&mut buffer), Some(&mut got), None).is_err() || got == 0 {
                    break;
                }
                heard.extend_from_slice(&buffer[..got as usize]);
            }
            let _ = asked.send(String::from_utf8_lossy(&heard).into_owned());
            for (wait, part) in parts {
                std::thread::sleep(wait);
                let mut put = 0u32;
                if WriteFile(pipe, Some(&part), Some(&mut put), None).is_err() {
                    break;
                }
            }
            let _ = CloseHandle(pipe);
        });
        (name, question)
    }

    /// Something that answers on a pipe as Docker's engine does, one
    /// question after another, `times` of them: each gets what `answers`
    /// has for the address it asks for, or is told there is no such thing.
    fn engine(times: usize, answers: Vec<(&'static str, String)>) -> String {
        let name = format!(r"\\.\pipe\anabolic-test-{}", crate::random_hex(8));
        let wide = crate::util::wide(&name);
        let end = move || {
            let pipe = unsafe {
                CreateNamedPipeW(
                    PCWSTR(wide.as_ptr()),
                    PIPE_ACCESS_DUPLEX,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                    4,
                    65536,
                    65536,
                    0,
                    None,
                )
            };
            assert!(!pipe.is_invalid(), "the test's pipe could not be made");
            pipe.0 as isize
        };
        // The first end is there before anyone asks.
        let first = end();
        std::thread::spawn(move || unsafe {
            let mut pipe = HANDLE(first as *mut c_void);
            for round in 0..times {
                // An error here is the asker having connected already.
                let _ = ConnectNamedPipe(pipe, None);
                let mut heard = Vec::new();
                let mut buffer = [0u8; 4096];
                while !heard.windows(4).any(|w| w == b"\r\n\r\n") {
                    let mut got = 0u32;
                    if ReadFile(pipe, Some(&mut buffer), Some(&mut got), None).is_err() || got == 0
                    {
                        break;
                    }
                    heard.extend_from_slice(&buffer[..got as usize]);
                }
                let heard = String::from_utf8_lossy(&heard).into_owned();
                let address = heard.split(' ').nth(1).unwrap_or("");
                let reply = match answers.iter().find(|(start, _)| address.starts_with(start)) {
                    Some((_, body)) => format!(
                        "HTTP/1.1 200 OK\r\nServer: Test/2 (linux)\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    ),
                    None => "HTTP/1.1 404 Not Found\r\nContent-Length: 2\r\n\r\nno".to_string(),
                };
                let mut put = 0u32;
                let _ = WriteFile(pipe, Some(reply.as_bytes()), Some(&mut put), None);
                // The next end is there before this one goes: the name is
                // never without one while questions are still to come.
                let next = (round + 1 < times).then(&end);
                let _ = CloseHandle(pipe);
                match next {
                    Some(next) => pipe = HANDLE(next as *mut c_void),
                    None => break,
                }
            }
        });
        name
    }

    #[test]
    fn asks_the_engine_for_its_containers_and_what_they_use() {
        let list = r#"[{"Id":"aaaa","Names":["/web"],"Image":"web:1","State":"running",
            "Status":"Up 2 hours",
            "Ports":[{"IP":"127.0.0.1","PrivatePort":80,"PublicPort":8080,"Type":"tcp"}]},
            {"Id":"bbbb","Names":["/db"],"Image":"db:1","State":"running","Status":"Up 2 hours"},
            {"Id":"cccc","Names":["/old"],"Image":"old:1","State":"exited",
            "Status":"Exited (0) 3 days ago"}]"#;
        let stats = |cpu: u64, all: u64, memory: u64, limit: u64, received: u64| {
            format!(
                r#"{{"cpu_stats":{{"cpu_usage":{{"total_usage":{cpu}}},"system_cpu_usage":{all}}},
                "memory_stats":{{"usage":{memory},"limit":{limit}}},"pids_stats":{{"current":7}},
                "networks":{{"eth0":{{"rx_bytes":{received},"tx_bytes":0}}}}}}"#
            )
        };
        let counters = |round: u64| {
            vec![
                ("/containers/json", list.to_string()),
                (
                    "/version",
                    r#"{"Platform":{"Name":"Test Desktop 1.2"}}"#.to_string(),
                ),
                ("/info", r#"{"MemTotal":8000}"#.to_string()),
                (
                    "/containers/aaaa/stats",
                    stats(100 * round, 1000 * round, 3000, 8000, 5000 * round),
                ),
                (
                    "/containers/bbbb/stats",
                    stats(40, 1000 * round, 500, 4000, 0),
                ),
            ]
        };
        let mut kept = Kept::default();
        let mut notes = Vec::new();
        // The list, what the engine is, what its machine has, and each
        // running container's figures: five questions.
        let first = docker(&engine(5, counters(1)), &mut kept, &mut notes).expect("it answers");
        assert!(notes.is_empty(), "{notes:?}");
        assert_eq!(first.engine, "Test/2 (linux)");
        assert_eq!(first.platform.as_deref(), Some("Test Desktop 1.2"));
        let names =
            |list: &[Container]| -> Vec<String> { list.iter().map(|c| c.name.clone()).collect() };
        // The one using most first; the one that has ended apart.
        assert_eq!(names(&first.containers), ["web", "db"]);
        assert_eq!(names(&first.stopped), ["old"]);
        assert_eq!((first.more, first.stopped_more), (0, 0));
        let (web, db) = (&first.containers[0], &first.containers[1]);
        assert_eq!((web.memory, db.memory), (Some(3000), Some(500)));
        // All its machine has is no limit; less is one.
        assert_eq!((web.memory_limit, db.memory_limit), (None, Some(4000)));
        assert_eq!(web.tasks, Some(7));
        assert_eq!(web.ports, ["127.0.0.1:8080\u{2192}80"]);
        // Nothing to hold the first reading against.
        assert_eq!((web.cpu, web.rates), (None, None));
        assert!(first.stopped[0].memory.is_none());

        // Later: what the engine is is not asked again, so three
        // questions. The counters have moved on.
        std::thread::sleep(Duration::from_millis(700));
        let second = docker(&engine(3, counters(2)), &mut kept, &mut notes).expect("it answers");
        assert_eq!(second.platform.as_deref(), Some("Test Desktop 1.2"));
        let (web, db) = (&second.containers[0], &second.containers[1]);
        // A hundred of the thousand that passed.
        let cpu = web.cpu.expect("a share");
        assert!((cpu - 10.0).abs() < 0.01, "{cpu}");
        assert_eq!(db.cpu, Some(0.0));
        // 5000 bytes in something over 0.7 s.
        let received = web.rates.expect("rates").received;
        assert!(received > 500.0 && received < 7200.0, "{received}");
        assert_eq!(db.rates.expect("rates").received, 0.0);
        assert_eq!(db.memory_limit, Some(4000));
    }

    #[test]
    fn asks_over_a_pipe_and_takes_the_whole_answer() {
        let (name, question) =
            server(vec![
            (
                Duration::ZERO,
                b"HTTP/1.1 200 OK\r\nServer: Test/1 (linux)\r\nTransfer-Encoding: chunked\r\n\r\n"
                    .to_vec(),
            ),
            // The body comes later and in two parts.
            (Duration::from_millis(60), b"5\r\n[{\"Id\r\n".to_vec()),
            (Duration::from_millis(60), b"4\r\n\":1}\r\n1\r\n]\r\n0\r\n\r\n".to_vec()),
        ]);
        let deadline = Deadline::new(Instant::now() + Duration::from_secs(5));
        let answer = ask(&name, "/containers/json", &deadline).expect("an answer");
        assert_eq!(http_body(&answer), Some((200, b"[{\"Id\":1}]".to_vec())));
        assert_eq!(
            http_header(&answer, "Server").as_deref(),
            Some("Test/1 (linux)")
        );
        let asked = question.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(
            asked.starts_with("GET /containers/json HTTP/1.1\r\n"),
            "{asked}"
        );
        assert!(asked.contains("\r\nConnection: close\r\n"), "{asked}");
    }

    #[test]
    fn what_does_not_answer_is_not_waited_for() {
        // It takes the question and then says nothing for a minute.
        let (name, _question) = server(vec![(Duration::from_secs(60), Vec::new())]);
        let started = Instant::now();
        let deadline = Deadline::new(started + Duration::from_millis(300));
        let answer = ask(&name, "/containers/json", &deadline);
        let took = started.elapsed();
        assert_eq!(answer.map_err(|e| e.kind()), Err(ErrorKind::TimedOut));
        assert!(
            took >= Duration::from_millis(250) && took < Duration::from_secs(5),
            "{took:?}"
        );
        // Past its time nothing more is asked.
        assert_eq!(
            ask(&name, "/again", &deadline).map_err(|e| e.kind()),
            Err(ErrorKind::TimedOut)
        );
        // And the whole of it gives up as fast, with a word on why.
        let (silent, _question) = server(vec![(Duration::from_secs(60), Vec::new())]);
        let mut notes = Vec::new();
        let started = Instant::now();
        assert_eq!(docker(&silent, &mut Kept::default(), &mut notes), None);
        assert!(started.elapsed() < DOCKER_TIME + Duration::from_secs(3));
        assert_eq!(notes, ["Docker's engine did not answer in time"]);
    }

    #[test]
    fn no_engine_is_no_docker_and_no_note() {
        let mut notes = Vec::new();
        let name = format!(r"\\.\pipe\anabolic-test-{}", crate::random_hex(8));
        assert_eq!(docker(&name, &mut Kept::default(), &mut notes), None);
        assert!(notes.is_empty(), "{notes:?}");
    }

    /// What this PC has: whatever it is, it is in order, and what the
    /// compute service lists is among it.
    #[test]
    fn reads_this_pcs_virtual_machines() {
        let vms = read(&mut Kept::default(), false, More::default());
        println!(
            "{} machines ({} on), wsl: {:?}, docker: {:?}, notes {:?}, took {:?}",
            vms.machines.len(),
            vms.machines.iter().filter(|m| m.on).count(),
            vms.wsl.as_ref().map(|w| (
                w.distributions.len(),
                w.distributions.iter().filter(|d| d.running).count(),
                w.memory_limit,
                w.reclaim.clone()
            )),
            vms.docker.as_ref().map(|d| (
                d.engine.clone(),
                d.place.clone(),
                d.containers.len(),
                d.more,
                d.memory()
            )),
            vms.notes,
            vms.took
        );
        for m in &vms.machines {
            assert!(is_guid(&m.id) || m.kind == VmKind::Other, "{}", m.id);
            assert_eq!(m.id, m.id.to_ascii_uppercase());
            assert!(!m.name.is_empty());
            assert!(m.on || (m.memory.is_none() && m.up.is_none()));
        }
        // Those that are on come first.
        assert!(vms.machines.windows(2).all(|pair| pair[0].on >= pair[1].on));
        if let Ok(running) = systems() {
            for system in &running {
                let vm = vms.by_id(&system.id);
                // One may have started or stopped in between.
                if let Some(vm) = vm {
                    assert!(vm.on, "{}", vm.id);
                    assert_eq!(label_of(&system.id), Some(clip(&system.label())));
                }
            }
        }
        assert_eq!(label_of("00000000-0000-0000-0000-000000000000"), None);
        if let Some(wsl) = &vms.wsl {
            assert!(!wsl.distributions.is_empty());
            assert!(
                wsl.distributions
                    .windows(2)
                    .all(|pair| pair[0].running >= pair[1].running)
            );
        }
    }
}
