// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! Gathers what a late frame is weighed against, on Windows: a kernel trace
//! session of its own with the sampled profile (every busy processor reports
//! the thread it runs and where, once a millisecond), the DPC and interrupt
//! events, and the threads, processes and modules as they start and load
//! (the ones already there come with the session's rundown).
//!
//! The recorded program is never opened: which thread is whose and which
//! module an address lies in is what the kernel says of them, the way
//! Windows Performance Recorder learns it. Only the last seconds are kept;
//! a frame is weighed soon after it was drawn or not at all.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Diagnostics::Etw::{
    CONTROLTRACE_HANDLE, EVENT_TRACE_FLAG_DPC, EVENT_TRACE_FLAG_IMAGE_LOAD,
    EVENT_TRACE_FLAG_INTERRUPT, EVENT_TRACE_FLAG_PROCESS, EVENT_TRACE_FLAG_PROFILE,
    EVENT_TRACE_FLAG_THREAD, EVENT_TRACE_SYSTEM_LOGGER_MODE, ImageLoadGuid, PerfInfoGuid,
    ProcessGuid, TRACE_PROFILE_INTERVAL, ThreadGuid, TraceQueryInformation,
    TraceSampledProfileIntervalInfo,
};
use windows::Win32::System::Threading::{ALL_PROCESSOR_GROUPS, GetActiveProcessorCount};

use crate::etw::{
    Buffers, OPCODE_PROCESS_RUNDOWN, OPCODE_PROCESS_START, QpcClock, Session, pointer_at,
    pointer_size, process_image, u32_at, u64_at, user_data,
};

use super::*;

const OPCODE_SAMPLED_PROFILE: u8 = 46;
const OPCODE_THREADED_DPC: u8 = 66;
const OPCODE_ISR: u8 = 67;
const OPCODE_DPC: u8 = 68;
const OPCODE_TIMER_DPC: u8 = 69;
const OPCODE_THREAD_START: u8 = 1;
const OPCODE_THREAD_RUNDOWN: u8 = 3;
const OPCODE_IMAGE_UNLOAD: u8 = 2;
const OPCODE_IMAGE_RUNDOWN: u8 = 3;
const OPCODE_IMAGE_LOAD: u8 = 10;

/// What is kept: the two seconds that say what is usual, a frame of up to
/// two more, and the time until it is asked about, which is a refresh of
/// the collector (ten seconds at the slowest) after the trace delivers it.
const KEPT_MS: f64 = 20_000.0;
/// The consumer hands over what it gathered after this many events, or this
/// much of the trace's time.
const HAND_OVER: usize = 1024;
const HAND_OVER_MS: f64 = 50.0;
/// Events of different processors arrive in order only roughly: a frame is
/// weighed once the trace is this far past its end.
const SETTLED_MS: f64 = 50.0;
/// No DPC or interrupt runs this long (see the latency trace): a longer one
/// has a bad start time.
const PLAUSIBLE_MS: f64 = 1000.0;

struct Image {
    base: u64,
    end: u64,
    name: Arc<str>,
}

/// Modules by their base address.
#[derive(Default)]
struct Images(Vec<Image>);

impl Images {
    fn load(&mut self, base: u64, size: u64, path: &str) {
        let name = path.rsplit(['\\', '/']).next().unwrap_or(path);
        let image = Image {
            base,
            end: base.saturating_add(size),
            name: name.into(),
        };
        let at = self.0.partition_point(|i| i.base < base);
        match self.0.get_mut(at) {
            Some(known) if known.base == base => *known = image,
            _ => self.0.insert(at, image),
        }
    }

    fn unload(&mut self, base: u64) {
        let at = self.0.partition_point(|i| i.base < base);
        if self.0.get(at).is_some_and(|i| i.base == base) {
            self.0.remove(at);
        }
    }

    fn name(&self, ip: u64) -> Option<Arc<str>> {
        let at = self.0.partition_point(|i| i.base <= ip);
        self.0
            .get(at.checked_sub(1)?)
            .filter(|i| ip < i.end)
            .map(|i| i.name.clone())
    }
}

#[derive(Default)]
struct Shared {
    samples: VecDeque<Sample>,
    held: VecDeque<Held>,
    /// Thread -> process, for the threads running when the trace began and
    /// the ones started since.
    owners: HashMap<u32, u32>,
    programs: HashMap<u32, Arc<str>>,
    /// The recorded program's modules, and the kernel's.
    own: Images,
    kernel: Images,
    /// The newest time delivered.
    latest: i64,
}

/// What the consumer gathered since it last handed over.
#[derive(Default)]
struct Batch {
    samples: Vec<Sample>,
    held: Vec<Held>,
    latest: i64,
}

struct Lookup<'a> {
    pid: u32,
    owners: &'a HashMap<u32, u32>,
    programs: &'a HashMap<u32, Arc<str>>,
    own: &'a Images,
    kernel: &'a Images,
}

impl Names for Lookup<'_> {
    fn owner(&self, tid: u32) -> Option<u32> {
        if tid == 0 {
            // The idle threads.
            return Some(0);
        }
        self.owners.get(&tid).copied()
    }

    fn program(&self, pid: u32) -> Option<Arc<str>> {
        self.programs.get(&pid).cloned()
    }

    fn module(&self, pid: u32, ip: u64) -> Option<Arc<str>> {
        if ip >= KERNEL_SPACE {
            self.kernel.name(ip)
        } else if pid == self.pid {
            self.own.name(ip)
        } else {
            None
        }
    }
}

/// The time between two samples of the profile, ms: a millisecond unless a
/// profiler on this machine set another.
fn sample_interval_ms() -> f32 {
    let mut info = TRACE_PROFILE_INTERVAL::default();
    let mut returned = 0u32;
    let err = unsafe {
        TraceQueryInformation(
            CONTROLTRACE_HANDLE::default(),
            TraceSampledProfileIntervalInfo,
            (&raw mut info).cast(),
            size_of::<TRACE_PROFILE_INTERVAL>() as u32,
            Some(&mut returned),
        )
    };
    if err == ERROR_SUCCESS && info.Interval > 0 {
        // In units of 100 ns.
        info.Interval as f32 / 10_000.0
    } else {
        1.0
    }
}

/// Why a frame was not weighed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Missing {
    /// The trace has not delivered its time yet: ask again in a moment.
    NotYet,
    /// It began before what is kept: too long ago, or before the trace.
    Gone,
}

pub struct EvidenceTracer {
    shared: Arc<Mutex<Shared>>,
    clock: QpcClock,
    pid: u32,
    began: i64,
    sample_ms: f32,
    cpus: u16,
    session: Session,
}

impl EvidenceTracer {
    /// Starts gathering for the frames of `pid`.
    pub fn start(pid: u32) -> Result<Self, String> {
        // The kernel's profiler needs this switched on.
        let _ = crate::hardening::enable_privilege(windows::core::w!("SeSystemProfilePrivilege"));
        let flags = EVENT_TRACE_FLAG_PROFILE.0
            | EVENT_TRACE_FLAG_DPC.0
            | EVENT_TRACE_FLAG_INTERRUPT.0
            | EVENT_TRACE_FLAG_THREAD.0
            | EVENT_TRACE_FLAG_PROCESS.0
            | EVENT_TRACE_FLAG_IMAGE_LOAD.0;
        // One after another in a process, each under a name of its own: a
        // new one must not stop the one before it while that still ends.
        static INSTANCE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let instance = INSTANCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // The rundown names every module of every process at once: room
        // for it.
        let session = Session::start_instance(
            "Anabolic-Evidence",
            instance,
            EVENT_TRACE_SYSTEM_LOGGER_MODE,
            flags,
            Buffers {
                kb: 512,
                min: 32,
                max: 256,
            },
        )?;
        let clock = QpcClock::new();
        let began = QpcClock::ticks();
        let plausible = clock.from_ms(PLAUSIBLE_MS);
        let hand_over = clock.from_ms(HAND_OVER_MS);
        let kept = clock.from_ms(KEPT_MS);
        let shared = Arc::new(Mutex::new(Shared::default()));
        let sink = shared.clone();
        let mut batch = Batch::default();
        let mut handed = 0i64;
        session.consume_urgently(move |record| {
            let header = &record.EventHeader;
            let opcode = header.EventDescriptor.Opcode;
            let data = user_data(record);
            let at = header.TimeStamp;
            if header.ProviderId == PerfInfoGuid {
                let cpu = unsafe { record.BufferContext.Anonymous.ProcessorIndex };
                match opcode {
                    OPCODE_SAMPLED_PROFILE => {
                        // InstructionPointer, ThreadId, Count.
                        let p = pointer_size(record);
                        if let (Some(ip), Some(tid)) = (pointer_at(data, 0, p), u32_at(data, p)) {
                            let weight = data
                                .get(p + 4..p + 6)
                                .map_or(1, |b| u16::from_le_bytes([b[0], b[1]]).max(1));
                            batch.samples.push(Sample {
                                at,
                                ip,
                                tid,
                                cpu,
                                weight,
                            });
                        }
                    }
                    OPCODE_DPC | OPCODE_TIMER_DPC | OPCODE_THREADED_DPC | OPCODE_ISR => {
                        // InitialTime, Routine. The event's own time is its
                        // end.
                        if let (Some(initial), Some(routine)) = (u64_at(data, 0), u64_at(data, 8)) {
                            let start = initial as i64;
                            if start >= began && at >= start && at - start <= plausible {
                                batch.held.push(Held {
                                    start,
                                    end: at,
                                    routine,
                                    cpu,
                                });
                            }
                        }
                    }
                    _ => return,
                }
                batch.latest = batch.latest.max(at);
                if batch.samples.len() + batch.held.len() < HAND_OVER
                    && batch.latest - handed < hand_over
                {
                    return;
                }
                handed = batch.latest;
                let Ok(mut shared) = sink.lock() else { return };
                shared.samples.extend(batch.samples.drain(..));
                shared.held.extend(batch.held.drain(..));
                shared.latest = shared.latest.max(batch.latest);
                let oldest = shared.latest - kept;
                while shared.samples.front().is_some_and(|s| s.at < oldest) {
                    shared.samples.pop_front();
                }
                while shared.held.front().is_some_and(|h| h.end < oldest) {
                    shared.held.pop_front();
                }
            } else if header.ProviderId == ThreadGuid {
                if opcode == OPCODE_THREAD_START || opcode == OPCODE_THREAD_RUNDOWN {
                    // ProcessId, TThreadId, ...
                    if let (Some(owner), Some(tid)) = (u32_at(data, 0), u32_at(data, 4))
                        && let Ok(mut shared) = sink.lock()
                    {
                        shared.owners.insert(tid, owner);
                    }
                }
            } else if header.ProviderId == ProcessGuid {
                if (opcode == OPCODE_PROCESS_START || opcode == OPCODE_PROCESS_RUNDOWN)
                    && let Some((owner, image)) = process_image(data)
                    && let Ok(mut shared) = sink.lock()
                {
                    shared.programs.insert(owner, Arc::from(image));
                }
            } else if header.ProviderId == ImageLoadGuid {
                // ImageBase, ImageSize, ProcessId, ... FileName at 3 pointers
                // and 32 bytes in. The kernel's own modules come as process
                // 0's.
                let p = pointer_size(record);
                let owner = u32_at(data, 2 * p);
                if owner != Some(pid) && owner != Some(0) {
                    return;
                }
                let (Some(base), Some(size)) = (pointer_at(data, 0, p), pointer_at(data, p, p))
                else {
                    return;
                };
                let Ok(mut shared) = sink.lock() else { return };
                let images = if owner == Some(0) {
                    &mut shared.kernel
                } else {
                    &mut shared.own
                };
                match opcode {
                    OPCODE_IMAGE_LOAD | OPCODE_IMAGE_RUNDOWN => {
                        let path: Vec<u16> = data
                            .get(3 * p + 32..)
                            .unwrap_or(&[])
                            .as_chunks::<2>()
                            .0
                            .iter()
                            .map(|&b| u16::from_le_bytes(b))
                            .take_while(|&c| c != 0)
                            .collect();
                        images.load(base, size, &String::from_utf16_lossy(&path));
                    }
                    OPCODE_IMAGE_UNLOAD => images.unload(base),
                    _ => {}
                }
            }
        })?;
        Ok(Self {
            shared,
            clock,
            pid,
            began,
            sample_ms: sample_interval_ms(),
            cpus: unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) }.min(u16::MAX as u32)
                as u16,
            session,
        })
    }

    /// The program whose modules are known.
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// What ran during the frame.
    pub fn weigh(&self, ask: &Ask) -> Result<Evidence, Missing> {
        let mut guard = self.shared.lock().map_err(|_| Missing::Gone)?;
        let shared = &mut *guard;
        if shared.latest < ask.end + self.clock.from_ms(SETTLED_MS) {
            return Err(Missing::NotYet);
        }
        let from = self.began.max(shared.latest - self.clock.from_ms(KEPT_MS));
        // A frame cut short by what was let go would be weighed by half of
        // what ran in it.
        if ask.start < from {
            return Err(Missing::Gone);
        }
        let got = Gathered {
            samples: shared.samples.make_contiguous(),
            held: shared.held.make_contiguous(),
            from,
            ticks_per_ms: self.clock.freq as f64 / 1000.0,
            sample_ms: self.sample_ms,
            cpus: self.cpus,
        };
        let names = Lookup {
            pid: self.pid,
            owners: &shared.owners,
            programs: &shared.programs,
            own: &shared.own,
            kernel: &shared.kernel,
        };
        Ok(super::weigh(ask, &got, &names))
    }

    /// Events the session dropped so far.
    pub fn lost(&self) -> u32 {
        self.session.lost().0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn modules_are_found_by_address_and_forgotten_when_unloaded() {
        let mut images = Images::default();
        images.load(0x3000, 0x1000, r"\Device\HarddiskVolume3\Games\b.dll");
        images.load(0x1000, 0x1000, r"\Device\HarddiskVolume3\Games\a.exe");
        assert_eq!(images.name(0x1000).as_deref(), Some("a.exe"));
        assert_eq!(images.name(0x1FFF).as_deref(), Some("a.exe"));
        assert_eq!(images.name(0x2000), None);
        assert_eq!(images.name(0x3800).as_deref(), Some("b.dll"));
        assert_eq!(images.name(0xFFF), None);
        // The rundown names a module the load event already named.
        images.load(0x3000, 0x2000, r"\Device\HarddiskVolume3\Games\b.dll");
        assert_eq!(images.0.len(), 2);
        assert_eq!(images.name(0x4800).as_deref(), Some("b.dll"));
        images.unload(0x3000);
        assert_eq!(images.name(0x3800), None);
    }

    /// Needs an elevated test run; skips itself otherwise. A thread of this
    /// very process computes through a "frame": the samples must call it the
    /// program's own work, in the test's own module.
    #[test]
    fn a_busy_thread_of_this_process_is_found_in_its_own_module() {
        if !crate::hardening::is_elevated() {
            eprintln!("not elevated, skipping");
            return;
        }
        let _turn = crate::etw::kernel_turn();
        let pid = std::process::id();
        let tracer = EvidenceTracer::start(pid).expect("could not start the trace");
        // What is usual: two quiet seconds.
        std::thread::sleep(Duration::from_millis(2300));
        let start = QpcClock::ticks();
        let busy = std::thread::spawn(|| {
            let tid = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
            let until = Instant::now() + Duration::from_millis(60);
            let mut x = 0u64;
            while Instant::now() < until {
                for _ in 0..10_000 {
                    x = x.wrapping_mul(6364136223846793005).wrapping_add(1);
                }
            }
            std::hint::black_box(x);
            tid
        });
        let tid = busy.join().unwrap();
        let end = QpcClock::ticks();
        let ask = Ask {
            pid,
            start,
            end,
            typical_ms: 8.0,
            presenter: 0,
        };
        let give_up = Instant::now() + Duration::from_secs(6);
        let evidence = loop {
            match tracer.weigh(&ask) {
                Ok(e) => break e,
                Err(missing) => assert_eq!(missing, Missing::NotYet),
            }
            assert!(Instant::now() < give_up, "the trace delivered nothing");
            std::thread::sleep(Duration::from_millis(200));
        };
        eprintln!("{evidence:#?}");
        assert!(!evidence.unsampled);
        let thread = evidence
            .threads
            .iter()
            .find(|t| t.tid == tid)
            .unwrap_or_else(|| panic!("the busy thread is not among {:?}", evidence.threads));
        assert!(
            thread.ms >= 35.0 && thread.ms <= evidence.frame_ms + 5.0,
            "60 ms of work came to {} ms",
            thread.ms
        );
        let place = &thread.places[0];
        assert!(
            place.module.starts_with("anabolic_core") && !place.kernel,
            "it ran in {place:?}"
        );
        // The busy thread is named, unless a thread of another test, run
        // beside this one in the same process, was busier still through
        // those 60 ms.
        match evidence.cause() {
            Cause::Own { tid: found, .. } => {
                let busier = evidence
                    .threads
                    .iter()
                    .any(|t| t.tid == found && t.ms >= thread.ms);
                assert!(
                    found == tid || busier,
                    "thread {found} was named, the busy one is {tid}"
                );
            }
            other => panic!("{other:?}"),
        }
        // A frame from before the trace began is not weighed by guesswork.
        let before = Ask {
            start: tracer.began - 1000,
            ..ask
        };
        assert_eq!(tracer.weigh(&before).unwrap_err(), Missing::Gone);
    }
}
