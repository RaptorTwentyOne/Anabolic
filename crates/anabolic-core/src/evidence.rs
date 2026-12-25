// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! What a late frame was spent on. While a program's frames are recorded,
//! the kernel's sampled profile says which thread every busy processor was
//! running, a thousand times a second, and its DPC and interrupt events say
//! when a driver held a processor instead. Laid over one late frame, and
//! over the two seconds before it for what is usual, they tell the causes
//! apart: the program itself computed that much longer (and in whose code),
//! a driver took its processors, another program ran on them, Windows was
//! moving video memory, or nothing ran in its place and it waited.
//!
//! This file is the arithmetic, on plain samples; gathering them is the
//! platform's part.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

#[cfg(windows)]
#[path = "windows/evidence.rs"]
mod imp;
#[cfg(windows)]
pub use imp::*;

/// What is usual is measured over this long before the frame.
pub const USUAL_MS: f64 = 2000.0;
/// Too little of it and nothing is called usual.
const USUAL_LEAST_MS: f32 = 100.0;
/// Addresses from here up are the kernel's (64-bit Windows and Linux).
const KERNEL_SPACE: u64 = 0xFFFF_8000_0000_0000;

/// One sample of the profile: the thread a processor was running, and where
/// in its code.
#[derive(Clone, Copy, Debug)]
pub struct Sample {
    /// The trace's clock, ticks.
    pub at: i64,
    pub ip: u64,
    pub tid: u32,
    pub cpu: u16,
    /// The samples this one stands for.
    pub weight: u16,
}

/// A deferred call or an interrupt routine that held a processor.
#[derive(Clone, Copy, Debug)]
pub struct Held {
    pub start: i64,
    pub end: i64,
    /// The routine's address; the driver it lies in answers for it.
    pub routine: u64,
    pub cpu: u16,
}

/// The frame asked about.
#[derive(Clone, Copy, Debug)]
pub struct Ask {
    pub pid: u32,
    /// The present before it and its own, trace ticks.
    pub start: i64,
    pub end: i64,
    /// What a frame took just before it.
    pub typical_ms: f32,
    /// The thread that presents.
    pub presenter: u32,
}

/// What was gathered, and how to read it.
pub struct Gathered<'a> {
    pub samples: &'a [Sample],
    pub held: &'a [Held],
    /// What is kept reaches back to here.
    pub from: i64,
    pub ticks_per_ms: f64,
    /// The time one sample stands for.
    pub sample_ms: f32,
    /// Logical processors.
    pub cpus: u16,
}

/// Who the threads and the addresses belong to.
pub trait Names {
    /// The process a thread belongs to; None for one never seen.
    fn owner(&self, tid: u32) -> Option<u32>;
    fn program(&self, pid: u32) -> Option<Arc<str>>;
    /// The module of `pid` an address is in, the kernel's for a kernel
    /// address; None outside every module (code made at run time).
    fn module(&self, pid: u32, ip: u64) -> Option<Arc<str>>;
}

/// Time in one module.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Place {
    /// The file's name; empty for code outside every module.
    pub module: String,
    pub ms: f32,
    /// In the kernel, on the thread's behalf.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub kernel: bool,
}

/// One thread of the program inside the frame.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ThreadWork {
    pub tid: u32,
    /// It is the thread that presents.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub presents: bool,
    /// Processor time inside the frame, and in a usual frame.
    pub ms: f32,
    pub usual_ms: f32,
    /// Where, the most first.
    pub places: Vec<Place>,
}

/// Another program on the processors the program was using.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ProgramWork {
    pub name: String,
    pub pid: u32,
    /// On those processors inside the frame, and over as long usually.
    pub ms: f32,
    pub usual_ms: f32,
}

/// A driver's deferred calls and interrupts inside the frame.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DriverWork {
    /// The driver whose routine it was.
    pub driver: String,
    /// The driver whose code mostly ran inside it, when another: a
    /// framework's routine (Wdf01000.sys, ndis.sys) calls the real one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inside: Option<String>,
    /// On every processor, inside the frame and over as long usually.
    pub ms: f32,
    pub usual_ms: f32,
    /// The part of it that interrupted the program's own threads.
    pub on_program_ms: f32,
    /// The longest single one, microseconds.
    pub longest_us: f32,
}

/// What ran while one frame was late.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Evidence {
    pub frame_ms: f32,
    pub typical_ms: f32,
    /// Nothing was sampled around the frame: the rest says nothing.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unsampled: bool,
    /// Processor time of all the program's threads inside the frame, and in
    /// a usual frame.
    pub own_ms: f32,
    pub own_usual_ms: f32,
    /// Its threads, the one furthest over its usual first; three at most.
    pub threads: Vec<ThreadWork>,
    /// Other programs on its processors, furthest over their usual first.
    pub others: Vec<ProgramWork>,
    /// Drivers, the one that took the most from the program first.
    pub drivers: Vec<DriverWork>,
    /// Windows' own threads (the System process) over their usual, by
    /// module.
    pub system: Vec<Place>,
    /// Processors busy on average inside the frame.
    pub busy: f32,
    pub cpus: u16,
    /// Idle time, inside the frame, of the processors the program had been
    /// running on: with some to spare, no other program kept it from
    /// running.
    pub spare_ms: f32,
}

/// What kind of work a module does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Work {
    /// The program's own code and the libraries it brings.
    Program,
    /// The graphics driver and Direct3D, Vulkan or OpenGL: drawing calls,
    /// and compiling shaders.
    Graphics,
    /// The file system, the disks' drivers and the filters on them
    /// (antivirus).
    Files,
    /// Anything else in the kernel.
    Kernel,
}

/// Why a frame was late, as far as the samples tell.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Cause {
    /// Nothing was sampled.
    Unknown,
    /// One of the program's own threads computed that much longer.
    Own {
        tid: u32,
        presents: bool,
        /// Where most of it was.
        module: String,
        work: Work,
        /// Over its usual frame.
        ms: f32,
    },
    /// A driver's deferred calls or interrupts held its processors.
    Driver {
        driver: String,
        inside: Option<String>,
        ms: f32,
    },
    /// Another program ran on its processors.
    Pushed { program: String, ms: f32 },
    /// Windows moved video memory: the card's own was short.
    VideoMemory { ms: f32 },
    /// Nothing ran in its place: it waited.
    Waited { on: Wait },
}

/// What a program that waited may have waited on: what else was measured
/// at that moment, which the samples cannot see.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Wait {
    /// Nothing stood out: the disk, the network, the graphics card, or a
    /// pause of its own.
    Unknown,
    /// Part of its video memory was in system memory, the card's own being
    /// full: bytes.
    VideoMemory(u64),
    /// The graphics card was at its limit: percent busy.
    Graphics(f32),
    /// It was reading from or writing to a disk: bytes a second.
    Disk(f64),
}

/// What else was measured in the second a frame was late.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Moment {
    /// The busiest graphics card, percent.
    pub gpu: f32,
    /// The program's own disk traffic, bytes a second.
    pub disk: f64,
    /// Its video memory kept in system memory, bytes.
    pub spilled: u64,
}

/// Video memory in system memory counts from here: drivers keep a little
/// there at all times.
const SPILLED: u64 = 64 << 20;
const GPU_AT_ITS_LIMIT: f32 = 97.0;
const DISK_BUSY: f64 = 8.0 * 1024.0 * 1024.0;

/// The graphics drivers' parts inside a program, and the runtimes.
const GRAPHICS_USER: [&str; 22] = [
    "nvwgf2um",
    "nvoglv",
    "nvldumd",
    "nvgpucomp",
    "nvppex",
    "atidxx",
    "atio6axx",
    "amdxc",
    "amdxx",
    "amdvlk",
    "igd10",
    "igd12",
    "igc64",
    "igxelp",
    "igvk",
    "d3d",
    "dxgi",
    "dxcompiler",
    "dxil",
    "vulkan-1",
    "opengl32",
    "dxvk",
];
const GRAPHICS_KERNEL: [&str; 8] = [
    "dxgkrnl", "dxgmms", "nvlddmkm", "amdkmdag", "atikmdag", "atikmpag", "igdkmd", "watchdog",
];
const FILES_KERNEL: [&str; 20] = [
    "ntfs", "fltmgr", "fastfat", "exfat", "refs", "storport", "stornvme", "storahci", "disk.sys",
    "classpnp", "partmgr", "volmgr", "volsnap", "fvevol", "wof.sys", "wcifs", "cldflt", "wdfilter",
    "iastor", "bindflt",
];

fn starts_any(name: &str, heads: &[&str]) -> bool {
    heads.iter().any(|h| name.starts_with(h))
}

/// The kind of work done in a module, by its file's name.
pub fn work_of(module: &str, kernel: bool) -> Work {
    let name = module.to_ascii_lowercase();
    if kernel {
        if starts_any(&name, &GRAPHICS_KERNEL) {
            Work::Graphics
        } else if starts_any(&name, &FILES_KERNEL) {
            Work::Files
        } else {
            Work::Kernel
        }
    } else if starts_any(&name, &GRAPHICS_USER) {
        Work::Graphics
    } else {
        Work::Program
    }
}

/// Windows' video memory manager and the graphics kernel.
fn moves_video_memory(module: &str) -> bool {
    let name = module.to_ascii_lowercase();
    name.starts_with("dxgmms") || name.starts_with("dxgkrnl")
}

#[derive(Clone, Copy, Default)]
struct Two {
    /// Inside the frame, ms.
    now: f32,
    /// Before it, ms.
    usual: f32,
}

impl Two {
    fn add(&mut self, inside: bool, ms: f32) {
        if inside {
            self.now += ms;
        } else {
            self.usual += ms;
        }
    }
}

/// Lays the samples over the frame.
pub fn weigh(ask: &Ask, got: &Gathered, names: &dyn Names) -> Evidence {
    let ms = |ticks: i64| (ticks.max(0) as f64 / got.ticks_per_ms) as f32;
    let frame_ms = ms(ask.end - ask.start);
    let usual_from = (ask.start - (USUAL_MS * got.ticks_per_ms) as i64).max(got.from);
    let usual_len = ms(ask.start - usual_from);
    // What a stretch before the frame comes to over one frame, or over as
    // long as the late one took.
    let known = usual_len >= USUAL_LEAST_MS;
    let per = |usual: f32, over: f32| {
        if known { usual / usual_len * over } else { 0.0 }
    };

    // Each processor's held stretches in order of their start.
    let mut held: HashMap<u16, Vec<&Held>> = HashMap::new();
    for h in got
        .held
        .iter()
        .filter(|h| h.end >= usual_from && h.start <= ask.end && h.end >= h.start)
    {
        held.entry(h.cpu).or_default().push(h);
    }
    for list in held.values_mut() {
        list.sort_by_key(|h| h.start);
    }
    let holder = |cpu: u16, at: i64| -> Option<&Held> {
        let list = held.get(&cpu)?;
        let upto = list.partition_point(|h| h.start <= at);
        // An interrupt inside a deferred call ends before it does: the one
        // that started last is not always the one still running.
        list[..upto]
            .iter()
            .rev()
            .take(8)
            .find(|h| h.end >= at)
            .copied()
    };

    let mut threads: HashMap<u32, Two> = HashMap::new();
    let mut places: HashMap<(u32, Option<Arc<str>>, bool), f32> = HashMap::new();
    // The processors the program's threads ran on, and how busy each
    // processor was inside the frame.
    let mut used: HashSet<u16> = HashSet::new();
    let mut busy_on: HashMap<u16, f32> = HashMap::new();
    let mut others: HashMap<(u32, u16), Two> = HashMap::new();
    let mut system: HashMap<Option<Arc<str>>, Two> = HashMap::new();
    let mut interrupted: HashMap<u64, f32> = HashMap::new();
    let mut within: HashMap<(u64, Option<Arc<str>>), f32> = HashMap::new();
    let mut busy = 0.0f32;
    let mut sampled = false;
    for s in got
        .samples
        .iter()
        .filter(|s| s.at >= usual_from && s.at <= ask.end)
    {
        sampled = true;
        let inside = s.at >= ask.start;
        let weight = f32::from(s.weight.max(1)) * got.sample_ms;
        let owner = names.owner(s.tid);
        if let Some(h) = holder(s.cpu, s.at) {
            // The thread a deferred call or an interrupt runs on is the one
            // it interrupted.
            if inside {
                busy += weight;
                *busy_on.entry(s.cpu).or_default() += weight;
                if owner == Some(ask.pid) {
                    *interrupted.entry(h.routine).or_default() += weight;
                }
                *within
                    .entry((h.routine, names.module(0, s.ip)))
                    .or_default() += weight;
            }
            continue;
        }
        match owner {
            // The idle threads, and threads never seen.
            None | Some(0) => {}
            Some(pid) if pid == ask.pid => {
                threads.entry(s.tid).or_default().add(inside, weight);
                used.insert(s.cpu);
                if inside {
                    busy += weight;
                    *busy_on.entry(s.cpu).or_default() += weight;
                    let kernel = s.ip >= KERNEL_SPACE;
                    *places
                        .entry((s.tid, names.module(pid, s.ip), kernel))
                        .or_default() += weight;
                }
            }
            Some(pid) => {
                if inside {
                    busy += weight;
                    *busy_on.entry(s.cpu).or_default() += weight;
                }
                others.entry((pid, s.cpu)).or_default().add(inside, weight);
                // Windows' own threads, which all belong to the System
                // process: by the module they are in as well.
                if pid == 4 {
                    system
                        .entry(names.module(0, s.ip))
                        .or_default()
                        .add(inside, weight);
                }
            }
        }
    }

    let text = |name: &Option<Arc<str>>| name.as_deref().unwrap_or("").to_string();
    let mut own_ms = 0.0;
    let mut own_usual_ms = 0.0;
    let mut thread_work: Vec<ThreadWork> = threads
        .iter()
        .map(|(&tid, two)| {
            let usual_ms = per(two.usual, ask.typical_ms);
            own_ms += two.now;
            own_usual_ms += usual_ms;
            ThreadWork {
                tid,
                presents: tid == ask.presenter,
                ms: two.now,
                usual_ms,
                places: Vec::new(),
            }
        })
        .filter(|t| t.ms >= 0.5)
        .collect();
    thread_work.sort_by(|a, b| {
        (b.ms - b.usual_ms)
            .total_cmp(&(a.ms - a.usual_ms))
            .then(a.tid.cmp(&b.tid))
    });
    thread_work.truncate(3);
    for t in &mut thread_work {
        let mut found: Vec<Place> = places
            .iter()
            .filter(|((tid, _, _), _)| *tid == t.tid)
            .map(|((_, module, kernel), &ms)| Place {
                module: text(module),
                ms,
                kernel: *kernel,
            })
            .collect();
        found.sort_by(|a, b| b.ms.total_cmp(&a.ms).then(a.module.cmp(&b.module)));
        found.truncate(3);
        t.places = found;
    }

    // Other programs count where the program itself had been running, and
    // only as far as those processors were taken: with one of them idle, a
    // thread of the program that wanted to run could.
    let spare_ms: f32 = used
        .iter()
        .map(|cpu| (frame_ms - busy_on.get(cpu).copied().unwrap_or(0.0)).max(0.0))
        .sum();
    let mut by_program: HashMap<u32, Two> = HashMap::new();
    for (&(pid, cpu), two) in &others {
        if used.contains(&cpu) {
            let sum = by_program.entry(pid).or_default();
            sum.now += two.now;
            sum.usual += two.usual;
        }
    }
    let mut other_work: Vec<ProgramWork> = by_program
        .iter()
        .map(|(&pid, two)| ProgramWork {
            name: names
                .program(pid)
                .map_or_else(|| format!("process {pid}"), |n| n.to_string()),
            pid,
            ms: two.now,
            usual_ms: per(two.usual, frame_ms),
        })
        .filter(|p| p.ms - p.usual_ms >= 0.5)
        .collect();
    other_work.sort_by(|a, b| {
        (b.ms - b.usual_ms)
            .total_cmp(&(a.ms - a.usual_ms))
            .then(a.pid.cmp(&b.pid))
    });
    other_work.truncate(3);

    let mut system_work: Vec<Place> = system
        .iter()
        .map(|(module, two)| Place {
            module: text(module),
            ms: two.now - per(two.usual, frame_ms),
            kernel: true,
        })
        .filter(|p| p.ms >= 1.0)
        .collect();
    system_work.sort_by(|a, b| b.ms.total_cmp(&a.ms).then(a.module.cmp(&b.module)));
    system_work.truncate(2);

    // Drivers by the events' own times, which are exact; the samples only
    // say whom they interrupted and whose code ran inside them.
    #[derive(Default)]
    struct Driver {
        time: Two,
        longest: f32,
        on_program: f32,
        within: HashMap<Option<Arc<str>>, f32>,
    }
    let mut drivers: HashMap<Option<Arc<str>>, Driver> = HashMap::new();
    let mut driver_of: HashMap<u64, Option<Arc<str>>> = HashMap::new();
    for h in held.values().flatten() {
        let name = driver_of
            .entry(h.routine)
            .or_insert_with(|| names.module(0, h.routine))
            .clone();
        let d = drivers.entry(name).or_default();
        let now = ms(h.end.min(ask.end) - h.start.max(ask.start));
        let usual = ms(h.end.min(ask.start) - h.start.max(usual_from));
        if h.end >= ask.start && h.start <= ask.end {
            d.time.now += now;
            d.longest = d.longest.max(ms(h.end - h.start));
        }
        if h.start < ask.start {
            d.time.usual += usual;
        }
    }
    for (routine, ms) in &interrupted {
        if let Some(name) = driver_of.get(routine)
            && let Some(d) = drivers.get_mut(name)
        {
            d.on_program += ms;
        }
    }
    for ((routine, module), ms) in &within {
        if let Some(name) = driver_of.get(routine)
            && let Some(d) = drivers.get_mut(name)
        {
            *d.within.entry(module.clone()).or_default() += ms;
        }
    }
    let mut driver_work: Vec<DriverWork> = drivers
        .iter()
        .filter(|(_, d)| d.time.now >= 0.2)
        .map(|(name, d)| {
            // Whose code ran inside: another driver's, when most of the
            // samples lie there.
            let all: f32 = d.within.values().sum();
            let inside = d
                .within
                .iter()
                .max_by(|a, b| a.1.total_cmp(b.1))
                .filter(|(module, ms)| *module != name && module.is_some() && **ms * 2.0 > all)
                .map(|(module, _)| text(module));
            DriverWork {
                driver: text(name),
                inside,
                ms: d.time.now,
                usual_ms: per(d.time.usual, frame_ms),
                // Counted in samples, so a little over the events' own time at times.
                on_program_ms: d.on_program.min(d.time.now),
                longest_us: d.longest * 1000.0,
            }
        })
        .collect();
    driver_work.sort_by(|a, b| {
        b.on_program_ms
            .total_cmp(&a.on_program_ms)
            .then((b.ms - b.usual_ms).total_cmp(&(a.ms - a.usual_ms)))
            .then(a.driver.cmp(&b.driver))
    });
    driver_work.truncate(3);

    Evidence {
        frame_ms,
        typical_ms: ask.typical_ms,
        unsampled: !sampled,
        own_ms,
        own_usual_ms,
        threads: thread_work,
        others: other_work,
        drivers: driver_work,
        system: system_work,
        busy: if frame_ms > 0.0 { busy / frame_ms } else { 0.0 },
        cpus: got.cpus,
        spare_ms,
    }
}

impl Evidence {
    /// The cause the numbers point to, with nothing else known of the
    /// moment.
    pub fn cause(&self) -> Cause {
        self.cause_at(&Moment::default())
    }

    /// The cause the numbers point to. A cause has to account for a good
    /// part of the time the frame was late by; the largest one wins. For a
    /// frame that was waited through, `moment` may say on what.
    pub fn cause_at(&self, moment: &Moment) -> Cause {
        if self.unsampled {
            return Cause::Unknown;
        }
        let late = (self.frame_ms - self.typical_ms).max(1.0);
        let enough = late * 0.4;

        // A driver: what it took from the program's own threads, or, when
        // it interrupted none of them, a long one on top of what drivers
        // usually take (the thread may have been waiting for that
        // processor).
        let on_program: f32 = self.drivers.iter().map(|d| d.on_program_ms).sum();
        let driver = self.drivers.first().map(|d| {
            let over = d.ms - d.usual_ms;
            let score = if on_program >= enough {
                on_program
            } else if d.longest_us >= 1000.0 && over >= late * 0.5 {
                over
            } else {
                0.0
            };
            (score, d)
        });

        let thread = self.threads.first().map(|t| (t.ms - t.usual_ms, t));
        let own_over = self.own_ms - self.own_usual_ms;
        let own = thread.map(|(over, t)| {
            // One thread that worked through it, or many that together did
            // most of a processor's worth more.
            let score = if over >= enough {
                over
            } else if own_over >= late * 0.8 {
                own_over
            } else {
                0.0
            };
            (score, t)
        });

        // Another program only when the program itself got to do no more
        // than usual (both busy is the program's own work), and its
        // processors had no time to spare: a thread that wants to run takes
        // an idle processor.
        let pushed = self
            .others
            .first()
            .map(|p| (p.ms - p.usual_ms, p))
            .filter(|_| own_over < late * 0.25 && self.spare_ms < self.frame_ms * 0.5);

        let video: f32 = self
            .system
            .iter()
            .filter(|p| moves_video_memory(&p.module))
            .map(|p| p.ms)
            .sum();

        let scores = [
            driver.map_or(0.0, |(s, _)| s),
            own.map_or(0.0, |(s, _)| s),
            pushed.map_or(0.0, |(s, _)| s),
            if video >= late * 0.25 && video >= 2.0 {
                video.max(enough)
            } else {
                0.0
            },
        ];
        let (best, score) = scores
            .iter()
            .copied()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .unwrap_or((0, 0.0));
        if score < enough {
            let on = if moment.spilled >= SPILLED {
                Wait::VideoMemory(moment.spilled)
            } else if moment.gpu >= GPU_AT_ITS_LIMIT {
                Wait::Graphics(moment.gpu)
            } else if moment.disk >= DISK_BUSY {
                Wait::Disk(moment.disk)
            } else {
                Wait::Unknown
            };
            return Cause::Waited { on };
        }
        match best {
            0 => {
                let (_, d) = driver.expect("scored");
                Cause::Driver {
                    driver: d.driver.clone(),
                    inside: d.inside.clone(),
                    ms: on_program.max(d.ms - d.usual_ms),
                }
            }
            1 => {
                let (_, t) = own.expect("scored");
                let place = t.places.first();
                let module = place.map(|p| p.module.clone()).unwrap_or_default();
                Cause::Own {
                    tid: t.tid,
                    presents: t.presents,
                    work: work_of(&module, place.is_some_and(|p| p.kernel)),
                    module,
                    ms: score,
                }
            }
            2 => {
                let (over, p) = pushed.expect("scored");
                Cause::Pushed {
                    program: p.name.clone(),
                    ms: over,
                }
            }
            _ => Cause::VideoMemory { ms: video },
        }
    }
}

impl Cause {
    /// A few words for a column, and to count causes of one kind by: every
    /// stutter with the same words had the same cause.
    pub fn title(&self) -> String {
        match self {
            Cause::Unknown => "Not sampled".into(),
            Cause::Own {
                module,
                work,
                presents,
                ..
            } => match work {
                // Which thread it was tells two jobs of one program apart;
                // the thread's number would split one job done by a pool.
                Work::Program => {
                    let thread = if *presents {
                        "its render thread"
                    } else {
                        "another thread"
                    };
                    if module.is_empty() {
                        format!("Its own work on {thread}")
                    } else {
                        format!("Its own work on {thread} ({module})")
                    }
                }
                Work::Graphics => format!("Graphics driver work ({module})"),
                Work::Files => format!("Reading files ({module})"),
                Work::Kernel => format!("In Windows on its behalf ({module})"),
            },
            Cause::Driver { driver, inside, .. } => match inside {
                Some(inside) => format!("Driver {inside} (through {driver})"),
                None => format!("Driver {driver}"),
            },
            Cause::Pushed { program, .. } => format!("{program} on its processors"),
            Cause::VideoMemory { .. } => "Video memory being moved".into(),
            Cause::Waited { on } => match on {
                Wait::Unknown => "Waiting, not computing".into(),
                Wait::VideoMemory(_) => "Waiting, video memory full".into(),
                Wait::Graphics(_) => "Waiting, graphics card at its limit".into(),
                Wait::Disk(_) => "Waiting, disk busy".into(),
            },
        }
    }

    /// A sentence saying what happened, with its numbers.
    pub fn sentence(&self) -> String {
        let ms = |v: f32| {
            if v >= 10.0 {
                format!("{v:.0} ms")
            } else {
                format!("{v:.1} ms")
            }
        };
        match self {
            Cause::Unknown => "Nothing was sampled around this frame.".into(),
            Cause::Own {
                tid,
                presents,
                module,
                work,
                ms: over,
            } => {
                let thread = if *presents {
                    format!("its render thread ({tid})")
                } else {
                    format!("its thread {tid}")
                };
                let place = if module.is_empty() {
                    "code it made at run time".to_string()
                } else {
                    module.clone()
                };
                match work {
                    Work::Program => format!(
                        "The program's own work: {thread} computed {} longer than in a usual \
                         frame, in {place}.",
                        ms(*over)
                    ),
                    Work::Graphics => format!(
                        "Graphics driver work: {thread} spent {} more than usual in {place} \
                         (drawing calls, or shaders being compiled).",
                        ms(*over)
                    ),
                    Work::Files => format!(
                        "Reading files: {thread} spent {} more than usual in {place} (the file \
                         system, a disk's driver, or a filter such as antivirus).",
                        ms(*over)
                    ),
                    Work::Kernel => format!(
                        "In Windows on its behalf: {thread} spent {} more than usual in {place}.",
                        ms(*over)
                    ),
                }
            }
            Cause::Driver {
                driver,
                inside,
                ms: took,
            } => match inside {
                Some(inside) => format!(
                    "A driver held its processors: {} in deferred calls and interrupts of \
                     {driver}, most of it in {inside}.",
                    ms(*took)
                ),
                None => format!(
                    "A driver held its processors: {} in deferred calls and interrupts of \
                     {driver}.",
                    ms(*took)
                ),
            },
            Cause::Pushed { program, ms: took } => format!(
                "{program} ran {} more than usual on the processors the program was using.",
                ms(*took)
            ),
            Cause::VideoMemory { ms: took } => format!(
                "Windows moved video memory for {}: the card's own memory was short.",
                ms(*took)
            ),
            Cause::Waited { on } => {
                let waited = "It waited: its threads did no more than in a usual frame and \
                              nothing took their processors";
                match on {
                    Wait::Unknown => format!(
                        "{waited} (the disk, the network, the graphics card, or a pause of \
                         its own)."
                    ),
                    Wait::VideoMemory(bytes) => format!(
                        "{waited}. {} MB of its video memory was in system memory, the card's \
                         own being full: what is read from there crosses to the card many \
                         times slower.",
                        bytes >> 20
                    ),
                    Wait::Graphics(pct) => {
                        format!("{waited}. The graphics card was {pct:.0} % busy.")
                    }
                    Wait::Disk(rate) => format!(
                        "{waited}. It was moving {:.0} MB a second to or from a disk.",
                        rate / (1024.0 * 1024.0)
                    ),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Threads 100.. belong to the game (pid 7), 200.. to another program
    /// (pid 9), 300.. to the System process, 0 is idle. Addresses name
    /// their module by their upper bits.
    struct Fake;

    const GAME: u64 = 0x1_0000;
    const DRIVER_DLL: u64 = 0x2_0000;
    const KERNEL: u64 = KERNEL_SPACE;
    const NDIS: u64 = KERNEL_SPACE + 0x10_0000;
    const WIFI: u64 = KERNEL_SPACE + 0x20_0000;
    const VIDMM: u64 = KERNEL_SPACE + 0x30_0000;
    const NTFS: u64 = KERNEL_SPACE + 0x40_0000;

    impl Names for Fake {
        fn owner(&self, tid: u32) -> Option<u32> {
            match tid {
                0 => Some(0),
                100..200 => Some(7),
                200..300 => Some(9),
                300..400 => Some(4),
                _ => None,
            }
        }

        fn program(&self, pid: u32) -> Option<Arc<str>> {
            match pid {
                7 => Some("game.exe".into()),
                9 => Some("scanner.exe".into()),
                4 => Some("System".into()),
                _ => None,
            }
        }

        fn module(&self, pid: u32, ip: u64) -> Option<Arc<str>> {
            let name = match ip & !0xFFFF {
                KERNEL => "ntoskrnl.exe",
                NDIS => "ndis.sys",
                WIFI => "rtwlane.sys",
                VIDMM => "dxgmms2.sys",
                NTFS => "Ntfs.sys",
                GAME if pid == 7 => "game.exe",
                DRIVER_DLL if pid == 7 => "nvwgf2umx.dll",
                _ => return None,
            };
            Some(name.into())
        }
    }

    /// A tick is a microsecond here.
    const MS: i64 = 1000;

    /// One sample a millisecond of `tid` on `cpu` over [from, to) ms.
    fn run(samples: &mut Vec<Sample>, tid: u32, cpu: u16, ip: u64, from: i64, to: i64) {
        for at in from..to {
            samples.push(Sample {
                at: at * MS + 500,
                ip,
                tid,
                cpu,
                weight: 1,
            });
        }
    }

    /// The game at 100 fps over two seconds: its presenting thread works
    /// 6 ms of every 10 on processor 2.
    fn usual(samples: &mut Vec<Sample>) {
        for frame in 0..200 {
            run(samples, 100, 2, GAME, frame * 10, frame * 10 + 6);
        }
    }

    /// The frame from 2000 to 2040 ms, after two usual seconds.
    fn ask() -> Ask {
        Ask {
            pid: 7,
            start: 2000 * MS,
            end: 2040 * MS,
            typical_ms: 10.0,
            presenter: 100,
        }
    }

    fn weighed(samples: &[Sample], held: &[Held]) -> Evidence {
        weigh(
            &ask(),
            &Gathered {
                samples,
                held,
                from: 0,
                ticks_per_ms: MS as f64,
                sample_ms: 1.0,
                cpus: 8,
            },
            &Fake,
        )
    }

    #[test]
    fn a_thread_that_computed_through_the_frame_is_the_programs_own_work() {
        let mut samples = Vec::new();
        usual(&mut samples);
        // The presenting thread does its usual part; a worker that usually
        // does nothing computes for 34 ms.
        run(&mut samples, 100, 2, GAME, 2000, 2006);
        run(&mut samples, 101, 3, GAME, 2003, 2037);
        let e = weighed(&samples, &[]);
        assert_eq!(e.threads[0].tid, 101);
        assert!((e.threads[0].ms - 34.0).abs() < 0.01, "{:?}", e.threads[0]);
        assert!(e.threads[0].usual_ms < 0.01);
        assert!(
            (e.own_usual_ms - 6.0).abs() < 0.1,
            "a usual frame's work: {}",
            e.own_usual_ms
        );
        match e.cause() {
            Cause::Own {
                tid,
                presents,
                module,
                work,
                ms,
            } => {
                assert_eq!((tid, presents, work), (101, false, Work::Program));
                assert_eq!(module, "game.exe");
                assert!((ms - 34.0).abs() < 0.1);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_thread_that_is_always_busy_is_measured_by_the_frame_and_not_by_the_clock() {
        // Busy all the time before, and all through a frame four times as
        // long: its rate did not change, the work of one frame did.
        let mut samples = Vec::new();
        run(&mut samples, 100, 2, GAME, 0, 2000);
        run(&mut samples, 100, 2, DRIVER_DLL, 2000, 2040);
        let e = weighed(&samples, &[]);
        assert!((e.threads[0].usual_ms - 10.0).abs() < 0.1);
        match e.cause() {
            Cause::Own {
                work, module, ms, ..
            } => {
                assert_eq!(work, Work::Graphics);
                assert_eq!(module, "nvwgf2umx.dll");
                assert!((ms - 30.0).abs() < 0.2, "{ms}");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_driver_that_interrupts_the_programs_thread_is_named_with_the_one_inside_it() {
        let mut samples = Vec::new();
        usual(&mut samples);
        // The presenting thread is on processor 2 when ndis.sys's deferred
        // call takes it for 20 ms; the code running inside is the Wi-Fi
        // driver's.
        run(&mut samples, 100, 2, GAME, 2000, 2004);
        run(&mut samples, 100, 2, WIFI, 2004, 2024);
        run(&mut samples, 100, 2, GAME, 2024, 2026);
        let held = [Held {
            start: 2004 * MS,
            end: 2024 * MS,
            routine: NDIS + 0x40,
            cpu: 2,
        }];
        let e = weighed(&samples, &held);
        let d = &e.drivers[0];
        assert_eq!(d.driver, "ndis.sys");
        assert_eq!(d.inside.as_deref(), Some("rtwlane.sys"));
        assert!((d.ms - 20.0).abs() < 0.01 && (d.on_program_ms - 20.0).abs() < 0.01);
        assert!((d.longest_us - 20_000.0).abs() < 1.0);
        // What ran inside the deferred call is not the thread's own work.
        assert!((e.own_ms - 6.0).abs() < 0.01, "{}", e.own_ms);
        assert_eq!(
            e.cause(),
            Cause::Driver {
                driver: "ndis.sys".into(),
                inside: Some("rtwlane.sys".into()),
                ms: 20.0
            }
        );
    }

    #[test]
    fn an_interrupt_inside_a_deferred_call_does_not_end_it() {
        let mut samples = Vec::new();
        usual(&mut samples);
        run(&mut samples, 100, 2, NDIS, 2004, 2024);
        let held = [
            Held {
                start: 2004 * MS,
                end: 2024 * MS,
                routine: NDIS,
                cpu: 2,
            },
            // A short interrupt of another driver in the middle of it.
            Held {
                start: 2010 * MS,
                end: 2010 * MS + 100,
                routine: WIFI,
                cpu: 2,
            },
        ];
        let e = weighed(&samples, &held);
        let ndis = e.drivers.iter().find(|d| d.driver == "ndis.sys").unwrap();
        assert!((ndis.on_program_ms - 20.0).abs() < 0.01, "{ndis:?}");
        assert_eq!(e.own_ms, 0.0);
    }

    #[test]
    fn another_program_counts_only_on_the_processors_the_program_was_using() {
        let mut samples = Vec::new();
        usual(&mut samples);
        // The game gets its usual 6 ms; the scanner takes processor 2 for
        // 30 ms, and runs on processor 5 (never the game's) all along.
        run(&mut samples, 100, 2, GAME, 2000, 2003);
        run(&mut samples, 200, 2, GAME, 2003, 2033);
        run(&mut samples, 100, 2, GAME, 2033, 2036);
        run(&mut samples, 201, 5, GAME, 0, 2040);
        let e = weighed(&samples, &[]);
        assert_eq!(e.others.len(), 1, "{:?}", e.others);
        assert_eq!(e.others[0].name, "scanner.exe");
        assert!((e.others[0].ms - 30.0).abs() < 0.01);
        assert!((e.spare_ms - 4.0).abs() < 0.01, "{}", e.spare_ms);
        assert_eq!(
            e.cause(),
            Cause::Pushed {
                program: "scanner.exe".into(),
                ms: 30.0
            }
        );
    }

    #[test]
    fn another_program_takes_nothing_while_a_processor_of_the_program_is_idle() {
        let mut samples = Vec::new();
        usual(&mut samples);
        // A second thread of the game uses processor 3 now and then; it is
        // idle through the frame, so the game could have run there.
        run(&mut samples, 101, 3, GAME, 1500, 1510);
        run(&mut samples, 100, 2, GAME, 2000, 2003);
        run(&mut samples, 200, 2, GAME, 2003, 2033);
        run(&mut samples, 100, 2, GAME, 2033, 2036);
        let e = weighed(&samples, &[]);
        assert!((e.spare_ms - 44.0).abs() < 0.01, "{}", e.spare_ms);
        assert_eq!(e.cause(), Cause::Waited { on: Wait::Unknown });
    }

    #[test]
    fn a_frame_with_nothing_in_its_place_was_waited_through() {
        let mut samples = Vec::new();
        usual(&mut samples);
        run(&mut samples, 100, 2, GAME, 2000, 2006);
        let e = weighed(&samples, &[]);
        assert!(!e.unsampled);
        assert_eq!(e.cause(), Cause::Waited { on: Wait::Unknown });
        // What else was measured then says what it may have waited on:
        // video memory before the card, the card before the disk.
        let mut moment = Moment {
            gpu: 99.0,
            disk: 50e6,
            spilled: 0,
        };
        assert_eq!(
            e.cause_at(&moment),
            Cause::Waited {
                on: Wait::Graphics(99.0)
            }
        );
        moment.gpu = 60.0;
        assert_eq!(
            e.cause_at(&moment),
            Cause::Waited {
                on: Wait::Disk(50e6)
            }
        );
        moment.spilled = 900 << 20;
        assert_eq!(
            e.cause_at(&moment),
            Cause::Waited {
                on: Wait::VideoMemory(900 << 20)
            }
        );
        // Without a sample anywhere there is nothing to say.
        let none = weighed(&[], &[]);
        assert!(none.unsampled);
        assert_eq!(none.cause(), Cause::Unknown);
    }

    #[test]
    fn windows_moving_video_memory_shows_in_the_system_process() {
        let mut samples = Vec::new();
        usual(&mut samples);
        run(&mut samples, 100, 2, GAME, 2000, 2006);
        // A kernel thread in the video memory manager, busy only now.
        run(&mut samples, 300, 6, VIDMM, 2002, 2030);
        // Another that is always busy in the kernel: usual, not counted.
        run(&mut samples, 301, 7, KERNEL, 0, 2040);
        let e = weighed(&samples, &[]);
        assert_eq!(e.system.len(), 1, "{:?}", e.system);
        assert_eq!(e.system[0].module, "dxgmms2.sys");
        assert_eq!(e.cause(), Cause::VideoMemory { ms: 28.0 });
    }

    #[test]
    fn time_in_the_file_system_on_its_own_thread_is_reading_files() {
        let mut samples = Vec::new();
        usual(&mut samples);
        run(&mut samples, 100, 2, GAME, 2000, 2006);
        run(&mut samples, 100, 2, NTFS, 2006, 2036);
        match weighed(&samples, &[]).cause() {
            Cause::Own {
                work,
                module,
                presents,
                ..
            } => {
                assert_eq!((work, presents), (Work::Files, true));
                assert_eq!(module, "Ntfs.sys");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn nothing_is_called_usual_when_too_little_came_before() {
        let mut samples = Vec::new();
        run(&mut samples, 100, 2, GAME, 1960, 2040);
        let e = weigh(
            &ask(),
            &Gathered {
                samples: &samples,
                held: &[],
                // The trace began 40 ms before the frame.
                from: 1960 * MS,
                ticks_per_ms: MS as f64,
                sample_ms: 1.0,
                cpus: 8,
            },
            &Fake,
        );
        assert_eq!(e.threads[0].usual_ms, 0.0);
        assert!((e.threads[0].ms - 40.0).abs() < 0.01);
    }

    #[test]
    fn modules_are_sorted_into_kinds_of_work_by_name() {
        assert_eq!(work_of("nvwgf2umx.dll", false), Work::Graphics);
        assert_eq!(work_of("D3D12Core.dll", false), Work::Graphics);
        assert_eq!(work_of("Game-Win64-Shipping.exe", false), Work::Program);
        assert_eq!(work_of("WdFilter.sys", true), Work::Files);
        assert_eq!(work_of("dxgmms2.sys", true), Work::Graphics);
        assert_eq!(work_of("ntoskrnl.exe", true), Work::Kernel);
        // A program's library named like a kernel driver is still its own.
        assert_eq!(work_of("ntfs.dll", false), Work::Program);
    }
}
