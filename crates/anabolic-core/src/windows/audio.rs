// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! The audio engine's glitch events from a trace session of our own, and
//! the programs with sound running from the audio service's list of
//! sessions. No process is opened for either: the engine writes the events
//! itself, and the service says whose each session is.
//!
//! Only the provider's glitch keyword is turned on. With it the engine
//! writes nothing while sound flows, and one event each period (10 ms) for
//! a stream that is behind: measured on a starved stream, 22 events for 220
//! ms. Its other keywords write thousands of events a second and are left
//! alone.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::Thread;
use std::time::Duration;

use windows::Win32::Devices::Properties::{
    DEVPKEY_Device_DeviceDesc, DEVPKEY_Device_FriendlyName, DEVPKEY_Device_Parent,
};
use windows::Win32::Media::Audio::{
    AudioSessionStateActive, DEVICE_STATE_ACTIVE, EDataFlow, IAudioSessionControl2,
    IAudioSessionManager2, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, eCapture, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};
use windows::core::{GUID, Interface};

use super::{
    AudioStats, Dropout, FIRST, LAST, Runs, STARVED, Sample, Verdict, capture_side, judge, kind_of,
};
use crate::etw::{self, Buffers, QpcClock, Session};

/// Microsoft-Windows-Audio.
const AUDIO: GUID = GUID::from_u128(0xae4bd3be_f36f_45b6_8d21_bdd6fb832853);
/// Its glitch detection events, all of them verbose.
const GLITCHES: u64 = 0x0400_0000_0000_0000;
const LEVEL_VERBOSE: u8 = 5;
/// The dropouts kept to show.
const KEPT: usize = 100;
/// How often who has sound running is read.
const EVERY: Duration = Duration::from_secs(1);
/// How long until the audio service is asked again after it did not answer.
const LATER: Duration = Duration::from_secs(10);
/// The readings kept: a glitch is set against the ones around it once it
/// is known to have ended, seconds later.
const SAMPLES: usize = 120;
/// Windows' own sounds belong to no one program.
const SYSTEM_SOUNDS: &str = "System sounds";

struct Shared {
    runs: Runs,
    samples: VecDeque<Sample>,
}

pub struct AudioTracer {
    shared: Arc<Mutex<Shared>>,
    clock: QpcClock,
    session: Session,
    stop: Arc<AtomicBool>,
    reader: Option<Thread>,
    dropouts: VecDeque<Dropout>,
    count: u64,
    at_an_edge: u32,
    /// The names of the programs that had sound running, for when they have
    /// exited.
    names: HashMap<u32, Arc<str>>,
}

impl AudioTracer {
    pub fn start() -> Result<Self, String> {
        // A few events a second at the most: small buffers do.
        let buffers = Buffers {
            kb: 32,
            min: 4,
            max: 0,
        };
        let session = Session::start_instance("Anabolic-Audio", 0, 0, 0, buffers)?;
        let clock = QpcClock::new();
        let mut runs = Runs::new(clock.freq as f64 / 1000.0);
        // A stream that is behind at this very moment was so before.
        runs.listening_since(QpcClock::ticks());
        session.enable(&AUDIO, LEVEL_VERBOSE, GLITCHES)?;
        let shared = Arc::new(Mutex::new(Shared {
            runs,
            samples: VecDeque::new(),
        }));
        let sink = shared.clone();
        session.consume(move |record| {
            let header = &record.EventHeader;
            let id = header.EventDescriptor.Id;
            if header.ProviderId != AUDIO || !(FIRST..=LAST).contains(&id) {
                return;
            }
            // Every one of them begins with the address of the stream it
            // is about.
            let d = etw::user_data(record);
            let size = etw::pointer_size(record);
            let mut stream = etw::pointer_at(d, 0, size).unwrap_or(0);
            // The stream's buffer size goes into what tells streams apart:
            // an address is another stream's once the first is gone.
            if id == STARVED
                && let Some(buffer) = etw::u32_at(d, size + 8)
            {
                stream ^= u64::from(buffer) << 44;
            }
            if let Ok(mut shared) = sink.lock() {
                shared
                    .runs
                    .event(id, stream, header.TimeStamp, header.ProcessId);
            }
        })?;
        let stop = Arc::new(AtomicBool::new(false));
        let reader = std::thread::Builder::new()
            .name("audio-sessions".into())
            .spawn({
                let (sink, stop) = (shared.clone(), stop.clone());
                move || read_sessions(&sink, &stop)
            })
            .ok()
            .map(|handle| handle.thread().clone());
        Ok(Self {
            shared,
            clock,
            session,
            stop,
            reader,
            dropouts: VecDeque::new(),
            count: 0,
            at_an_edge: 0,
            names: HashMap::new(),
        })
    }

    /// The name a program has now, or had when it was last seen.
    fn named(&mut self, pid: u32, now: Option<Arc<str>>) -> Arc<str> {
        if pid == 0 {
            return Arc::from(SYSTEM_SOUNDS);
        }
        match now {
            Some(name) => {
                self.names.insert(pid, name.clone());
                name
            }
            None => self
                .names
                .get(&pid)
                .cloned()
                .unwrap_or_else(|| Arc::from(format!("pid {pid}"))),
        }
    }

    /// The dropouts so far. `name_of` gives the name of a running process.
    pub fn take(&mut self, name_of: impl Fn(u32) -> Option<Arc<str>>) -> AudioStats {
        let now = QpcClock::ticks();
        // The engine's own process is nobody's program: an event it wrote
        // names no one.
        let engine = |pid: u32| name_of(pid).is_some_and(|n| n.eq_ignore_ascii_case("audiodg.exe"));
        let (judged, idle_streams, latest) = {
            let Ok(mut shared) = self.shared.lock() else {
                return AudioStats::default();
            };
            let found = shared.runs.take(now);
            let judged: Vec<_> = found
                .into_iter()
                .map(|mut found| {
                    if found.pid != 0 && engine(found.pid) {
                        found.pid = 0;
                    }
                    let verdict = judge(&found, &shared.samples);
                    (found, verdict)
                })
                .collect();
            (
                judged,
                shared.runs.unused(now),
                shared.samples.back().cloned().unwrap_or_default(),
            )
        };
        // Whoever has sound running is named while it is there to ask.
        let mut playing: Vec<Arc<str>> = Vec::new();
        for &pid in &latest.playing {
            let name = self.named(pid, name_of(pid));
            if !playing.contains(&name) {
                playing.push(name);
            }
        }
        for &pid in &latest.recording {
            self.named(pid, name_of(pid));
        }
        for (found, verdict) in judged {
            let pids = match verdict {
                Verdict::Edge => {
                    self.at_an_edge += 1;
                    continue;
                }
                Verdict::Dropout(pids) => pids,
            };
            let Some((kind, what)) = kind_of(found.id) else {
                continue;
            };
            let mut programs: Vec<(u32, Arc<str>)> = Vec::new();
            for pid in pids {
                let name = self.named(pid, name_of(pid));
                if !programs.iter().any(|(_, known)| *known == name) {
                    programs.push((pid, name));
                }
            }
            self.count += 1;
            if self.dropouts.len() == KEPT {
                self.dropouts.pop_front();
            }
            self.dropouts.push_back(Dropout {
                at: self.clock.wall(found.began),
                ticks: found.began,
                kind,
                capture: capture_side(found.id),
                ms: found.ms,
                more: found.more,
                what,
                programs,
            });
        }
        if self.names.len() > 256 {
            self.names
                .retain(|pid, _| latest.playing.contains(pid) || latest.recording.contains(pid));
        }
        AudioStats {
            dropouts: self.dropouts.iter().cloned().collect(),
            count: self.count,
            idle_streams,
            at_an_edge: self.at_an_edge,
            playing,
            lost_events: self.session.lost().0,
        }
    }
}

impl Drop for AudioTracer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(reader) = &self.reader {
            reader.unpark();
        }
    }
}

/// COM for this thread while it runs.
struct Com(bool);

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

/// Reads who has sound running, once a second until told to stop. On a
/// thread of its own: the audio service is asked across processes, and
/// nothing else waits for its answer.
fn read_sessions(sink: &Mutex<Shared>, stop: &AtomicBool) {
    let _com = Com(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok());
    let mut devices: Option<IMMDeviceEnumerator> = None;
    while !stop.load(Ordering::Relaxed) {
        if devices.is_none() {
            devices = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.ok();
        }
        let at = QpcClock::ticks();
        let read = devices
            .as_ref()
            .and_then(|devices| Some((running(devices, eRender)?, running(devices, eCapture)?)));
        match read {
            Some((playing, recording)) => {
                if let Ok(mut shared) = sink.lock() {
                    if shared.samples.len() == SAMPLES {
                        shared.samples.pop_front();
                    }
                    shared.samples.push_back(Sample {
                        at,
                        playing,
                        recording,
                    });
                }
                std::thread::park_timeout(EVERY);
            }
            // The service is not there, or went away (it can be restarted):
            // asked anew, and not every second.
            None => {
                devices = None;
                std::thread::park_timeout(LATER);
            }
        }
    }
}

/// The processes with a session running on the devices of one direction,
/// in order; 0 stands for Windows' own sounds. None when the service did
/// not answer.
fn running(enumerator: &IMMDeviceEnumerator, flow: EDataFlow) -> Option<Vec<u32>> {
    let devices = unsafe { enumerator.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE) }.ok()?;
    let mut pids = Vec::new();
    for at in 0..unsafe { devices.GetCount() }.ok()? {
        let Ok(device) = (unsafe { devices.Item(at) }) else {
            continue;
        };
        pids.extend(sessions(&device));
    }
    pids.sort_unstable();
    pids.dedup();
    Some(pids)
}

/// The processes with a session running on one endpoint, in order; 0
/// stands for Windows' own sounds.
fn sessions(device: &IMMDevice) -> Vec<u32> {
    let mut pids = Vec::new();
    let Ok(manager) = (unsafe { device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) })
    else {
        return pids;
    };
    let Ok(sessions) = (unsafe { manager.GetSessionEnumerator() }) else {
        return pids;
    };
    for at in 0..unsafe { sessions.GetCount() }.unwrap_or(0) {
        let Ok(session) = (unsafe { sessions.GetSession(at) }) else {
            continue;
        };
        if !matches!(unsafe { session.GetState() }, Ok(state) if state == AudioSessionStateActive) {
            continue;
        }
        let Ok(session) = session.cast::<IAudioSessionControl2>() else {
            continue;
        };
        // S_OK for the session of Windows' own sounds.
        if unsafe { session.IsSystemSoundsSession() }.0 == 0 {
            pids.push(0);
        } else if let Ok(pid) = unsafe { session.GetProcessId() } {
            pids.push(pid);
        }
    }
    pids.sort_unstable();
    pids.dedup();
    pids
}

/// An endpoint that has sound running, with the device it is of.
pub(crate) struct Endpoint {
    /// The instance path of the sound device the endpoint is on: the
    /// device a driver names when it asks Windows to stay awake for it.
    pub device: String,
    /// As Windows' sound settings call it: "Speakers (Realtek USB Audio)".
    pub name: String,
    /// It records.
    pub recording: bool,
    /// The processes with a session running on it; 0 for Windows' own
    /// sounds.
    pub pids: Vec<u32>,
}

/// The endpoints with sound running now, asked of the audio service once.
/// None when it did not answer. No process is opened: the service says
/// whose each session is, and Windows' device tree which device an
/// endpoint is on.
pub(crate) fn endpoints() -> Option<Vec<Endpoint>> {
    let _com = Com(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok());
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.ok()?;
    let mut out = Vec::new();
    for (flow, recording) in [(eRender, false), (eCapture, true)] {
        let devices = unsafe { enumerator.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE) }.ok()?;
        for at in 0..unsafe { devices.GetCount() }.ok()? {
            let Ok(device) = (unsafe { devices.Item(at) }) else {
                continue;
            };
            let pids = sessions(&device);
            if pids.is_empty() {
                continue;
            }
            // An endpoint is a device of its own under the sound device:
            // SWD\MMDEVAPI\ and its id.
            let Ok(id) = (unsafe { device.GetId() }) else {
                continue;
            };
            let node = unsafe { id.to_string() }
                .ok()
                .and_then(|id| crate::devices::node(&format!("SWD\\MMDEVAPI\\{id}")));
            unsafe { CoTaskMemFree(Some(id.0 as *const std::ffi::c_void)) };
            let Some(node) = node else {
                continue;
            };
            let Some(parent) = crate::devices::text(node, &DEVPKEY_Device_Parent) else {
                continue;
            };
            out.push(Endpoint {
                device: parent,
                name: crate::devices::text(node, &DEVPKEY_Device_FriendlyName)
                    .or_else(|| crate::devices::text(node, &DEVPKEY_Device_DeviceDesc))
                    .unwrap_or_default(),
                recording,
                pids,
            });
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Asks the audio service as the reader does. A machine without sound
    /// has nothing to list, and that is an answer too.
    #[test]
    fn who_has_sound_running_is_read_in_a_moment() {
        let _com = Com(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok());
        let devices: IMMDeviceEnumerator =
            match unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) } {
                Ok(devices) => devices,
                Err(e) => {
                    println!("no audio here: {e}");
                    return;
                }
            };
        let started = std::time::Instant::now();
        let mut read = None;
        for _ in 0..10 {
            read = Some((running(&devices, eRender), running(&devices, eCapture)));
        }
        let each = started.elapsed() / 10;
        println!("{read:?}, {each:?} each");
        // Once a second on a thread of its own: no noticeable part of it.
        assert!(each < Duration::from_millis(250), "{each:?}");
    }
}
