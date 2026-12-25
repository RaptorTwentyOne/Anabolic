// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! Windows' side of what keeps the PC awake: the kernel's lists of power
//! requests and wake timers (what `powercfg /requests` and `/waketimers`
//! print), the power plan's times, the devices allowed to wake the PC and
//! the System log's records of its wakes.
//!
//! The two lists are told to administrators only. No process is opened
//! for any of it: the kernel says whose a request is, the service control
//! manager which service a tag stands for, the audio service which
//! programs have sound running on a device.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::OnceLock;

use windows::Win32::Foundation::{ERROR_SUCCESS, FreeLibrary, HINSTANCE, HLOCAL, LocalFree};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_AS_DATAFILE, LOAD_LIBRARY_AS_IMAGE_RESOURCE,
    LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::Win32::System::Power::{
    DEVICEPOWER_FILTER_WAKEENABLED, DevicePowerClose, DevicePowerEnumDevices, DevicePowerOpen,
    GetPwrCapabilities, GetSystemPowerStatus, PDCAP_WAKE_FROM_D0_SUPPORTED,
    PDCAP_WAKE_FROM_D1_SUPPORTED, PDCAP_WAKE_FROM_D2_SUPPORTED, PDCAP_WAKE_FROM_D3_SUPPORTED,
    PDCAP_WAKE_FROM_S0_SUPPORTED, PDCAP_WAKE_FROM_S1_SUPPORTED, PDCAP_WAKE_FROM_S2_SUPPORTED,
    PDCAP_WAKE_FROM_S3_SUPPORTED, PowerReadACValueIndex, PowerReadDCValueIndex,
    SYSTEM_POWER_CAPABILITIES, SYSTEM_POWER_STATUS,
};
use windows::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;
use windows::Win32::System::SystemServices::{
    GUID_ALLOW_RTC_WAKE, GUID_HIBERNATE_TIMEOUT, GUID_SLEEP_SUBGROUP, GUID_STANDBY_TIMEOUT,
    GUID_VIDEO_POWERDOWN_TIMEOUT, GUID_VIDEO_SUBGROUP,
};
use windows::Win32::UI::WindowsAndMessaging::LoadStringW;
use windows::core::{GUID, PCSTR, PCWSTR, PWSTR, s, w};

use super::{Asker, Awake, Plan, Request, Sound, Wake, WakeTimer};
use crate::boot::filetime_of_iso;
use crate::evtlog::{self, Event};
use crate::ntapi::NtPowerInformation;
use crate::util::{from_wide, wide};

/// NtPowerInformation's GetPowerRequestList and WakeTimerList.
const REQUEST_LIST: u32 = 45;
const WAKE_TIMER_LIST: u32 = 50;

const STATUS_ACCESS_DENIED: u32 = 0xC000_0022;
const STATUS_BUFFER_TOO_SMALL: u32 = 0xC000_0023;
const STATUS_PRIVILEGE_NOT_HELD: u32 = 0xC000_0061;

/// The most a list is given room for.
const MOST: usize = 16 << 20;
/// The wakes kept to show.
const WAKES: usize = 30;

const TROUBLESHOOTER: &str = "Microsoft-Windows-Power-Troubleshooter";
/// Its event 1: "The system has returned from a low power state", with
/// when it slept, when it woke and what woke it.
const RETURNED: &str = "<QueryList><Query Id=\"0\" Path=\"System\"><Select Path=\"System\">\
    *[System[Provider[@Name='Microsoft-Windows-Power-Troubleshooter'] and EventID=1]]\
    </Select></Query></QueryList>";

/// Why a list was not given.
enum Refused {
    /// It is told to administrators only.
    NotAllowed,
    Other(u32),
}

/// One of the kernel's two lists, as its bytes.
fn list(level: u32) -> Result<Vec<u8>, Refused> {
    let mut size = 64usize << 10;
    loop {
        // Zeroed, and aligned as the kernel's structures are: the call
        // does not say how much it wrote, and a list of none is all zeros.
        let mut room = vec![0u64; size / 8];
        let status = unsafe {
            NtPowerInformation(
                level,
                std::ptr::null(),
                0,
                room.as_mut_ptr().cast::<c_void>(),
                size as u32,
            )
        };
        match status as u32 {
            0 => return Ok(room.iter().flat_map(|word| word.to_le_bytes()).collect()),
            STATUS_BUFFER_TOO_SMALL if size < MOST => size *= 4,
            STATUS_ACCESS_DENIED | STATUS_PRIVILEGE_NOT_HELD => return Err(Refused::NotAllowed),
            other => return Err(Refused::Other(other)),
        }
    }
}

fn windows_dir() -> String {
    let mut buf = [0u16; 260];
    let n = unsafe { GetSystemWindowsDirectoryW(Some(&mut buf)) } as usize;
    String::from_utf16_lossy(&buf[..n.min(buf.len())])
}

/// A string of one of Windows' own files' resources, in the language
/// Windows shows. The file is read as data: nothing of it runs.
fn resource(file: &str, id: u16) -> Option<String> {
    let path = wide(&super::windows_file(file, &windows_dir())?);
    let module = unsafe {
        LoadLibraryExW(
            PCWSTR(path.as_ptr()),
            None,
            LOAD_LIBRARY_AS_DATAFILE | LOAD_LIBRARY_AS_IMAGE_RESOURCE,
        )
    }
    .ok()?;
    let mut buf = [0u16; 1024];
    let n = unsafe {
        LoadStringW(
            Some(HINSTANCE(module.0)),
            u32::from(id),
            PWSTR(buf.as_mut_ptr()),
            buf.len() as i32,
        )
    };
    let _ = unsafe { FreeLibrary(module) };
    (n > 0).then(|| String::from_utf16_lossy(&buf[..(n as usize).min(buf.len())]))
}

/// What the service control manager is asked about a tag.
#[repr(C)]
struct TagQuery {
    pid: u32,
    tag: u32,
    unknown: u32,
    /// The answer, to give back with LocalFree.
    buffer: *mut u16,
}

type QueryTag = unsafe extern "system" fn(*const u16, u32, *mut TagQuery) -> u32;

/// The name of the service that a tag stands for in a process that hosts
/// services: the service control manager is asked, the process is not
/// touched. None where Windows has no such call or no such service.
fn service_name(pid: u32, tag: u32) -> Option<String> {
    static QUERY: OnceLock<Option<QueryTag>> = OnceLock::new();
    let query = (*QUERY.get_or_init(|| unsafe {
        type Raw = unsafe extern "system" fn() -> isize;
        let library =
            LoadLibraryExW(w!("advapi32.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
        let symbol: PCSTR = s!("I_QueryTagInformation");
        Some(std::mem::transmute::<Raw, QueryTag>(GetProcAddress(
            library, symbol,
        )?))
    }))?;
    if tag == 0 {
        return None;
    }
    let mut asked = TagQuery {
        pid,
        tag,
        unknown: 0,
        buffer: std::ptr::null_mut(),
    };
    // 1: the name of the service of a tag.
    if unsafe { query(std::ptr::null(), 1, &mut asked) } != 0 || asked.buffer.is_null() {
        return None;
    }
    let name = unsafe { PCWSTR(asked.buffer).to_string() }.ok();
    let _ = unsafe { LocalFree(Some(HLOCAL(asked.buffer.cast()))) };
    name.filter(|name| !name.is_empty())
}

/// What the power plan in use does without input, on the power the PC
/// runs on now.
fn plan() -> Option<Plan> {
    let scheme = crate::power::active()?;
    let mut status = SYSTEM_POWER_STATUS::default();
    // 0: on its battery. A PC without one is on mains.
    let on_battery =
        unsafe { GetSystemPowerStatus(&mut status) }.is_ok() && status.ACLineStatus == 0;
    let value = |group: &GUID, setting: &GUID| {
        let mut value = 0u32;
        let read = unsafe {
            if on_battery {
                PowerReadDCValueIndex(None, Some(&scheme), Some(group), Some(setting), &mut value)
            } else {
                PowerReadACValueIndex(None, Some(&scheme), Some(group), Some(setting), &mut value).0
            }
        };
        (read == ERROR_SUCCESS.0).then_some(value)
    };
    Some(Plan {
        name: crate::power::name(&scheme),
        on_battery,
        screen_off: value(&GUID_VIDEO_SUBGROUP, &GUID_VIDEO_POWERDOWN_TIMEOUT),
        sleep: value(&GUID_SLEEP_SUBGROUP, &GUID_STANDBY_TIMEOUT),
        hibernate: value(&GUID_SLEEP_SUBGROUP, &GUID_HIBERNATE_TIMEOUT),
        wake_timers: value(&GUID_SLEEP_SUBGROUP, &GUID_ALLOW_RTC_WAKE),
    })
}

/// The devices allowed to wake the PC, by the names Device Manager has
/// for them: what `powercfg /devicequery wake_armed` lists.
fn armed() -> Vec<String> {
    let mut out = Vec::new();
    if !unsafe { DevicePowerOpen(None) } {
        return out;
    }
    let wakes = PDCAP_WAKE_FROM_D0_SUPPORTED.0
        | PDCAP_WAKE_FROM_D1_SUPPORTED.0
        | PDCAP_WAKE_FROM_D2_SUPPORTED.0
        | PDCAP_WAKE_FROM_D3_SUPPORTED.0
        | PDCAP_WAKE_FROM_S0_SUPPORTED.0
        | PDCAP_WAKE_FROM_S1_SUPPORTED.0
        | PDCAP_WAKE_FROM_S2_SUPPORTED.0
        | PDCAP_WAKE_FROM_S3_SUPPORTED.0;
    for index in 0..4096 {
        let mut name = [0u16; 1024];
        let mut size = std::mem::size_of_val(&name) as u32;
        let more = unsafe {
            DevicePowerEnumDevices(
                index,
                DEVICEPOWER_FILTER_WAKEENABLED,
                wakes,
                Some(name.as_mut_ptr().cast()),
                &mut size,
            )
        };
        if !more {
            break;
        }
        let name = from_wide(&name);
        if !name.is_empty() {
            out.push(name);
        }
    }
    let _ = unsafe { DevicePowerClose() };
    out
}

/// One time it slept and woke, from the log's record of its return.
fn wake_of(e: &Event) -> Option<Wake> {
    if !e.is(TROUBLESHOOTER, 1) {
        return None;
    }
    let woke = e.get("WakeTime").and_then(filetime_of_iso).unwrap_or(e.at);
    let slept = e.get("SleepTime").and_then(filetime_of_iso)?;
    // 5: hibernation, of the states a PC can be put in.
    let state = e.num("EffectiveState").or_else(|| e.num("TargetState"));
    Some(Wake {
        slept,
        woke,
        by: super::woke_by(
            e.num("WakeSourceType").unwrap_or(0),
            e.get("WakeSourceText").unwrap_or(""),
            e.get("WakeTimerOwner").unwrap_or(""),
        ),
        hibernated: state == Some(5),
    })
}

/// The last times it slept and woke, newest first.
fn wakes() -> Result<Vec<Wake>, String> {
    let mut out: Vec<Wake> = evtlog::query(RETURNED)?
        .iter()
        .filter_map(wake_of)
        .collect();
    out.sort_by_key(|w| std::cmp::Reverse(w.woke));
    out.truncate(WAKES);
    Ok(out)
}

const ADMINISTRATORS: &str = "Windows tells who holds the PC awake, and which timers are set to \
                              wake it, to administrators only: run Anabolic as administrator \
                              to see them.";

/// Everything; with a reading from `before`, what is slow to read and
/// seldom changes (the devices allowed to wake the PC, the log's wakes)
/// is taken from it.
pub(super) fn read(before: Option<&Awake>) -> Awake {
    let mut out = Awake {
        at: crate::sysinfo::now_filetime(),
        ..Default::default()
    };
    let mut caps = SYSTEM_POWER_CAPABILITIES::default();
    if unsafe { GetPwrCapabilities(&mut caps) } {
        out.modern = caps.AoAc;
        out.can_sleep = caps.SystemS1 || caps.SystemS2 || caps.SystemS3;
        out.can_hibernate = caps.SystemS4 && caps.HiberFilePresent;
    }
    out.plan = plan();

    // A string is looked up once, whoever gives it as a reason.
    let mut texts: HashMap<(String, u16), Option<String>> = HashMap::new();
    let mut text = |file: &str, id: u16| {
        texts
            .entry((file.to_ascii_lowercase(), id))
            .or_insert_with(|| resource(file, id))
            .clone()
    };
    let mut service = service_name;
    let mut refused = false;
    match list(REQUEST_LIST) {
        Ok(bytes) => match super::requests(&bytes) {
            Some(raw) => {
                let mut requests: Vec<Request> = raw
                    .into_iter()
                    .filter_map(|r| super::shown(r, &mut text, &mut service))
                    .collect();
                // The audio service is asked only when a device's driver
                // asks for something: most of the time none does.
                let of_a_device = requests.iter().any(
                    |r| matches!(&r.asker, Asker::Driver { device, .. } if !device.is_empty()),
                );
                if of_a_device && let Some(endpoints) = crate::audio::endpoints() {
                    let sound: Vec<(String, Sound)> = endpoints
                        .into_iter()
                        .map(|e| {
                            (
                                e.device,
                                Sound {
                                    endpoint: e.name,
                                    recording: e.recording,
                                    pids: e.pids,
                                },
                            )
                        })
                        .collect();
                    super::with_sound(&mut requests, &sound);
                }
                out.requests = Some(super::alike(requests, out.modern));
            }
            None => out.notes.push(
                "Windows' list of power requests is not laid out as this version of Anabolic \
                 knows it. `powercfg /requests` in a terminal run as administrator tells them."
                    .to_string(),
            ),
        },
        Err(Refused::NotAllowed) => refused = true,
        Err(Refused::Other(status)) => out.notes.push(format!(
            "Windows did not give its list of power requests (status {status:#010x})."
        )),
    }
    match list(WAKE_TIMER_LIST) {
        Ok(bytes) => match super::timers(&bytes) {
            Some(raw) => {
                let mut timers: Vec<WakeTimer> = raw
                    .into_iter()
                    .map(|t| WakeTimer {
                        asker: super::asker(t.caller, &mut service),
                        reason: super::reason(t.reason, &mut text),
                        due: out
                            .at
                            .saturating_add(i64::try_from(t.due_in).unwrap_or(i64::MAX)),
                        period_ms: t.period_ms,
                    })
                    .collect();
                timers.sort_by_key(|t| t.due);
                out.timers = Some(timers);
            }
            None => out.notes.push(
                "Windows' list of wake timers is not laid out as this version of Anabolic \
                 knows it. `powercfg /waketimers` in a terminal run as administrator tells them."
                    .to_string(),
            ),
        },
        Err(Refused::NotAllowed) => refused = true,
        Err(Refused::Other(status)) => out.notes.push(format!(
            "Windows did not give its list of wake timers (status {status:#010x})."
        )),
    }
    if refused {
        out.notes.insert(0, ADMINISTRATORS.to_string());
    }
    match before {
        Some(before) => {
            out.armed = before.armed.clone();
            out.wakes = before.wakes.clone();
            out.wakes_unknown = before.wakes_unknown.clone();
            out.log_from = before.log_from;
        }
        None => {
            out.armed = armed();
            match wakes() {
                Ok(wakes) => out.wakes = wakes,
                Err(e) => out.wakes_unknown = Some(e),
            }
            out.log_from = evtlog::oldest("System");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::awake::WokeBy;
    use crate::evtlog::parse;

    /// The record of a return from sleep, with the fields of the
    /// provider's manifest (version 3 of its event 1) and made-up values.
    fn returned(kind: u32, text: &str, owner: &str, state: u32) -> String {
        format!(
            "<Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'><System>\
             <Provider Name='Microsoft-Windows-Power-Troubleshooter' \
             Guid='{{cdc05e28-c449-49c6-b9d2-88cf761644df}}'/><EventID>1</EventID>\
             <Version>3</Version><Level>4</Level>\
             <TimeCreated SystemTime='2026-03-02T05:30:12.1234567Z'/>\
             <Channel>System</Channel></System><EventData>\
             <Data Name='SleepTime'>2026-03-01T23:10:00.0000000Z</Data>\
             <Data Name='WakeTime'>2026-03-02T05:30:10.0000000Z</Data>\
             <Data Name='SleepDuration'>611</Data><Data Name='WakeDuration'>1840</Data>\
             <Data Name='TargetState'>{state}</Data><Data Name='EffectiveState'>{state}</Data>\
             <Data Name='WakeSourceType'>{kind}</Data>\
             <Data Name='WakeSourceTextLength'>{}</Data>\
             <Data Name='WakeSourceText'>{text}</Data>\
             <Data Name='WakeTimerOwnerLength'>{}</Data>\
             <Data Name='WakeTimerContextLength'>0</Data>\
             <Data Name='NoMultiStageResumeReason'>0</Data>\
             <Data Name='WakeTimerOwner'>{owner}</Data><Data Name='WakeTimerContext'></Data>\
             <Data Name='CheckpointDuration'>0</Data></EventData></Event>",
            text.len(),
            owner.len()
        )
    }

    #[test]
    fn a_wake_is_read_from_the_logs_record_of_it() {
        let by_device = parse(&returned(5, "Example Ethernet Controller", "", 4)).unwrap();
        let wake = wake_of(&by_device).unwrap();
        assert_eq!(
            wake.by,
            WokeBy::Device("Example Ethernet Controller".into())
        );
        assert!(!wake.hibernated);
        // Six hours, twenty minutes and ten seconds asleep.
        assert_eq!(
            wake.woke - wake.slept,
            (6 * 3600 + 20 * 60 + 10) * 10_000_000
        );
        assert_eq!(
            Some(wake.woke),
            filetime_of_iso("2026-03-02T05:30:10.0000000Z")
        );

        let by_timer = parse(&returned(
            6,
            "Windows will execute 'NT TASK\\Example\\Nightly' scheduled task that requested \
             waking the computer.",
            r"\Device\HarddiskVolume3\Windows\System32\svchost.exe",
            5,
        ))
        .unwrap();
        let wake = wake_of(&by_timer).unwrap();
        assert!(wake.hibernated);
        assert_eq!(
            wake.by.sentence(),
            "A wake timer of svchost.exe: Windows will execute 'NT TASK\\Example\\Nightly' \
             scheduled task that requested waking the computer."
        );
        let by_button = parse(&returned(1, "", "", 4)).unwrap();
        assert_eq!(wake_of(&by_button).unwrap().by, WokeBy::PowerButton);
        // Another provider's event 1 is not one.
        let other = parse(
            &returned(1, "", "", 4).replace("Microsoft-Windows-Power-Troubleshooter", "Other"),
        )
        .unwrap();
        assert!(wake_of(&other).is_none());
    }

    /// Reads this machine as the page does and prints it: who holds it
    /// awake differs from one minute to the next, so what is asserted is
    /// only what holds on any machine.
    #[test]
    fn this_machine_is_read_in_a_moment() {
        let started = std::time::Instant::now();
        let read = read(None);
        let took = started.elapsed();
        println!("read in {took:?}: {}", read.verdict());
        // Again, with what is slow taken from the first.
        let started = std::time::Instant::now();
        let second = super::read(Some(&read));
        let again = started.elapsed();
        println!("and again in {again:?}");
        assert_eq!(second.armed, read.armed);
        assert_eq!(second.wakes, read.wakes);
        assert_eq!(second.log_from, read.log_from);
        assert_eq!(second.requests.is_some(), read.requests.is_some());
        // Every few seconds while the page shows: no part of a second.
        assert!(again < std::time::Duration::from_millis(250), "{again:?}");
        println!(
            "modern {} sleep {} hibernate {}; plan {:?}",
            read.modern, read.can_sleep, read.can_hibernate, read.plan
        );
        for r in read.requests.iter().flatten() {
            println!(
                "  {} x{} {:?} {:?} [{}] reason {:?} sound {:?}",
                r.asker.kind(),
                r.times,
                r.asks,
                r.effect(read.modern),
                r.asker.name(),
                r.reason,
                r.sound
            );
        }
        for t in read.timers.iter().flatten() {
            println!(
                "  timer in {} s: {} {:?}",
                (t.due - read.at) / 10_000_000,
                t.asker.name(),
                t.reason
            );
        }
        println!("armed: {:?}", read.armed);
        println!("wakes: {:?}", read.wakes.first());
        println!("log from {:?}, notes {:?}", read.log_from, read.notes);
        assert!(read.plan.is_some(), "a power plan is in use");
        // The lists are given to an administrator, and to no one else.
        if crate::hardening::is_elevated() {
            assert!(
                read.requests.is_some() && read.timers.is_some(),
                "{:?}",
                read.notes
            );
        } else {
            assert!(read.requests.is_none() && !read.notes.is_empty());
        }
        // A thread of its own reads it while the page shows: no part of a
        // second.
        assert!(took < std::time::Duration::from_secs(2), "{took:?}");
    }

    #[test]
    fn a_reason_is_read_from_windows_own_file() {
        // What the audio drivers give as their reason: a string of
        // mmres.dll, in the language Windows shows.
        let text = resource("mmres.dll", 900);
        println!("{text:?}");
        assert!(text.is_some_and(|t| !t.trim().is_empty()));
        assert_eq!(resource("no-such-file-anywhere.dll", 1), None);
        // A file that is not Windows' own is not opened.
        assert_eq!(resource(r"D:\somewhere\else.dll", 1), None);
    }
}
