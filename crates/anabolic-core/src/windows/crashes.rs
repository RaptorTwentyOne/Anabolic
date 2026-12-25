// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! Crashes from Windows' own records. The Application log has each crash
//! (Application Error 1000: the program, the module, the exception and
//! where in the module), each hang that ended a program (Application Hang
//! 1002), a .NET program's unhandled exception with its stack (.NET Runtime
//! 1026), and Windows Error Reporting's events (1001), of which these are
//! used: its resource exhaustion detector's verdicts that a program leaks
//! (RADAR_PRE_LEAK), programs that stopped responding a while
//! (AppHangTransient) and the drivers it had to reset (LiveKernelEvent).
//! The System log has display driver resets (Display 4101), the errors
//! NVIDIA's driver logs on its GPU (nvlddmkm 13 and 153; they come in
//! bursts, which become one each) and stop errors (WER-SystemErrorReporting
//! 1001). Error Reporting's report folders reach
//! further back than the logs and keep its dumps; local crash dumps go to
//! a folder of their own. The kernel dumps of stop errors (Minidump,
//! MEMORY.DMP) and of the problems Windows recovered from
//! (LiveKernelReports) are read for the stop's parameters and the driver
//! to blame.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Instant, SystemTime};

use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_EXPAND_SZ, RegGetValueW};
use windows::core::w;

use crate::crashes::{Crash, CrashKind, Crashes, KernelFacts, live_event_words, stop_words};
use crate::evtlog::{Event, oldest, query};
use crate::kdump::{self, KernelDump};
use crate::util::from_wide;

const SECOND: i64 = 10_000_000;
const HOUR: i64 = 3600 * SECOND;

/// A file as it was when it was read: its size and its last change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: Option<SystemTime>,
}

impl Stamp {
    fn new(m: &std::fs::Metadata) -> Self {
        Self {
            len: m.len(),
            modified: m.modified().ok(),
        }
    }

    fn of(path: &Path) -> Option<Self> {
        std::fs::metadata(path).ok().map(|m| Self::new(&m))
    }
}

/// What the files said the last time they were read. Reports and dumps are
/// written once, a machine keeps hundreds of them (megabytes together), and
/// the list is asked for again every few minutes while the window is up:
/// only a file that is new or has changed is read.
#[derive(Default)]
struct Kept {
    /// By report folder; None for a Report.wer that is no report.
    reports: HashMap<PathBuf, (Stamp, Option<Report>)>,
    /// By the dump's path in lower case; one that could not be read is not
    /// tried again until it changes.
    dumps: HashMap<String, (Stamp, Result<KernelDump, String>)>,
    /// Files read in this pass.
    files_read: u32,
}

static KEPT: Mutex<Option<Kept>> = Mutex::new(None);

pub fn read() -> Result<Crashes, String> {
    // Taken out for the read: another read meanwhile starts from nothing
    // and reads the files itself.
    let mut kept = KEPT
        .lock()
        .ok()
        .and_then(|mut k| k.take())
        .unwrap_or_default();
    let crashes = read_with(&mut kept);
    if let Ok(mut k) = KEPT.lock() {
        *k = Some(kept);
    }
    crashes
}

fn read_with(kept: &mut Kept) -> Result<Crashes, String> {
    let started = Instant::now();
    kept.files_read = 0;
    let list = format!(
        "<QueryList><Query Id='0'>\
        <Select Path='Application'>*[System[\
        (Provider[@Name='Application Error'] and EventID=1000) or \
        (Provider[@Name='Application Hang'] and EventID=1002) or \
        (Provider[@Name='.NET Runtime'] and EventID=1026) or \
        (Provider[@Name='Windows Error Reporting'] and EventID=1001)]]</Select>\
        <Select Path='System'>*[System[\
        (Provider[@Name='Display'] and EventID=4101) or \
        (Provider[@Name='nvlddmkm'] and (EventID=13 or EventID=153)) or \
        (Provider[@Name='Microsoft-Windows-WER-SystemErrorReporting'] and EventID=1001) or \
        {}]]</Select>\
        </Query></QueryList>",
        crate::hwerrors::SELECT
    );
    let events = query(&list)?;
    let mut notes = Vec::new();
    let reports = reports(&mut notes, kept);
    let dumps = local_dumps();
    let since = oldest("Application");
    let mut crashes = assemble(&events, &reports, &dumps, since);
    kernel_dumps(&mut crashes, &mut notes, kept);
    // What the hardware reported, said by what the machine has now.
    let mut machine = crate::hwerrors::Now::new();
    crashes.extend(
        events
            .iter()
            .filter_map(|e| crate::hwerrors::crash(e, &mut machine)),
    );
    crashes.sort_by_key(|c| std::cmp::Reverse(c.at));
    bursts(&mut crashes);
    // Error Reporting keeps reports from before the log's start: the
    // records reach back to the older of the two.
    let since = match (since, crashes.last().map(|c| c.at)) {
        (Some(s), Some(oldest)) => Some(s.min(oldest)),
        (s, oldest) => s.or(oldest),
    };
    Ok(Crashes {
        crashes,
        notes,
        since,
        took: started.elapsed(),
    })
}

/// What NVIDIA's driver means by an event id; it registers no text for
/// them.
fn gpu_error_words(id: u32) -> &'static str {
    match id {
        13 => {
            "NVIDIA's driver logged a graphics exception (event 13, an Xid error): the GPU \
             hit an error running its work"
        }
        _ => {
            "NVIDIA's driver logged an error on the GPU (event 153), often as it recovers \
             the GPU from one"
        }
    }
}

/// Errors of one kind from one part closer together than this are one
/// burst.
const BURST_GAP: i64 = 15 * 60 * SECOND;

/// A driver's GPU errors come by the dozen, a disk's by the hundred: each
/// burst (the same error from the same part, no more than [`BURST_GAP`]
/// apart) becomes one, the newest, saying how many there were and over how
/// long. `crashes` is newest first.
fn bursts(crashes: &mut Vec<Crash>) {
    // (its place in `out`, the oldest time in it, how many)
    type Burst = (usize, i64, u32);
    fn finish(out: &mut [Crash], (at, oldest, n): Burst) {
        if n > 1 {
            let c = &mut out[at];
            let minutes = ((c.at - oldest) / (60 * SECOND)).max(1);
            // A stream that never pauses for a quarter of an hour goes on
            // for days.
            let over = match minutes {
                ..120 => format!("{minutes} min"),
                120..2880 => format!("{} h", minutes / 60),
                _ => format!("{} days", minutes / 1440),
            };
            let base = c.detail.take().unwrap_or_default();
            c.detail = Some(format!("{n} errors over {over}. {base}"));
            c.burst = n;
        }
    }
    let mut out: Vec<Crash> = Vec::with_capacity(crashes.len());
    let mut open: HashMap<(CrashKind, String, Option<u32>), Burst> = HashMap::new();
    for c in crashes.drain(..) {
        if !matches!(c.kind, CrashKind::GpuError | CrashKind::Hardware) {
            out.push(c);
            continue;
        }
        let key = (c.kind, c.program.clone(), c.code);
        if let Some((_, oldest, n)) = open.get_mut(&key)
            && *oldest - c.at <= BURST_GAP
        {
            *oldest = c.at;
            *n += 1;
            continue;
        }
        if let Some(done) = open.insert(key, (out.len(), c.at, 1)) {
            finish(&mut out, done);
        }
        out.push(c);
    }
    for burst in open.into_values() {
        finish(&mut out, burst);
    }
    *crashes = out;
}

/// What Windows Error Reporting kept about one problem: its Report.wer.
#[derive(Debug, Default, Clone)]
pub(crate) struct Report {
    folder: PathBuf,
    kind: String,
    /// As a FILETIME.
    at: i64,
    id: String,
    integrator_id: String,
    app_path: Option<String>,
    /// Its signature: "Application Name" = "chrome.exe" and so on.
    sigs: Vec<(String, String)>,
    /// A dump in its folder.
    dump: Option<PathBuf>,
}

impl Report {
    fn sig(&self, name: &str) -> Option<&str> {
        self.sigs
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
            .filter(|v| !v.is_empty())
    }
}

/// A Report.wer: UTF-16 key=value lines.
pub(crate) fn parse_report(text: &str, folder: &Path) -> Option<Report> {
    let mut r = Report {
        folder: folder.to_path_buf(),
        ..Report::default()
    };
    let mut names: HashMap<String, String> = HashMap::new();
    let mut values: HashMap<String, String> = HashMap::new();
    for line in text.lines() {
        let Some((key, value)) = line.trim_start_matches('\u{feff}').split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key {
            "EventType" => r.kind = value.to_string(),
            "EventTime" => r.at = value.parse().unwrap_or(0),
            "ReportIdentifier" => r.id = value.to_string(),
            "IntegratorReportIdentifier" => r.integrator_id = value.to_string(),
            "AppPath" => r.app_path = Some(value.to_string()).filter(|v| !v.is_empty()),
            _ => {
                // Sig[3].Name / Sig[3].Value
                if let Some(rest) = key.strip_prefix("Sig[")
                    && let Some((n, field)) = rest.split_once("].")
                {
                    match field {
                        "Name" => names.insert(n.to_string(), value.to_string()),
                        "Value" => values.insert(n.to_string(), value.to_string()),
                        _ => None,
                    };
                }
            }
        }
    }
    if r.kind.is_empty() || r.at == 0 {
        return None;
    }
    let mut keys: Vec<&String> = names.keys().collect();
    keys.sort_by_key(|k| k.parse::<u32>().unwrap_or(u32::MAX));
    r.sigs = keys
        .into_iter()
        .map(|k| (names[k].clone(), values.get(k).cloned().unwrap_or_default()))
        .collect();
    Some(r)
}

/// Every report in Error Reporting's folders, the machine's and this
/// user's.
fn reports(notes: &mut Vec<String>, kept: &mut Kept) -> Vec<Report> {
    let mut roots = vec![PathBuf::from(r"C:\ProgramData\Microsoft\Windows\WER")];
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        roots.push(PathBuf::from(local).join(r"Microsoft\Windows\WER"));
    }
    let dirs: Vec<PathBuf> = roots
        .iter()
        .flat_map(|root| ["ReportArchive", "ReportQueue"].map(|sub| root.join(sub)))
        .collect();
    reports_in(&dirs, notes, kept)
}

/// The reports in these folders of report folders. One whose Report.wer is
/// as it was the last time comes from `kept`; a folder is still listed each
/// time, for the file's size and date and for a dump beside it.
fn reports_in(dirs: &[PathBuf], notes: &mut Vec<String>, kept: &mut Kept) -> Vec<Report> {
    let mut before = std::mem::take(&mut kept.reports);
    let mut out = Vec::new();
    for dir in dirs {
        let entries = match std::fs::read_dir(dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                let note = "Error Reporting's machine-wide reports need administrator \
                            rights; older crashes may be missing."
                    .to_string();
                if !notes.contains(&note) {
                    notes.push(note);
                }
                continue;
            }
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let folder = entry.path();
            let file = folder.join("Report.wer");
            let mut stamp = None;
            let mut dump = None;
            match std::fs::read_dir(&folder) {
                Ok(files) => {
                    for f in files.flatten() {
                        let path = f.path();
                        if f.file_name().eq_ignore_ascii_case("Report.wer") {
                            stamp = f.metadata().ok().map(|m| Stamp::new(&m));
                        } else if dump.is_none()
                            && path
                                .extension()
                                .and_then(|e| e.to_str())
                                .is_some_and(|e| ["dmp", "mdmp", "hdmp"].contains(&e))
                        {
                            dump = Some(path);
                        }
                    }
                }
                // Not to be listed, yet its report may be readable.
                Err(_) => stamp = Stamp::of(&file),
            }
            let Some(stamp) = stamp else {
                continue;
            };
            let report = match before.remove(&folder) {
                Some((was, report)) if was == stamp => report,
                _ => {
                    let Ok(bytes) = std::fs::read(&file) else {
                        continue;
                    };
                    kept.files_read += 1;
                    let units: Vec<u16> = bytes
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|b| u16::from_le_bytes(*b))
                        .collect();
                    parse_report(&String::from_utf16_lossy(&units), &folder)
                }
            };
            if let Some(r) = &report {
                let mut r = r.clone();
                r.dump = dump;
                out.push(r);
            }
            // What is not put back is forgotten: its folder is gone.
            kept.reports.insert(folder, (stamp, report));
        }
    }
    out
}

/// The dumps Windows wrote itself (LocalDumps), by program file name in
/// lower case and process id: `chrome.exe.161364.dmp`.
fn local_dumps() -> HashMap<(String, u32), PathBuf> {
    let mut folders = Vec::new();
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        folders.push(PathBuf::from(local).join("CrashDumps"));
    }
    if let Some(folder) = dump_folder() {
        folders.push(folder);
    }
    let mut out = HashMap::new();
    for dir in folders {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for path in entries.flatten().map(|e| e.path()) {
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let Some(stem) = name.strip_suffix(".dmp") else {
                continue;
            };
            let Some((program, pid)) = stem.rsplit_once('.') else {
                continue;
            };
            if let Ok(pid) = pid.parse() {
                out.insert((program.to_ascii_lowercase(), pid), path);
            }
        }
    }
    out
}

/// The machine's LocalDumps folder, when one is set.
fn dump_folder() -> Option<PathBuf> {
    let mut buf = [0u16; 520];
    let mut size = (buf.len() * 2) as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!(r"SOFTWARE\Microsoft\Windows\Windows Error Reporting\LocalDumps"),
            w!("DumpFolder"),
            RRF_RT_REG_EXPAND_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    status
        .is_ok()
        .then(|| PathBuf::from(from_wide(&buf)))
        .filter(|p| !p.as_os_str().is_empty())
}

fn hex(v: &str) -> Option<u64> {
    let v = v.trim();
    let v = v.strip_prefix("0x").unwrap_or(v);
    u64::from_str_radix(v, 16).ok()
}

/// A value that says nothing: Windows' placeholders for "not known".
fn known(v: Option<&str>) -> Option<String> {
    let v = v?.trim();
    // StackHash_e344: no module, only a hash of the stack.
    (!v.is_empty()
        && !v.starts_with("StackHash_")
        && !matches!(v, "unknown" | "bad_module_info" | "0.0.0.0" | "00000000"))
    .then(|| v.to_string())
}

/// A Store app's name from its package: 5319275A.WhatsAppDesktop_2.26…
/// is WhatsAppDesktop.
fn package_name(package: &str) -> String {
    let name = package.split('_').next().unwrap_or(package);
    name.split_once('.')
        .map_or(name, |(_, rest)| rest)
        .to_string()
}

/// The program's file name in a path.
fn file_name(path: &str) -> String {
    path.rsplit(['\\', '/']).next().unwrap_or(path).to_string()
}

fn ms(ticks: i64) -> Option<u64> {
    (ticks > 0).then_some((ticks / 10_000) as u64)
}

fn assemble(
    events: &[Event],
    reports: &[Report],
    dumps: &HashMap<(String, u32), PathBuf>,
    since: Option<i64>,
) -> Vec<Crash> {
    let report_of = |id: Option<&str>| -> Option<&Report> {
        let id = id?.trim();
        (!id.is_empty())
            .then(|| {
                reports.iter().find(|r| {
                    r.id.eq_ignore_ascii_case(id) || r.integrator_id.eq_ignore_ascii_case(id)
                })
            })
            .flatten()
    };
    let mut used: Vec<&Path> = Vec::new();
    let mut out: Vec<Crash> = Vec::new();
    let mut dotnet: Vec<&Event> = Vec::new();
    // Error Reporting logs a report it has queued again each time it tries
    // to send it, every few hours: one crash for each report.
    let mut logged: HashSet<String> = HashSet::new();
    for e in events {
        let mut c = Crash {
            at: e.at,
            ..Crash::default()
        };
        match (e.provider.as_str(), e.id) {
            ("Application Error", 1000) => {
                let package = known(e.get("PackageFullName"));
                c.kind = CrashKind::Crash;
                c.path = known(e.get("AppPath"));
                c.program = known(e.get("AppName"))
                    .or_else(|| package.as_deref().map(package_name))
                    .unwrap_or_else(|| "A program".into());
                c.package = package;
                c.version = known(e.get("AppVersion"));
                c.module = known(e.get("ModuleName"));
                c.module_path = known(e.get("ModulePath"));
                c.module_version = known(e.get("ModuleVersion"));
                c.code = e
                    .get("ExceptionCode")
                    .and_then(hex)
                    .filter(|&v| v != 0)
                    .map(|v| v as u32);
                c.offset = e.get("FaultingOffset").and_then(hex);
                c.pid = e.get("ProcessId").and_then(hex).map(|v| v as u32);
                c.ran_ms = e
                    .get("ProcessCreationTime")
                    .and_then(hex)
                    .and_then(|t| ms(e.at - t as i64));
                let report =
                    report_of(e.get("IntegratorReportId")).or_else(|| report_of(e.get("ReportId")));
                if let Some(r) = report {
                    used.push(&r.folder);
                    c.report = Some(r.folder.display().to_string());
                    c.dump = r.dump.as_ref().map(|d| d.display().to_string());
                }
            }
            ("Application Hang", 1002) => {
                let package = known(e.get("PackageFullName"));
                c.kind = CrashKind::Hang;
                c.path = known(e.get("ExeFileName"));
                c.program = known(e.get("AppName"))
                    .or_else(|| package.as_deref().map(package_name))
                    .unwrap_or_else(|| "A program".into());
                c.package = package;
                c.version = known(e.get("AppVersion"));
                c.pid = e.get("ProcessId").and_then(hex).map(|v| v as u32);
                c.ran_ms = e
                    .get("StartTime")
                    .and_then(hex)
                    .and_then(|t| ms(e.at - t as i64));
                c.detail = match e.get("HangType").map(str::trim) {
                    Some("Cross-process") => Some("it was waiting for another process".to_string()),
                    Some("Quiesce") => Some("it was closing down".to_string()),
                    _ => None,
                };
                if let Some(r) = report_of(e.get("ReportId")) {
                    used.push(&r.folder);
                    c.report = Some(r.folder.display().to_string());
                    c.dump = r.dump.as_ref().map(|d| d.display().to_string());
                }
            }
            (".NET Runtime", 1026) => {
                dotnet.push(e);
                continue;
            }
            ("Windows Error Reporting", 1001) => {
                let p = |i: u32| known(e.get(&format!("P{i}")));
                match e.get("EventName").map(str::trim).unwrap_or("") {
                    name if name.starts_with("RADAR_PRE_LEAK") => {
                        c.kind = CrashKind::Leak;
                        c.program = p(1).unwrap_or_else(|| "A program".into());
                        c.version = p(2);
                    }
                    "AppHangTransient" => {
                        c.kind = CrashKind::Stall;
                        c.program = p(1).unwrap_or_else(|| "A program".into());
                        c.version = p(2);
                    }
                    "LiveKernelEvent" => {
                        let id = e.get("ReportId").map(|v| v.trim().to_ascii_lowercase());
                        if let Some(id) = id.filter(|v| !v.is_empty())
                            && !logged.insert(id)
                        {
                            continue;
                        }
                        c.kind = CrashKind::DriverReset;
                        c.program = "Windows".into();
                        c.code = p(1).as_deref().and_then(hex).map(|v| v as u32);
                        c.detail = c.code.map(|code| match live_event_words(code) {
                            Some(words) => words.to_string(),
                            None => format!("live kernel event 0x{code:X}"),
                        });
                        c.dump = attached_dump(e.get("AttachedFiles"));
                    }
                    _ => continue,
                }
                if let Some(folder) = e.get("StorePath") {
                    let folder = folder.trim().trim_start_matches(r"\\?\");
                    if let Some(r) = reports.iter().find(|r| r.folder == Path::new(folder)) {
                        used.push(&r.folder);
                        c.report = Some(folder.to_string());
                        // When it happened, not when the report was sent.
                        if c.kind == CrashKind::DriverReset && r.at > 0 {
                            c.at = r.at;
                        }
                        if c.dump.is_none() {
                            c.dump = r.dump.as_ref().map(|d| d.display().to_string());
                        }
                    }
                }
            }
            ("Display", 4101) => {
                c.kind = CrashKind::DriverReset;
                let driver = e
                    .data
                    .first()
                    .map(|(_, v)| v.trim().to_string())
                    .filter(|v| !v.is_empty());
                c.program = driver
                    .as_deref()
                    .map_or_else(|| "Display driver".into(), |d| format!("{d}.sys"));
                c.module.clone_from(&driver);
                c.detail = Some(
                    "the display driver stopped responding and was reset; the screen went black \
                     for a moment"
                        .into(),
                );
            }
            ("nvlddmkm", id @ (13 | 153)) => {
                c.kind = CrashKind::GpuError;
                c.program = "nvlddmkm.sys".into();
                c.module = Some("nvlddmkm".into());
                c.code = Some(id);
                c.detail = Some(gpu_error_words(id).into());
            }
            ("Microsoft-Windows-WER-SystemErrorReporting", 1001) => {
                c.kind = CrashKind::StopError;
                c.program = "Windows".into();
                let p1 = e.get("param1").unwrap_or("").trim();
                c.code = p1.split_whitespace().next().and_then(hex).map(|v| v as u32);
                c.detail = Some(match c.code.and_then(stop_words) {
                    Some(name) => format!("{name}: {p1}"),
                    None => p1.to_string(),
                });
                c.kernel = stop_params(p1).map(|params| {
                    Box::new(KernelFacts {
                        params,
                        ..KernelFacts::default()
                    })
                });
                c.dump = known(e.get("param2"));
            }
            _ => continue,
        }
        if c.dump.is_none()
            && let Some(pid) = c.pid
        {
            let key = (file_name(&c.program).to_ascii_lowercase(), pid);
            c.dump = dumps.get(&key).map(|p| p.display().to_string());
        }
        out.push(c);
    }

    // A .NET program's exception goes with its crash, which follows it.
    for e in dotnet {
        let text = e.data.first().map(|(_, v)| v.as_str()).unwrap_or("");
        let program = text
            .lines()
            .find_map(|l| l.strip_prefix("Application:"))
            .map(|p| p.trim().to_string())
            .unwrap_or_else(|| "A .NET program".into());
        let detail = dotnet_detail(text);
        let near = out.iter_mut().find(|c| {
            c.kind == CrashKind::Crash
                && c.program.eq_ignore_ascii_case(&program)
                && (c.at - e.at).abs() <= 60 * SECOND
                && c.detail.is_none()
        });
        match near {
            Some(c) => c.detail = Some(detail),
            None => out.push(Crash {
                at: e.at,
                kind: CrashKind::Crash,
                program,
                code: Some(0xE043_4352),
                detail: Some(detail),
                ..Crash::default()
            }),
        }
    }

    // Reports no event names: older than the logs, or from a log that was
    // cleared. One the logs do cover is left out when a crash of the same
    // program lies within seconds of it.
    for r in reports {
        if used.contains(&r.folder.as_path()) {
            continue;
        }
        let Some(mut c) = from_report(r) else {
            continue;
        };
        let covered = since.is_some_and(|s| r.at >= s)
            && out.iter().any(|o| {
                o.program.eq_ignore_ascii_case(&c.program) && (o.at - r.at).abs() <= 10 * SECOND
            });
        if covered {
            continue;
        }
        c.report = Some(r.folder.display().to_string());
        c.dump = r.dump.as_ref().map(|d| d.display().to_string());
        out.push(c);
    }
    out
}

/// A crash from a report alone.
fn from_report(r: &Report) -> Option<Crash> {
    let system = match r.kind.as_str() {
        "LiveKernelEvent" => Some(CrashKind::DriverReset),
        "BlueScreen" => Some(CrashKind::StopError),
        _ => None,
    };
    if let Some(kind) = system {
        let code = r
            .sig("Code")
            .or_else(|| r.sig("BCCode"))
            .and_then(hex)
            .map(|v| v as u32);
        let mut c = Crash {
            at: r.at,
            kind,
            program: "Windows".into(),
            code,
            ..Crash::default()
        };
        if kind == CrashKind::DriverReset {
            c.detail = code.map(|code| match live_event_words(code) {
                Some(words) => words.to_string(),
                None => format!("live kernel event 0x{code:X}"),
            });
        } else {
            let p = |n: u32| r.sig(&format!("BCP{n}")).and_then(hex);
            if let (Some(a), Some(b), Some(c3), Some(d)) = (p(1), p(2), p(3), p(4)) {
                c.kernel = Some(Box::new(KernelFacts {
                    params: [a, b, c3, d],
                    ..KernelFacts::default()
                }));
            }
        }
        return Some(c);
    }
    let kind = match r.kind.as_str() {
        "APPCRASH" | "BEX" | "BEX64" | "MoAppCrash" | "CLR20r3" => CrashKind::Crash,
        "AppHangB1" | "AppHangXProcB1" | "MoAppHang" | "MoAppHangXProc" => CrashKind::Hang,
        "AppHangTransient" => CrashKind::Stall,
        k if k.starts_with("RADAR_PRE_LEAK") => CrashKind::Leak,
        _ => return None,
    };
    let package = known(r.sig("Package Full Name"));
    let program = known(r.sig("Application Name"))
        .filter(|n| !n.starts_with("praid:"))
        .or_else(|| known(r.sig("Problem Signature 01")))
        .or_else(|| r.app_path.as_deref().map(file_name))
        .or_else(|| package.as_deref().map(package_name))?;
    let mut c = Crash {
        at: r.at,
        kind,
        program,
        path: r.app_path.clone(),
        package,
        version: known(r.sig("Application Version"))
            .or_else(|| known(r.sig("Problem Signature 02"))),
        module: known(r.sig("Fault Module Name")),
        module_version: known(r.sig("Fault Module Version")),
        code: r
            .sig("Exception Code")
            .and_then(hex)
            .filter(|&v| v != 0)
            .map(|v| v as u32),
        offset: r.sig("Exception Offset").and_then(hex),
        ..Crash::default()
    };
    if r.kind == "CLR20r3" {
        c.code = Some(0xE043_4352);
        c.module = known(r.sig("Problem Signature 04"));
        c.detail = known(r.sig("Problem Signature 09"));
    }
    Some(c)
}

/// A .NET crash's words: the exception and the first frames of its stack.
fn dotnet_detail(text: &str) -> String {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim_end)
        .filter(|l| {
            !l.is_empty()
                && !l.starts_with("Application:")
                && !l.starts_with("CoreCLR Version:")
                && !l.starts_with(".NET Version:")
                && !l.starts_with("Framework Version:")
                // Every unhandled exception says so.
                && !l.starts_with("Description: The process was terminated due to an unhandled")
        })
        .map(|l| l.strip_prefix("Exception Info: ").unwrap_or(l))
        .take(12)
        .collect();
    lines.join("\n")
}

/// A stop's parameters as the System log has them:
/// `0x000000d1 (0x0000000000000010, 0x0000000000000002, 0x…, 0x…)`.
fn stop_params(text: &str) -> Option<[u64; 4]> {
    let inner = text.split_once('(')?.1.split_once(')')?.0;
    let values: Vec<u64> = inner.split(',').filter_map(hex).collect();
    values.try_into().ok()
}

const DUMPS_NEED_ADMIN: &str = "The dumps of stop errors and of the problems Windows recovered \
                                from need administrator rights: run Anabolic as administrator to \
                                see the driver to blame.";

/// Reads the kernel dumps of stop errors and of the problems Windows
/// recovered from. The crash a dump belongs to gets the stop's parameters,
/// the moment and the driver to blame; a dump no event or report names is
/// a crash of its own.
fn kernel_dumps(crashes: &mut Vec<Crash>, notes: &mut Vec<String>, kept: &mut Kept) {
    let mut drivers = Drivers::new();
    // A dump as it was the last time is not read again; one that is not
    // asked for in this pass is forgotten.
    let before = std::mem::take(&mut kept.dumps);
    let mut dump = |path: &Path| -> Result<KernelDump, String> {
        let key = path.display().to_string().to_ascii_lowercase();
        // None: no such file, or one whose folder cannot be entered.
        let Some(stamp) = Stamp::of(path) else {
            return kdump::read(path);
        };
        let d = match before.get(&key) {
            Some((was, d)) if *was == stamp => d.clone(),
            _ => {
                kept.files_read += 1;
                kdump::read(path)
            }
        };
        kept.dumps.insert(key, (stamp, d.clone()));
        d
    };
    let note = |notes: &mut Vec<String>| {
        if !notes.iter().any(|n| n == DUMPS_NEED_ADMIN) {
            notes.push(DUMPS_NEED_ADMIN.to_string());
        }
    };
    let mut read: HashSet<String> = HashSet::new();
    for c in crashes.iter_mut() {
        if !matches!(c.kind, CrashKind::StopError | CrashKind::DriverReset) {
            continue;
        }
        let Some(path) = c.dump.clone() else {
            continue;
        };
        match dump(Path::new(&path)) {
            Ok(d) if same_stop(c, &d) => {
                read.insert(path.to_ascii_lowercase());
                apply(c, &d, &mut drivers);
            }
            // MEMORY.DMP is written over by the next stop.
            Ok(_) => c.dump = None,
            Err(_) if denied(Path::new(&path)) => note(notes),
            Err(_) => {}
        }
    }

    let Some(root) = std::env::var_os("SystemRoot").map(PathBuf::from) else {
        return;
    };
    let mut found: Vec<(PathBuf, CrashKind)> = Vec::new();
    let mut list =
        |dir: &Path, kind: CrashKind, notes: &mut Vec<String>| match std::fs::read_dir(dir) {
            Ok(entries) => {
                for e in entries.flatten() {
                    let path = e.path();
                    if e.file_type().is_ok_and(|t| t.is_dir()) {
                        if kind == CrashKind::DriverReset
                            && let Ok(inner) = std::fs::read_dir(&path)
                        {
                            found.extend(inner.flatten().map(|e| (e.path(), kind)));
                        }
                    } else {
                        found.push((path, kind));
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => note(notes),
            Err(_) => {}
        };
    list(&root.join("Minidump"), CrashKind::StopError, notes);
    list(
        &root.join("LiveKernelReports"),
        CrashKind::DriverReset,
        notes,
    );
    found.push((root.join("MEMORY.DMP"), CrashKind::StopError));
    found.retain(|(p, _)| {
        p.extension().is_some_and(|e| e.eq_ignore_ascii_case("dmp"))
            && !read.contains(&p.display().to_string().to_ascii_lowercase())
    });
    // The small dumps first: a big one of the same stop then adds nothing.
    found.sort_by_key(|(p, _)| std::fs::metadata(p).map_or(u64::MAX, |m| m.len()));

    for (path, kind) in found {
        let d = match dump(&path) {
            Ok(d) => d,
            Err(_) if denied(&path) => {
                note(notes);
                continue;
            }
            Err(_) => continue,
        };
        // The same stop in another dump: a small one beside MEMORY.DMP, or a
        // live report's whole kernel beside its small dump.
        if let Some(c) = crashes
            .iter_mut()
            .find(|c| c.kind == kind && same_stop(c, &d) && (c.at - d.at).abs() <= 6 * HOUR)
        {
            let told = c
                .kernel
                .as_ref()
                .is_some_and(|k| k.how.is_some() || !k.stack.is_empty());
            if !told && !d.drivers.is_empty() {
                c.dump = Some(path.display().to_string());
                apply(c, &d, &mut drivers);
            }
            continue;
        }
        let mut c = Crash {
            at: d.at,
            kind,
            program: "Windows".into(),
            dump: Some(path.display().to_string()),
            ..Crash::default()
        };
        if kind == CrashKind::DriverReset {
            c.detail = live_event_words(d.code).map(str::to_string);
        }
        apply(&mut c, &d, &mut drivers);
        crashes.push(c);
    }
}

/// The part of Windows that kept a live dump: its folder in
/// LiveKernelReports.
fn live_component(dump: &str) -> Option<String> {
    let folder = Path::new(dump).parent()?;
    let root = folder.parent()?.file_name()?.to_str()?;
    root.eq_ignore_ascii_case("LiveKernelReports")
        .then(|| folder.file_name()?.to_str().map(str::to_string))
        .flatten()
}

fn denied(path: &Path) -> bool {
    std::fs::File::open(path).is_err_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied)
}

/// Whether a dump is of this crash: the same code, and the same parameters
/// when the crash has them.
fn same_stop(c: &Crash, d: &KernelDump) -> bool {
    c.code.map(kdump::plain_code) == Some(kdump::plain_code(d.code))
        && c.kernel
            .as_ref()
            .is_none_or(|k| k.params == [0; 4] || k.params == d.params)
}

/// What a kernel dump says, onto its crash.
fn apply(c: &mut Crash, d: &KernelDump, drivers: &mut Drivers) {
    if d.at > 0 {
        c.at = d.at;
    }
    let code = kdump::plain_code(d.code);
    c.code = Some(code);
    // A code without words: the part of Windows that kept the dump says
    // what it was about (LiveKernelReports\NetAdapterCx\…).
    if c.kind == CrashKind::DriverReset
        && live_event_words(code).is_none()
        && let Some(part) = c.dump.as_deref().and_then(live_component)
    {
        c.detail = Some(format!("live kernel event 0x{code:X}, kept by {part}"));
    }
    let mut facts = KernelFacts {
        params: d.params,
        dump_kind: d.kind.label(),
        build: d.build,
        stack: d.stack.clone(),
        hardware: kdump::hardware(d.code),
        ..KernelFacts::default()
    };
    if let Some(b) = d.blame(&mut |name| drivers.windows_own(name)) {
        facts.how = Some(b.how);
        let windows = drivers.windows_own(&b.driver.name);
        // Windows' own files carry a hash where the time would be.
        let now = crate::recorder::unix_now();
        facts.built = (!windows
            && (946_684_800..=now + 86_400).contains(&u64::from(b.driver.stamp)))
        .then_some(b.driver.stamp);
        if let Some(file) = drivers.file(&b.driver.name) {
            c.module_path = Some(file.path.clone());
            facts.company.clone_from(&file.company);
            facts.description.clone_from(&file.description);
            facts.installed_version.clone_from(&file.version);
            facts.same_file = file.stamp.map(|s| s == b.driver.stamp);
            if facts.same_file == Some(true) {
                c.module_version.clone_from(&file.version);
            }
        }
        c.module = Some(b.driver.name);
    }
    c.kernel = Some(Box::new(facts));
}

/// A driver's file, as installed now.
struct DriverFile {
    path: String,
    company: Option<String>,
    description: Option<String>,
    version: Option<String>,
    /// The time stamped in it when it was built.
    stamp: Option<u32>,
}

/// The files of drivers by name: those loaded now, then Windows' folders.
struct Drivers {
    loaded: HashMap<String, String>,
    files: HashMap<String, Option<DriverFile>>,
}

impl Drivers {
    fn new() -> Self {
        let devices = crate::winfile::DeviceMap::build();
        let loaded = crate::modules::loaded_drivers(&devices)
            .into_iter()
            .map(|m| (m.name.to_ascii_lowercase(), m.path.to_string()))
            .collect();
        Self {
            loaded,
            files: HashMap::new(),
        }
    }

    fn file(&mut self, name: &str) -> Option<&DriverFile> {
        let key = name.to_ascii_lowercase();
        if !self.files.contains_key(&key) {
            let file = self.find(&key);
            self.files.insert(key.clone(), file);
        }
        self.files.get(&key)?.as_ref()
    }

    fn find(&self, key: &str) -> Option<DriverFile> {
        // The copies of the storage drivers that write a dump.
        let bare = key.strip_prefix("dump_").unwrap_or(key);
        let path = self
            .loaded
            .get(key)
            .or_else(|| self.loaded.get(bare))
            .cloned()
            .or_else(|| {
                let root = std::env::var("SystemRoot").ok()?;
                [
                    format!(r"{root}\System32\drivers\{bare}"),
                    format!(r"{root}\System32\{bare}"),
                ]
                .into_iter()
                .find(|p| Path::new(p).is_file())
            })?;
        let info = crate::winfile::file_info(&path);
        Some(DriverFile {
            stamp: pe_stamp(Path::new(&path)),
            path,
            company: info.company,
            description: info.description,
            version: info.version,
        })
    }

    /// Whether a driver is part of Windows, by its file's maker.
    fn windows_own(&mut self, name: &str) -> bool {
        self.file(name)
            .and_then(|f| f.company.as_deref())
            .is_some_and(|c| c.contains("Microsoft"))
    }
}

/// The time stamped in a PE file's header when it was built.
fn pe_stamp(path: &Path) -> Option<u32> {
    use std::io::Read;
    let mut head = Vec::with_capacity(4096);
    std::fs::File::open(path)
        .ok()?
        .take(4096)
        .read_to_end(&mut head)
        .ok()?;
    let at = |i: usize| Some(u32::from_le_bytes(head.get(i..i + 4)?.try_into().ok()?));
    let nt = at(0x3C)? as usize;
    (head.get(nt..nt + 4)? == b"PE\0\0").then_some(())?;
    at(nt + 8)
}

/// The dump among an event's attached files.
fn attached_dump(files: Option<&str>) -> Option<String> {
    files?
        .lines()
        .map(|l| l.trim().trim_start_matches(r"\\?\"))
        .find(|l| l.to_ascii_lowercase().ends_with(".dmp") && Path::new(l).exists())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpu_errors_in_a_burst_become_one() {
        let minute = 60 * SECOND;
        let gpu = |at: i64| Crash {
            at: at * minute,
            kind: CrashKind::GpuError,
            program: "nvlddmkm.sys".into(),
            detail: Some("an error".into()),
            ..Default::default()
        };
        let other = Crash {
            at: 50 * minute,
            program: "a.exe".into(),
            ..Default::default()
        };
        // Newest first: a burst of three five minutes apart, a crash, and
        // a lone error long before.
        let mut list = vec![gpu(100), gpu(95), gpu(90), other, gpu(10)];
        bursts(&mut list);
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].at, 100 * minute);
        assert_eq!(
            list[0].detail.as_deref(),
            Some("3 errors over 10 min. an error")
        );
        assert_eq!((list[0].burst, list[0].times()), (3, 3));
        assert_eq!(list[1].program, "a.exe");
        assert_eq!(list[2].detail.as_deref(), Some("an error"));
        assert_eq!((list[2].burst, list[2].times()), (0, 1));
    }

    /// One that never stops for a quarter of an hour is one line, however
    /// long it goes on.
    #[test]
    fn a_stream_of_errors_is_said_in_hours_and_days() {
        let minute = 60 * SECOND;
        let stream = |minutes: i64| {
            let mut list: Vec<Crash> = (0..=minutes / 10)
                .rev()
                .map(|i| Crash {
                    at: i * 10 * minute,
                    kind: CrashKind::Hardware,
                    program: "Processor".into(),
                    code: Some(19),
                    detail: Some("corrected".into()),
                    ..Default::default()
                })
                .collect();
            bursts(&mut list);
            assert_eq!(list.len(), 1);
            list.remove(0).detail.unwrap()
        };
        assert_eq!(stream(110), "12 errors over 110 min. corrected");
        assert_eq!(stream(300), "31 errors over 5 h. corrected");
        assert_eq!(stream(3 * 1440), "433 errors over 3 days. corrected");
    }

    /// Two volumes' errors come interleaved: each is its own burst, and a
    /// different error of the same disk is another.
    #[test]
    fn hardware_errors_are_one_line_for_each_part_and_error() {
        let minute = 60 * SECOND;
        let hw = |program: &str, code: u32, at: i64| Crash {
            at: at * minute,
            kind: CrashKind::Hardware,
            program: program.into(),
            code: Some(code),
            detail: Some("corrupt".into()),
            ..Default::default()
        };
        let mut list = vec![
            hw("Volume J:", 55, 100),
            hw("Volume K:", 55, 99),
            hw("Volume J:", 55, 98),
            hw("Disk 5", 51, 97),
            hw("Volume K:", 55, 96),
            hw("Disk 5", 153, 95),
            hw("Volume J:", 55, 60),
        ];
        bursts(&mut list);
        let lines: Vec<(&str, Option<u32>, &str)> = list
            .iter()
            .map(|c| (c.program.as_str(), c.code, c.detail.as_deref().unwrap()))
            .collect();
        assert_eq!(
            lines,
            [
                ("Volume J:", Some(55), "2 errors over 2 min. corrupt"),
                ("Volume K:", Some(55), "2 errors over 3 min. corrupt"),
                ("Disk 5", Some(51), "corrupt"),
                ("Disk 5", Some(153), "corrupt"),
                // More than a quarter of an hour before the others.
                ("Volume J:", Some(55), "corrupt"),
            ]
        );
    }
    use crate::evtlog::parse;

    fn xml(provider: &str, id: u32, at: &str, data: &[(&str, &str)]) -> String {
        let data: String = data
            .iter()
            .map(|(n, v)| {
                if n.is_empty() {
                    format!("<Data>{v}</Data>")
                } else {
                    format!("<Data Name='{n}'>{v}</Data>")
                }
            })
            .collect();
        format!(
            "<Event><System><Provider Name='{provider}'/><EventID>{id}</EventID>\
             <TimeCreated SystemTime='{at}'/></System><EventData>{data}</EventData></Event>"
        )
    }

    #[test]
    fn reads_a_crash_a_hang_and_a_dotnet_exception() {
        let created = crate::boot::filetime_of_iso("2026-11-10T15:40:58Z").unwrap();
        let created = format!("0x{created:x}");
        let events: Vec<Event> = [
            xml(
                ".NET Runtime",
                1026,
                "2026-11-10T15:44:57Z",
                &[(
                    "",
                    "Application: dotnet.exe\nCoreCLR Version: 11.0\nDescription: The process \
                     was terminated due to an unhandled exception.\nException Info: \
                     System.IO.FileNotFoundException: no such file\n   at Program.Main()",
                )],
            ),
            xml(
                "Application Error",
                1000,
                "2026-11-10T15:44:58Z",
                &[
                    ("AppName", "dotnet.exe"),
                    ("AppVersion", "11.0.26.53018"),
                    ("ModuleName", "KERNELBASE.dll"),
                    ("ModuleVersion", "10.0.26100.9711"),
                    ("ExceptionCode", "e0434352"),
                    ("FaultingOffset", "00000000000c408a"),
                    ("ProcessId", "0x1f40"),
                    ("ProcessCreationTime", created.as_str()),
                    ("AppPath", r"C:\Program Files\dotnet\dotnet.exe"),
                    ("ModulePath", r"C:\Windows\System32\KERNELBASE.dll"),
                    ("IntegratorReportId", "a331e111"),
                ],
            ),
            xml(
                "Application Hang",
                1002,
                "2026-11-09T11:08:55Z",
                &[
                    ("AppName", "reti-devtools.exe"),
                    ("AppVersion", "0.0.0.0"),
                    ("ProcessId", "0xce28"),
                    ("ExeFileName", r"D:\Reti\reti-devtools.exe"),
                    ("HangType", "Cross-process"),
                ],
            ),
            xml(
                "Windows Error Reporting",
                1001,
                "2026-11-11T18:26:56Z",
                &[
                    ("EventName", "RADAR_PRE_LEAK_64"),
                    ("P1", "anabolic.exe"),
                    ("P2", "0.7.1.0"),
                ],
            ),
            xml(
                "Windows Error Reporting",
                1001,
                "2026-11-11T20:44:14Z",
                &[("EventName", "APPCRASH"), ("P1", "chrome.exe")],
            ),
        ]
        .iter()
        .filter_map(|x| parse(x))
        .collect();
        let report = Report {
            folder: PathBuf::from(r"C:\WER\AppCrash_dotnet"),
            kind: "APPCRASH".into(),
            at: events[1].at,
            integrator_id: "a331e111".into(),
            dump: Some(PathBuf::from(r"C:\WER\AppCrash_dotnet\memory.hdmp")),
            ..Report::default()
        };
        let mut dumps = HashMap::new();
        dumps.insert(
            ("reti-devtools.exe".to_string(), 0xce28),
            PathBuf::from(r"C:\Dumps\reti-devtools.exe.52776.dmp"),
        );
        let list = assemble(&events, &[report], &dumps, Some(0));
        // The APPCRASH report event duplicates Application Error's: left out.
        assert_eq!(list.len(), 3);

        let crash = &list[0];
        assert_eq!(crash.kind, CrashKind::Crash);
        assert_eq!(crash.program, "dotnet.exe");
        assert_eq!(crash.module.as_deref(), Some("KERNELBASE.dll"));
        assert_eq!(crash.code, Some(0xE043_4352));
        assert_eq!(crash.pid, Some(0x1f40));
        assert_eq!(crash.ran_ms, Some(240_000));
        assert_eq!(
            crash.dump.as_deref(),
            Some(r"C:\WER\AppCrash_dotnet\memory.hdmp")
        );
        let detail = crash.detail.as_deref().unwrap();
        assert!(detail.starts_with("System.IO.FileNotFoundException: no such file"));
        assert!(detail.contains("at Program.Main()"));

        let hang = &list[1];
        assert_eq!(hang.kind, CrashKind::Hang);
        assert_eq!(hang.version, None);
        assert_eq!(
            hang.detail.as_deref(),
            Some("it was waiting for another process")
        );
        assert_eq!(
            hang.dump.as_deref(),
            Some(r"C:\Dumps\reti-devtools.exe.52776.dmp")
        );

        let leak = &list[2];
        assert_eq!(leak.kind, CrashKind::Leak);
        assert_eq!(leak.program, "anabolic.exe");
        assert_eq!(leak.version.as_deref(), Some("0.7.1.0"));
    }

    #[test]
    fn reads_a_report_and_keeps_one_the_logs_no_longer_have() {
        let text = "\u{feff}Version=1\r\nEventType=APPCRASH\r\nEventTime=134390397901552468\r\n\
                    ReportIdentifier=d8670a85\r\nSig[0].Name=Application Name\r\n\
                    Sig[0].Value=steamwebhelper.exe\r\nSig[1].Name=Application Version\r\n\
                    Sig[1].Value=11.15.70.27\r\nSig[3].Name=Fault Module Name\r\n\
                    Sig[3].Value=libcef.dll\r\nSig[6].Name=Exception Code\r\n\
                    Sig[6].Value=c0000409\r\nAppPath=C:\\Steam\\steamwebhelper.exe\r\n";
        let r = parse_report(text, Path::new(r"C:\WER\x")).unwrap();
        assert_eq!(r.kind, "APPCRASH");
        assert_eq!(r.sig("Fault Module Name"), Some("libcef.dll"));
        // The logs start after it: it is shown from the report.
        let list = assemble(&[], &[r], &HashMap::new(), Some(134_390_397_901_552_469));
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].program, "steamwebhelper.exe");
        assert_eq!(list[0].code, Some(0xC000_0409));
        assert_eq!(list[0].module.as_deref(), Some("libcef.dll"));
        assert_eq!(list[0].report.as_deref(), Some(r"C:\WER\x"));
    }

    #[test]
    fn a_report_is_read_once_until_it_changes() {
        let root = std::env::temp_dir().join(format!("anabolic-wer-{}", crate::random_hex(4)));
        let folder = root.join("AppCrash_x_1");
        std::fs::create_dir_all(&folder).unwrap();
        let write = |version: &str| {
            let text = format!(
                "\u{feff}Version=1\r\nEventType=APPCRASH\r\nEventTime=134390397901552468\r\n\
                 ReportIdentifier=d8670a85\r\nSig[0].Name=Application Name\r\n\
                 Sig[0].Value=steamwebhelper.exe\r\nSig[1].Name=Application Version\r\n\
                 Sig[1].Value={version}\r\n"
            );
            let bytes: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
            std::fs::write(folder.join("Report.wer"), bytes).unwrap();
        };
        write("11.15.70.27");
        let dirs = [root.clone()];
        let mut kept = Kept::default();
        let pass = |kept: &mut Kept| {
            kept.files_read = 0;
            let reports = reports_in(&dirs, &mut Vec::new(), kept);
            (reports, kept.files_read)
        };

        let (first, read) = pass(&mut kept);
        assert_eq!(read, 1);
        assert_eq!(first[0].sig("Application Version"), Some("11.15.70.27"));
        assert_eq!(first[0].dump, None);

        // As it was: from memory. A dump put beside it is still found.
        let dump = folder.join("memory.hdmp");
        std::fs::write(&dump, b"MDMP").unwrap();
        let (again, read) = pass(&mut kept);
        assert_eq!(read, 0);
        assert_eq!(again[0].sig("Application Version"), Some("11.15.70.27"));
        assert_eq!(again[0].dump.as_deref(), Some(dump.as_path()));

        // Written again, longer: read again.
        write("11.15.70.270");
        let (changed, read) = pass(&mut kept);
        assert_eq!(read, 1);
        assert_eq!(changed[0].sig("Application Version"), Some("11.15.70.270"));

        // Its folder gone: nothing is kept of it.
        std::fs::remove_dir_all(&folder).unwrap();
        let (gone, read) = pass(&mut kept);
        assert_eq!((gone.len(), read, kept.reports.len()), (0, 0, 0));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn counts_a_queued_kernel_report_once_at_the_time_it_happened() {
        // Error Reporting logs a queued report again each time it tries to
        // send it.
        let event = |at: &str| {
            xml(
                "Windows Error Reporting",
                1001,
                at,
                &[
                    ("EventName", "LiveKernelEvent"),
                    ("P1", "141"),
                    ("StorePath", r"C:\WER\ReportQueue\Kernel_141_x"),
                    ("ReportId", "438b7323-10a2-4135"),
                ],
            )
        };
        let events: Vec<Event> = [event("2026-12-08T07:30:06Z"), event("2026-12-08T10:21:49Z")]
            .iter()
            .map(|x| parse(x).unwrap())
            .collect();
        let report = Report {
            folder: PathBuf::from(r"C:\WER\ReportQueue\Kernel_141_x"),
            kind: "LiveKernelEvent".into(),
            at: 134_401_458_663_656_122,
            id: "438b7323-10a2-4135".into(),
            ..Report::default()
        };
        let list = assemble(&events, &[report], &HashMap::new(), Some(0));
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].kind, CrashKind::DriverReset);
        assert_eq!(list[0].at, 134_401_458_663_656_122);
        assert_eq!(list[0].code, Some(0x141));

        // A stop error's parameters, as the System log has them.
        assert_eq!(
            stop_params(
                "0x000000d1 (0x0000000000000010, 0x0000000000000002, 0x0000000000000000, 0xfffff80123456789)"
            ),
            Some([0x10, 2, 0, 0xFFFF_F801_2345_6789])
        );
        assert_eq!(stop_params("0x000000d1"), None);
    }

    #[test]
    fn names_store_apps_by_their_package() {
        assert_eq!(
            package_name("5319275A.WhatsAppDesktop_2.2642.101.0_x64__cv1g1gvanyjgm"),
            "WhatsAppDesktop"
        );
    }

    #[test]
    #[ignore = "reads this machine's logs"]
    fn reads_this_machines_crashes() {
        let c = read().unwrap();
        for x in c.crashes.iter().take(40) {
            println!(
                "{:?} {} {:?} {:?} {:?} {:?}",
                x.kind,
                x.program,
                x.module,
                x.code.map(|c| format!("{c:08x}")),
                x.dump,
                x.detail.as_deref().map(|d| d.lines().next().unwrap_or(""))
            );
        }
        println!("{} in {:?}; notes {:?}", c.crashes.len(), c.took, c.notes);
    }

    #[test]
    #[ignore = "reads this machine's logs"]
    fn a_second_read_reads_no_file_again() {
        let mut kept = Kept::default();
        let first = read_with(&mut kept).unwrap();
        let files = kept.files_read;
        let second = read_with(&mut kept).unwrap();
        println!(
            "first: {files} files in {:?}; again: {} files in {:?}; {} reports and {} dumps kept",
            first.took,
            kept.files_read,
            second.took,
            kept.reports.len(),
            kept.dumps.len()
        );
        assert!(files > 0, "this machine has no report or dump to read");
        assert_eq!(kept.files_read, 0);
        assert_eq!(
            format!("{:?}", first.crashes),
            format!("{:?}", second.crashes)
        );
    }
}
