// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! Game sessions: one program's frames from when recording began to when it
//! ended, added up as they come and kept as a file a session, so that "it
//! stuttered tonight" can be looked at afterwards and set against the
//! sessions before.
//!
//! A session holds its pace (every frame counted by length, so the 1 % and
//! 0.1 % lows are the whole session's), a timeline, each stutter with what
//! it was spent on (see [`crate::evidence`]), what the machine was doing
//! meanwhile, and the machine itself: the graphics driver's version and
//! Windows' build are what differ between a good session and a bad one.

use std::collections::{HashMap, VecDeque};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::audio::DropoutKind;
use crate::evidence::{Cause, Evidence, Moment};
use crate::frames::FrameStats;
use crate::{ProcKey, ProcState, ProcessInfo, SystemStats};

/// The format of a session's file.
pub const VERSION: u32 = 1;
/// Frames are counted in buckets a sixteenth of an octave wide, from a
/// quarter of a millisecond to two seconds: a percentile read from them is
/// within 2 % of the frame's time.
const PER_OCTAVE: usize = 16;
const SHORTEST_MS: f32 = 0.25;
const BUCKETS: usize = 13 * PER_OCTAVE;
/// Longer than this is a pause (a loading screen, the game left alone), not
/// a frame: left out of the pace.
pub const PAUSE_MS: f32 = 2000.0;
/// Stutters kept with what they were spent on; the rest are counted.
pub const MAX_STUTTERS: usize = 600;
/// Sound dropouts whose times are kept, to set them against the stutters.
const MAX_DROPOUTS: usize = 2000;
/// A dropout this close to a stutter came with it, seconds.
const WITH_A_STUTTER: f32 = 0.5;
/// Points of a stored timeline at most; a longer session gets longer
/// slices.
const MAX_SLICES: usize = 720;
const SLICE_SECS: [u32; 9] = [1, 2, 5, 10, 20, 30, 60, 120, 300];
/// A recording ends by itself after this long: one left on by mistake.
pub const LONGEST_SECS: usize = 86_400;
/// Sessions kept; the oldest go.
pub const KEPT: usize = 100;
/// A session this short, or with this few frames, is not worth a file;
/// one that was asked for may be shorter.
pub const WORTH_SECS: f32 = 20.0;
pub const WORTH_ASKED_SECS: f32 = 3.0;
pub const WORTH_FRAMES: u64 = 100;
/// A stutter is asked about this many refreshes before it goes unweighed.
#[cfg(windows)]
const ASKED_AT_MOST: u32 = 6;
/// Weighed stutters remembered for the list of the latest ones.
const WEIGHED: usize = 256;

/// How a recording came to start.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Started {
    /// Someone asked for it.
    #[default]
    Asked,
    /// A game came to the front.
    Game,
}

/// The window the program drew in.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Window {
    pub monitor: String,
    pub refresh_hz: u32,
    pub width: u32,
    pub height: u32,
    pub fullscreen: bool,
}

/// What two sessions are compared by, besides their numbers.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Machine {
    pub os: String,
    pub cpu: String,
    pub gpu: String,
    pub gpu_driver: String,
    /// Installed memory, bytes.
    pub memory: u64,
}

/// The session in slices of `secs` seconds.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Timeline {
    pub secs: u32,
    /// Frames a second, on average over the slice.
    pub fps: Vec<f32>,
    /// The longest frame in it, ms.
    pub worst_ms: Vec<f32>,
    /// The machine's processors and its busiest graphics card, percent.
    pub cpu: Vec<u8>,
    pub gpu: Vec<u8>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionStutter {
    /// Seconds into the session.
    pub at: f32,
    pub frame_ms: f32,
    pub typical_ms: f32,
    /// What else was measured in that second.
    #[serde(default)]
    pub moment: Moment,
    /// Programs that started in that second.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub started: Vec<String>,
    /// What ran meanwhile; None when the processors were not sampled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<Evidence>,
}

impl SessionStutter {
    pub fn cause(&self) -> Cause {
        match &self.evidence {
            Some(evidence) => evidence.cause_at(&self.moment),
            None => Cause::Unknown,
        }
    }
}

/// Another program that used the processors during the session.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Background {
    pub name: String,
    /// Its average share of all the processors, percent.
    pub cpu: f32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DriverPeak {
    pub driver: String,
    /// Its longest deferred call or interrupt, microseconds.
    pub highest_us: f32,
}

/// What the machine was doing during the session.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct During {
    pub cpu_avg: f32,
    pub cpu_max: f32,
    pub gpu_avg: f32,
    pub gpu_max: f32,
    pub gpu_temp_max: Option<f32>,
    pub cpu_temp_max: Option<f32>,
    /// The busiest card's own memory, bytes.
    pub vram_peak: u64,
    pub vram_total: u64,
    /// The most of the program's video memory kept in system memory.
    pub spilled_peak: u64,
    pub memory_peak: u64,
    pub memory_total: u64,
    /// The program's own share of all the processors, and its memory.
    pub own_cpu_avg: f32,
    pub own_memory_peak: u64,
    /// The other programs that used the processors most.
    pub background: Vec<Background>,
    /// The drivers that held a processor longest at a time.
    pub drivers: Vec<DriverPeak>,
    #[serde(default, skip_serializing_if = "Energy::is_none")]
    pub energy: Energy,
}

/// What the processor and the graphics cards drew while it played, as
/// their own meters tell it. The rest of the PC is not in it: the screen,
/// the mainboard, the drives, what the power supply loses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Energy {
    /// Watt-hours, and the seconds they were measured over: none where
    /// there is no meter to read.
    pub cpu_wh: f32,
    pub cpu_secs: f32,
    pub gpu_wh: f32,
    pub gpu_secs: f32,
}

impl Energy {
    fn is_none(&self) -> bool {
        self.cpu_secs <= 0.0 && self.gpu_secs <= 0.0
    }

    /// What the processor drew on average, watts.
    pub fn cpu_watts(&self) -> Option<f32> {
        (self.cpu_secs > 0.0).then_some(self.cpu_wh * 3600.0 / self.cpu_secs)
    }

    pub fn gpu_watts(&self) -> Option<f32> {
        (self.gpu_secs > 0.0).then_some(self.gpu_wh * 3600.0 / self.gpu_secs)
    }

    /// Both together, watt-hours and watts on average.
    pub fn wh(&self) -> f32 {
        self.cpu_wh + self.gpu_wh
    }

    pub fn watts(&self) -> Option<f32> {
        match (self.cpu_watts(), self.gpu_watts()) {
            (None, None) => None,
            (cpu, gpu) => Some(cpu.unwrap_or(0.0) + gpu.unwrap_or(0.0)),
        }
    }

    /// In a sentence that says what was measured and what was not; None
    /// when nothing was.
    pub fn sentence(&self) -> Option<String> {
        Some(match (self.cpu_watts(), self.gpu_watts()) {
            (None, None) => return None,
            (Some(cpu), Some(gpu)) => format!(
                "{} for the processor and the graphics card: {cpu:.0} W and {gpu:.0} W on \
                 average. The rest of the PC is not measured.",
                energy(self.wh())
            ),
            (Some(cpu), None) => format!(
                "{} for the processor, {cpu:.0} W on average. The graphics card does not say \
                 what it draws, and the rest of the PC is not measured.",
                energy(self.cpu_wh)
            ),
            (None, Some(gpu)) => format!(
                "{} for the graphics card, {gpu:.0} W on average. The processor has no energy \
                 meter to read, and the rest of the PC is not measured.",
                energy(self.gpu_wh)
            ),
        })
    }
}

/// Watt-hours as "0.4 Wh", "212 Wh", "1.24 kWh".
pub fn energy(wh: f32) -> String {
    if wh >= 999.5 {
        format!("{:.2} kWh", wh / 1000.0)
    } else if wh >= 9.95 {
        format!("{wh:.0} Wh")
    } else {
        format!("{wh:.1} Wh")
    }
}

/// Sound that dropped out while the program played: a stream of one of the
/// programs playing ran dry, or the device's own stream broke.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Sound {
    /// How many times, and the longest of them, ms.
    pub dropouts: u32,
    pub longest_ms: f32,
    /// How many came within half a second of a stutter.
    pub with_stutters: u32,
    /// How many were the sound device's own stream, which carries every
    /// program's sound.
    pub device: u32,
    /// How many times nothing else was playing: its own sound, then.
    pub alone: u32,
}

impl Sound {
    fn is_none(&self) -> bool {
        self.dropouts == 0
    }

    /// In a sentence; None when there were none.
    pub fn sentence(&self) -> Option<String> {
        if self.dropouts == 0 {
            return None;
        }
        let count = |n: u32| {
            if n == 1 {
                "one".to_string()
            } else {
                n.to_string()
            }
        };
        let one = self.dropouts == 1;
        // Windows says which stream ran dry, not whose it was: the
        // program's own for sure only where nothing else was playing.
        let unsure = self.dropouts.saturating_sub(self.alone + self.device);
        let own = unsure == 0 && self.device == 0;
        let mut out = format!(
            "{} dropped out {}{}",
            if own { "Its sound" } else { "Sound" },
            if one {
                "once".to_string()
            } else {
                format!("{} times", self.dropouts)
            },
            if own { "" } else { " while it played" },
        );
        if self.longest_ms >= 1.0 {
            let _ = write!(
                out,
                ", {}for {:.0} ms",
                if one { "" } else { "the longest " },
                self.longest_ms
            );
        }
        if self.with_stutters > 0 {
            out += &if one {
                "; within half a second of a stutter".to_string()
            } else {
                format!(
                    "; {} of them within half a second of a stutter",
                    count(self.with_stutters)
                )
            };
        }
        out.push('.');
        if unsure > 0 {
            out += &if unsure == self.dropouts {
                " Other programs were playing sound too, and Windows does not say whose stream \
                 ran dry."
                    .to_string()
            } else {
                format!(
                    " In {} of them other programs were playing sound too, and Windows does \
                     not say whose stream ran dry.",
                    count(unsure)
                )
            };
        }
        if self.device > 0 {
            out += &if self.device == self.dropouts {
                " The sound device's own stream broke, which carries every program's sound."
                    .to_string()
            } else {
                format!(
                    " In {} of them the sound device's own stream broke, which carries every \
                     program's sound.",
                    count(self.device)
                )
            };
        }
        Some(out)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Session {
    pub version: u32,
    /// The program's file name, and the process it was.
    pub program: String,
    pub pid: u32,
    pub started: Started,
    /// Seconds since 1970.
    pub began: u64,
    pub ended: u64,
    /// Seconds of frames (the pauses left out).
    pub played: f32,
    pub api: String,
    pub window: Option<Window>,
    pub frames: u64,
    /// Frames a second while it drew.
    pub fps: f32,
    pub median_ms: f32,
    /// The frame time 99 % and 99.9 % of the frames stayed under: the
    /// "1 % low" and "0.1 % low" are the frame rates these come to.
    pub low1_ms: f32,
    pub low01_ms: f32,
    pub longest_ms: f32,
    /// Frames by length; see [`bucket_ms`].
    pub histogram: Vec<u32>,
    pub timeline: Timeline,
    /// In order; the first [`MAX_STUTTERS`] of `stutter_count`.
    pub stutters: Vec<SessionStutter>,
    pub stutter_count: u32,
    pub during: During,
    pub machine: Machine,
    /// The processors were sampled: the stutters carry what ran.
    pub sampled: bool,
    /// Events the traces dropped.
    pub lost_events: u32,
    #[serde(default, skip_serializing_if = "Sound::is_none")]
    pub sound: Sound,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

/// What a list of sessions shows of each, kept as the first line of its
/// file.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Summary {
    pub version: u32,
    pub program: String,
    pub started: Started,
    pub began: u64,
    pub ended: u64,
    pub played: f32,
    pub frames: u64,
    pub fps: f32,
    pub low1_ms: f32,
    pub low01_ms: f32,
    pub longest_ms: f32,
    pub stutters: u32,
    /// The commonest cause among the stutters, how many had it, and their
    /// beat if they kept one. Without a cause (the processors were not
    /// sampled) the beat is that of all the stutters.
    pub cause: Option<String>,
    #[serde(default)]
    pub cause_stutters: u32,
    pub every_secs: Option<f32>,
    pub window: Option<Window>,
    pub machine: Machine,
}

/// Stutters that came at equal intervals.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Pattern {
    pub every_secs: f32,
    /// How many of them kept the beat.
    pub kept: u32,
    pub of: u32,
}

/// Stutters with one cause.
#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    pub title: String,
    pub count: u32,
    /// How late its frames were, the middle one: ms over a usual frame.
    pub late_ms: f32,
    /// The cause of that middle one, to say it in a sentence.
    pub example: Cause,
    pub pattern: Option<Pattern>,
}

/// The bucket a frame of `ms` is counted in.
fn bucket(ms: f32) -> usize {
    if ms <= SHORTEST_MS {
        return 0;
    }
    (((ms / SHORTEST_MS).log2() * PER_OCTAVE as f32) as usize).min(BUCKETS - 1)
}

/// The frame time a bucket stands for: its middle.
pub fn bucket_ms(index: usize) -> f32 {
    SHORTEST_MS * 2f32.powf((index as f32 + 0.5) / PER_OCTAVE as f32)
}

/// The frame time `share` (0..1) of the counted frames stayed under.
pub fn percentile_ms(histogram: &[u32], share: f64) -> f32 {
    let total: u64 = histogram.iter().map(|&n| u64::from(n)).sum();
    if total == 0 {
        return 0.0;
    }
    let rank = ((share * total as f64).ceil() as u64).clamp(1, total);
    let mut seen = 0u64;
    for (i, &n) in histogram.iter().enumerate() {
        seen += u64::from(n);
        if seen >= rank {
            return bucket_ms(i);
        }
    }
    bucket_ms(histogram.len().saturating_sub(1))
}

/// Whether stutters at these times (seconds, in order) keep a beat. The
/// beat is the gap most of them share; a stutter keeps it when another
/// follows one, two or three beats later, so one that was missed, or others
/// that fell in between, do not break it.
pub fn pattern(times: &[f32]) -> Option<Pattern> {
    if times.len() < 5 {
        return None;
    }
    let mut gaps: Vec<f32> = times
        .windows(2)
        .map(|w| w[1] - w[0])
        .filter(|g| *g > 0.0)
        .collect();
    gaps.sort_unstable_by(f32::total_cmp);
    let (mut shared, mut beat) = (0usize, 0.0f32);
    for (i, &gap) in gaps.iter().enumerate() {
        let upto = gaps.partition_point(|&g| g <= gap * 1.04);
        if upto - i > shared {
            shared = upto - i;
            beat = gaps[i..upto].iter().sum::<f32>() / shared as f32;
        }
    }
    // Faster than this is a slow pace, not stutters on a beat.
    if shared < 3 || beat < 0.5 {
        return None;
    }
    let (mut kept, mut time, mut beats) = (0usize, 0.0f32, 0.0f32);
    for (i, &at) in times.iter().enumerate() {
        for &later in &times[i + 1..] {
            let gap = later - at;
            if gap > beat * 3.2 {
                break;
            }
            let count = (gap / beat).round();
            if (1.0..=3.0).contains(&count) && (gap - count * beat).abs() <= (0.03 * gap).max(0.04)
            {
                kept += 1;
                time += gap;
                beats += count;
                break;
            }
        }
    }
    (kept * 10 >= (times.len() - 1) * 7).then(|| Pattern {
        every_secs: time / beats,
        kept: kept as u32 + 1,
        of: times.len() as u32,
    })
}

fn unix(at: SystemTime) -> u64 {
    at.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Seconds as "42 min", "1 h 05 min", "38 s".
pub fn span(secs: f32) -> String {
    let secs = secs.max(0.0).round() as u64;
    if secs < 90 {
        format!("{secs} s")
    } else if secs < 3600 {
        format!("{} min", (secs + 30) / 60)
    } else {
        format!("{} h {:02} min", secs / 3600, secs % 3600 / 60)
    }
}

fn fps_of(ms: f32) -> f32 {
    if ms > 0.0 { 1000.0 / ms } else { 0.0 }
}

fn gb(bytes: u64) -> String {
    let gb = bytes as f64 / (1u64 << 30) as f64;
    if gb >= 10.0 {
        format!("{gb:.0} GB")
    } else {
        format!("{gb:.1} GB")
    }
}

impl Session {
    pub fn low1_fps(&self) -> f32 {
        fps_of(self.low1_ms)
    }

    pub fn low01_fps(&self) -> f32 {
        fps_of(self.low01_ms)
    }

    /// Stutters a minute of play.
    pub fn per_minute(&self) -> f32 {
        if self.played > 0.0 {
            self.stutter_count as f32 * 60.0 / self.played
        } else {
            0.0
        }
    }

    /// Whether all the stutters together keep a beat.
    pub fn pattern(&self) -> Option<Pattern> {
        let times: Vec<f32> = self.stutters.iter().map(|s| s.at).collect();
        pattern(&times)
    }

    /// The stutters by cause, the commonest first.
    pub fn causes(&self) -> Vec<Group> {
        let mut by_title: HashMap<String, Vec<(f32, f32, Cause)>> = HashMap::new();
        for s in &self.stutters {
            let cause = s.cause();
            by_title.entry(cause.title()).or_default().push((
                s.at,
                s.frame_ms - s.typical_ms,
                cause,
            ));
        }
        let mut groups: Vec<Group> = by_title
            .into_iter()
            .map(|(title, mut of)| {
                let times: Vec<f32> = of.iter().map(|x| x.0).collect();
                let count = of.len() as u32;
                of.sort_by(|a, b| a.1.total_cmp(&b.1));
                let (_, late_ms, example) = of.swap_remove(of.len() / 2);
                Group {
                    title,
                    count,
                    late_ms,
                    example,
                    pattern: pattern(&times),
                }
            })
            .collect();
        groups.sort_by(|a, b| b.count.cmp(&a.count).then(a.title.cmp(&b.title)));
        groups
    }

    pub fn summary(&self) -> Summary {
        let groups = self.causes();
        let top = groups.first().filter(|g| g.example != Cause::Unknown);
        Summary {
            version: self.version,
            program: self.program.clone(),
            started: self.started,
            began: self.began,
            ended: self.ended,
            played: self.played,
            frames: self.frames,
            fps: self.fps,
            low1_ms: self.low1_ms,
            low01_ms: self.low01_ms,
            longest_ms: self.longest_ms,
            stutters: self.stutter_count,
            cause: top.map(|g| g.title.clone()),
            cause_stutters: top.map_or(0, |g| g.count),
            every_secs: match top {
                Some(group) => group.pattern,
                None => self.pattern(),
            }
            .map(|p| p.every_secs),
            window: self.window.clone(),
            machine: self.machine.clone(),
        }
    }

    /// The session in a few sentences: its pace, its stutters, and what
    /// most of them had in common.
    pub fn verdict(&self) -> Vec<String> {
        let mut out = self.paced();
        if self.frames > 0
            && let Some(sound) = self.sound.sentence()
        {
            out.push(sound);
        }
        out
    }

    /// The pace and the stutters, in sentences.
    fn paced(&self) -> Vec<String> {
        if self.frames == 0 {
            return vec!["No frames were recorded.".into()];
        }
        let mut out = vec![format!(
            "{:.0} fps on average over {}; 1 % low {:.0} fps, 0.1 % low {:.0} fps.",
            self.fps,
            span(self.played),
            self.low1_fps(),
            self.low01_fps()
        )];
        if self.stutter_count == 0 {
            out.push("No stutters.".into());
            return out;
        }
        let rate = self.per_minute();
        let often = if rate >= 0.95 {
            format!("{rate:.1} a minute")
        } else if rate > 0.0 {
            format!("one every {}", span(60.0 / rate))
        } else {
            String::new()
        };
        out.push(format!(
            "{} {}, {often}; the longest frame took {:.0} ms.",
            self.stutter_count,
            if self.stutter_count == 1 {
                "stutter"
            } else {
                "stutters"
            },
            self.longest_ms
        ));
        if !self.sampled {
            out.push(
                "The processors were not sampled, so what the stutters were spent on is not \
                 known."
                    .into(),
            );
            return out;
        }
        let known = self.stutters.len() as u32;
        for group in self.causes().iter().take(3) {
            // A cause of a few stutters among many says little.
            if group.count * 10 < known && group.count < 3 {
                continue;
            }
            let beat = group
                .pattern
                .map_or(String::new(), |p| format!(", every {:.1} s", p.every_secs));
            out.push(format!(
                "{} of {known}{beat}: {}",
                group.count,
                group.example.sentence()
            ));
        }
        if self.stutter_count > known {
            out.push(format!(
                "Only the first {known} stutters were looked at one by one."
            ));
        }
        out
    }

    /// The whole session as text, to paste somewhere. `when` is its start
    /// as the reader's clock shows it; `earlier` are the same program's
    /// sessions before it, the latest first.
    pub fn text(&self, when: &str, earlier: &[Summary]) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "{}, {when}, {}",
            self.program,
            span((self.ended.saturating_sub(self.began)) as f32)
        );
        for line in self.verdict() {
            let _ = writeln!(out, "{line}");
        }
        let groups = self.causes();
        if groups.len() > 1 {
            let _ = writeln!(out, "\nStutters by cause");
            for g in &groups {
                let beat = g
                    .pattern
                    .map_or(String::new(), |p| format!(", every {:.1} s", p.every_secs));
                let _ = writeln!(
                    out,
                    "- {} x {} (about {:.0} ms late{beat})",
                    g.count, g.title, g.late_ms
                );
            }
        }
        let d = &self.during;
        let _ = writeln!(out, "\nDuring the session");
        let _ = writeln!(
            out,
            "- Processors {:.0} % busy on average (most {:.0} %), the program itself {:.0} %",
            d.cpu_avg, d.cpu_max, d.own_cpu_avg
        );
        let temp = d
            .gpu_temp_max
            .map_or(String::new(), |t| format!(", {t:.0} °C at most"));
        let _ = writeln!(
            out,
            "- Graphics card {:.0} % busy on average (most {:.0} %){temp}",
            d.gpu_avg, d.gpu_max
        );
        if d.vram_total > 0 {
            let spilled = if d.spilled_peak >= 64 << 20 {
                format!(
                    "; {} of the program's was kept in system memory",
                    gb(d.spilled_peak)
                )
            } else {
                String::new()
            };
            let _ = writeln!(
                out,
                "- Video memory {} of {} at most{spilled}",
                gb(d.vram_peak),
                gb(d.vram_total)
            );
        }
        if d.memory_total > 0 {
            let _ = writeln!(
                out,
                "- Memory {} of {} at most, the program {}",
                gb(d.memory_peak),
                gb(d.memory_total),
                gb(d.own_memory_peak)
            );
        }
        if let Some(energy) = d.energy.sentence() {
            let _ = writeln!(out, "- Energy: {energy}");
        }
        if !d.background.is_empty() {
            let others: Vec<String> = d
                .background
                .iter()
                .map(|b| format!("{} {:.1} %", b.name, b.cpu))
                .collect();
            let _ = writeln!(out, "- Other programs: {}", others.join(", "));
        }
        if !d.drivers.is_empty() {
            let drivers: Vec<String> = d
                .drivers
                .iter()
                .map(|x| format!("{} {:.0} µs", x.driver, x.highest_us))
                .collect();
            let _ = writeln!(
                out,
                "- Longest DPC or interrupt by driver: {}",
                drivers.join(", ")
            );
        }
        let m = &self.machine;
        let _ = writeln!(out, "\nThe machine");
        if !m.os.is_empty() {
            let _ = writeln!(out, "- {}", m.os);
        }
        if !m.cpu.is_empty() {
            let _ = writeln!(out, "- {}, {} of memory", m.cpu, gb(m.memory));
        }
        if !m.gpu.is_empty() {
            let _ = writeln!(out, "- {}, driver {}", m.gpu, m.gpu_driver);
        }
        if let Some(w) = &self.window {
            let _ = writeln!(
                out,
                "- {} x {} at {} Hz, {}, {}",
                w.width,
                w.height,
                w.refresh_hz,
                if w.fullscreen {
                    "full screen"
                } else {
                    "in a window"
                },
                self.api
            );
        }
        if let Some(before) = earlier.first() {
            let _ = writeln!(out, "\nAgainst the session before");
            for line in compare(&self.summary(), before) {
                let _ = writeln!(out, "- {line}");
            }
        }
        for note in &self.notes {
            let _ = writeln!(out, "\n{note}");
        }
        out
    }
}

impl Summary {
    pub fn low1_fps(&self) -> f32 {
        fps_of(self.low1_ms)
    }

    pub fn low01_fps(&self) -> f32 {
        fps_of(self.low01_ms)
    }

    pub fn per_minute(&self) -> f32 {
        if self.played > 0.0 {
            self.stutters as f32 * 60.0 / self.played
        } else {
            0.0
        }
    }
}

/// How a session differs from one before it: the numbers, and what changed
/// on the machine between them.
pub fn compare(now: &Summary, before: &Summary) -> Vec<String> {
    let mut out = Vec::new();
    let change = |now: f32, before: f32| {
        if before <= 0.0 {
            return String::new();
        }
        // A change that rounds to nothing is none: not "-0 %".
        match ((now - before) / before * 100.0).round() {
            0.0 => " (the same)".to_string(),
            percent => format!(" ({percent:+.0} %)"),
        }
    };
    out.push(format!(
        "Average {:.0} fps, {:.0} before{}",
        now.fps,
        before.fps,
        change(now.fps, before.fps)
    ));
    out.push(format!(
        "1 % low {:.0} fps, {:.0} before{}",
        now.low1_fps(),
        before.low1_fps(),
        change(now.low1_fps(), before.low1_fps())
    ));
    out.push(format!(
        "Stutters {:.1} a minute, {:.1} before",
        now.per_minute(),
        before.per_minute()
    ));
    out.extend(changed(&now.machine, &before.machine));
    if let (Some(a), Some(b)) = (&now.window, &before.window)
        && (a.width, a.height, a.refresh_hz, a.fullscreen)
            != (b.width, b.height, b.refresh_hz, b.fullscreen)
    {
        let shape = |w: &Window| {
            format!(
                "{} x {} at {} Hz{}",
                w.width,
                w.height,
                w.refresh_hz,
                if w.fullscreen { "" } else { " in a window" }
            )
        };
        out.push(format!("Drawn at {}, {} before", shape(a), shape(b)));
    }
    out
}

/// What is different about the machine itself.
pub fn changed(now: &Machine, before: &Machine) -> Vec<String> {
    let mut out = Vec::new();
    let mut differ = |what: &str, a: &str, b: &str| {
        if a != b && !a.is_empty() && !b.is_empty() {
            out.push(format!("{what} changed: {a} now, {b} before"));
        }
    };
    differ("The graphics driver", &now.gpu_driver, &before.gpu_driver);
    differ("Windows", &now.os, &before.os);
    differ("The graphics card", &now.gpu, &before.gpu);
    differ("The processor", &now.cpu, &before.cpu);
    if now.memory != before.memory && now.memory > 0 && before.memory > 0 {
        out.push(format!(
            "Memory changed: {} now, {} before",
            gb(now.memory),
            gb(before.memory)
        ));
    }
    out
}

/// What is recorded.
#[derive(Clone, Debug)]
pub struct Target {
    pub key: ProcKey,
    pub name: Arc<str>,
    pub started: Started,
}

/// What a collector is asked about recording.
#[derive(Debug)]
pub enum Control {
    /// Record this program, keeping its session in `dir` when it ends. A
    /// recording under way ends first.
    Start { target: Target, dir: PathBuf },
    /// Count nothing for now (the game is not in front), or go on.
    Pause(bool),
    /// End the recording and keep the session: the one of this program,
    /// or whichever is under way.
    Stop(Option<ProcKey>),
}

/// One refresh's reading of the machine.
#[derive(Clone, Debug, Default)]
pub struct Reading<'a> {
    /// The seconds it covers.
    pub secs: f32,
    pub cpu: f32,
    pub gpu: f32,
    pub gpu_temp: Option<f32>,
    pub cpu_temp: Option<f32>,
    pub vram_used: u64,
    pub vram_total: u64,
    pub memory_used: u64,
    pub memory_total: u64,
    /// The recorded program itself.
    pub own_cpu: f32,
    pub own_memory: u64,
    pub own_spilled: u64,
    /// What the processor and the graphics cards draw, watts, where they
    /// tell.
    pub cpu_w: Option<f32>,
    pub gpu_w: Option<f32>,
    /// The other programs that used the processors: name, percent.
    pub background: &'a [(Arc<str>, f32)],
    /// Drivers' longest deferred call or interrupt since the reading
    /// before: name, microseconds.
    pub drivers: &'a [(Arc<str>, f32)],
}

#[derive(Clone, Copy, Default)]
struct Second {
    frames: u32,
    /// The time its frames took together, ms.
    drawn_ms: f32,
    worst: f32,
    cpu: f32,
    gpu: f32,
    read: bool,
}

/// What became of the recording that ended last.
#[derive(Clone, Debug, Default)]
pub struct Ended {
    /// Recordings ended so far: a new number is a new ending.
    pub count: u64,
    pub program: Arc<str>,
    pub pid: u32,
    pub started: Started,
    /// The id of the session kept; None when it was too short to keep.
    pub kept: Option<String>,
    /// Why it could not be kept.
    pub error: Option<String>,
}

/// A recording under way, for whoever watches it.
#[derive(Clone, Debug, Default)]
pub struct Live {
    pub program: Arc<str>,
    pub pid: u32,
    pub started: Started,
    /// Seconds since 1970.
    pub began: u64,
    /// Seconds since it began, and of frames.
    pub secs: f32,
    pub played: f32,
    pub frames: u64,
    pub fps: f32,
    pub low1_ms: f32,
    pub stutters: u32,
    /// Not counting for now: the game is not in front.
    pub paused: bool,
    /// The processors are sampled.
    pub sampled: bool,
    /// Why they are not, when they are not.
    pub unsampled: Option<Arc<str>>,
    /// The latest stutters, the newest last.
    pub recent: Vec<SessionStutter>,
    /// Sound dropouts while it played.
    pub sound: u32,
}

/// A session being added up.
pub struct Recording {
    target: Target,
    began: SystemTime,
    began_ticks: i64,
    ticks_per_ms: f64,
    latest_ticks: i64,
    frames: u64,
    played_ms: f64,
    longest_ms: f32,
    histogram: Vec<u32>,
    seconds: Vec<Second>,
    stutters: Vec<SessionStutter>,
    stutter_count: u32,
    api: String,
    window: Option<Window>,
    paused: bool,
    sampled: bool,
    lost_events: u32,
    // Sums of the readings, weighted by the time each covers.
    read_secs: f64,
    cpu_secs: f64,
    gpu_secs: f64,
    own_cpu_secs: f64,
    /// Joules drawn and the seconds they were metered over: the processor,
    /// then the graphics cards.
    joules: [f64; 2],
    metered: [f64; 2],
    during: During,
    background: HashMap<Arc<str>, f64>,
    drivers: HashMap<Arc<str>, f32>,
    sound: Sound,
    /// When each sound dropout began, seconds into the session.
    dropouts: Vec<f32>,
}

impl Recording {
    /// `began_ticks` is the frame trace's clock now, `ticks_per_ms` its
    /// rate.
    pub fn new(target: Target, began: SystemTime, began_ticks: i64, ticks_per_ms: f64) -> Self {
        Self {
            target,
            began,
            began_ticks,
            ticks_per_ms: ticks_per_ms.max(f64::MIN_POSITIVE),
            latest_ticks: began_ticks,
            frames: 0,
            played_ms: 0.0,
            longest_ms: 0.0,
            histogram: vec![0; BUCKETS],
            seconds: Vec::new(),
            stutters: Vec::new(),
            stutter_count: 0,
            api: String::new(),
            window: None,
            paused: false,
            sampled: false,
            lost_events: 0,
            read_secs: 0.0,
            cpu_secs: 0.0,
            gpu_secs: 0.0,
            own_cpu_secs: 0.0,
            joules: [0.0; 2],
            metered: [0.0; 2],
            during: During::default(),
            background: HashMap::new(),
            drivers: HashMap::new(),
            sound: Sound::default(),
            dropouts: Vec::new(),
        }
    }

    pub fn target(&self) -> &Target {
        &self.target
    }

    /// Seconds into the session of a time on the trace's clock.
    fn secs_at(&self, ticks: i64) -> f32 {
        ((ticks - self.began_ticks).max(0) as f64 / self.ticks_per_ms / 1000.0) as f32
    }

    fn second(&mut self, ticks: i64) -> Option<&mut Second> {
        let index = self.secs_at(ticks) as usize;
        if index >= LONGEST_SECS {
            return None;
        }
        if index >= self.seconds.len() {
            self.seconds.resize(index + 1, Second::default());
        }
        self.seconds.get_mut(index)
    }

    /// While paused nothing counts: the game is not in front, and what it
    /// draws in the background is not how it plays.
    pub fn pause(&mut self, paused: bool) {
        self.paused = paused;
    }

    pub fn paused(&self) -> bool {
        self.paused
    }

    /// The window it draws in and how, as last seen.
    pub fn drawn(&mut self, api: &str, window: Option<Window>) {
        if self.api != api {
            self.api = api.to_string();
        }
        if window.is_some() {
            self.window = window;
        }
    }

    /// The processors are being sampled, and the events the traces lost.
    pub fn traced(&mut self, sampled: bool, lost_events: u32) {
        self.sampled |= sampled;
        self.lost_events = self.lost_events.max(lost_events);
    }

    /// Frames it drew: when each was presented, in ticks, and how long
    /// after the one before, ms.
    pub fn frames(&mut self, frames: &[(i64, f32)]) {
        for &(at, ms) in frames {
            self.latest_ticks = self.latest_ticks.max(at);
            if self.paused || at < self.began_ticks || ms > PAUSE_MS || ms <= 0.0 {
                continue;
            }
            self.frames += 1;
            self.played_ms += f64::from(ms);
            self.longest_ms = self.longest_ms.max(ms);
            self.histogram[bucket(ms)] += 1;
            if let Some(second) = self.second(at) {
                second.frames += 1;
                second.drawn_ms += ms;
                second.worst = second.worst.max(ms);
            }
        }
    }

    /// A stutter among them, with what it was spent on if that was weighed.
    pub fn stutter(
        &mut self,
        end_ticks: i64,
        frame_ms: f32,
        typical_ms: f32,
        moment: Moment,
        started: Vec<String>,
        evidence: Option<Evidence>,
    ) {
        if end_ticks < self.began_ticks {
            return;
        }
        self.stutter_count += 1;
        if self.stutters.len() < MAX_STUTTERS {
            self.stutters.push(SessionStutter {
                at: self.secs_at(end_ticks),
                frame_ms,
                typical_ms,
                moment,
                started,
                evidence,
            });
        }
    }

    /// Sound dropped out at `ticks`, for `ms` where that is known, while
    /// the program was playing: the `device`'s own stream, or one program's
    /// (the recorded one's for sure when it played `alone`). A dropout is
    /// known some three seconds after it happened, so one in the last
    /// seconds of a recording, or just before a pause, is not counted.
    pub fn dropout(&mut self, ticks: i64, ms: Option<f32>, device: bool, alone: bool) {
        if ticks < self.began_ticks || self.paused {
            return;
        }
        self.sound.dropouts += 1;
        self.sound.longest_ms = self.sound.longest_ms.max(ms.unwrap_or(0.0));
        self.sound.device += u32::from(device);
        self.sound.alone += u32::from(alone && !device);
        if self.dropouts.len() < MAX_DROPOUTS {
            let at = self.secs_at(ticks);
            self.dropouts.push(at);
        }
    }

    /// What the machine did over the last refresh, which ended at
    /// `now_ticks`.
    pub fn reading(&mut self, now_ticks: i64, r: &Reading) {
        self.latest_ticks = self.latest_ticks.max(now_ticks);
        if self.paused {
            return;
        }
        let secs = f64::from(r.secs.clamp(0.0, 60.0));
        self.read_secs += secs;
        self.cpu_secs += f64::from(r.cpu) * secs;
        self.gpu_secs += f64::from(r.gpu) * secs;
        self.own_cpu_secs += f64::from(r.own_cpu) * secs;
        for (i, watts) in [r.cpu_w, r.gpu_w].into_iter().enumerate() {
            if let Some(watts) = watts.filter(|w| w.is_finite() && *w >= 0.0) {
                self.joules[i] += f64::from(watts) * secs;
                self.metered[i] += secs;
            }
        }
        let d = &mut self.during;
        d.cpu_max = d.cpu_max.max(r.cpu);
        d.gpu_max = d.gpu_max.max(r.gpu);
        let most = |a: Option<f32>, b: Option<f32>| match (a, b) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        d.gpu_temp_max = most(d.gpu_temp_max, r.gpu_temp);
        d.cpu_temp_max = most(d.cpu_temp_max, r.cpu_temp);
        d.vram_peak = d.vram_peak.max(r.vram_used);
        d.vram_total = d.vram_total.max(r.vram_total);
        d.spilled_peak = d.spilled_peak.max(r.own_spilled);
        d.memory_peak = d.memory_peak.max(r.memory_used);
        d.memory_total = d.memory_total.max(r.memory_total);
        d.own_memory_peak = d.own_memory_peak.max(r.own_memory);
        for (name, cpu) in r.background {
            *self.background.entry(name.clone()).or_default() += f64::from(*cpu) * secs;
        }
        for (driver, us) in r.drivers {
            let highest = self.drivers.entry(driver.clone()).or_default();
            *highest = highest.max(*us);
        }
        // The seconds it covers, for the timeline.
        let last = self.secs_at(now_ticks) as usize;
        let first = last.saturating_sub((r.secs.ceil() as usize).clamp(1, 60) - 1);
        if last < LONGEST_SECS {
            if last >= self.seconds.len() {
                self.seconds.resize(last + 1, Second::default());
            }
            for second in &mut self.seconds[first..=last] {
                second.cpu = r.cpu;
                second.gpu = r.gpu;
                second.read = true;
            }
        }
    }

    /// Seconds since it began, and of frames drawn.
    pub fn secs(&self) -> f32 {
        self.secs_at(self.latest_ticks)
    }

    pub fn played(&self) -> f32 {
        (self.played_ms / 1000.0) as f32
    }

    /// Whether what was recorded is worth keeping.
    pub fn worth_keeping(&self) -> bool {
        let least = match self.target.started {
            Started::Asked => WORTH_ASKED_SECS,
            Started::Game => WORTH_SECS,
        };
        self.played() >= least && self.frames >= WORTH_FRAMES
    }

    pub fn live(&self) -> Live {
        let played = self.played();
        let from = self.stutters.len().saturating_sub(8);
        Live {
            program: self.target.name.clone(),
            pid: self.target.key.pid,
            started: self.target.started,
            began: unix(self.began),
            secs: self.secs(),
            played,
            frames: self.frames,
            fps: if played > 0.0 {
                self.frames as f32 / played
            } else {
                0.0
            },
            low1_ms: percentile_ms(&self.histogram, 0.99),
            stutters: self.stutter_count,
            paused: self.paused,
            sampled: self.sampled,
            unsampled: None,
            recent: self.stutters[from..].to_vec(),
            sound: self.sound.dropouts,
        }
    }

    /// The seconds up to the last one a frame was counted in. What comes
    /// after says nothing of the session: the game had left the front for
    /// good, or the last frames had not arrived when it was ended.
    fn drawn_seconds(&self) -> &[Second] {
        let last = self.seconds.iter().rposition(|s| s.frames > 0);
        &self.seconds[..last.map_or(0, |i| i + 1)]
    }

    fn timeline(&self) -> Timeline {
        let seconds = self.drawn_seconds();
        let n = seconds.len();
        let secs = SLICE_SECS
            .into_iter()
            .find(|&s| n.div_ceil(s as usize) <= MAX_SLICES)
            .unwrap_or_else(|| (n.div_ceil(MAX_SLICES) as u32).max(1));
        let mut timeline = Timeline {
            secs,
            ..Default::default()
        };
        for slice in seconds.chunks(secs as usize) {
            // The pace while it drew, as the session's own is: a slice the
            // recording began or ended in, or the game left the front in,
            // is not slower for being shorter.
            let frames: u32 = slice.iter().map(|s| s.frames).sum();
            let drawn_ms: f32 = slice.iter().map(|s| s.drawn_ms).sum();
            timeline.fps.push(if drawn_ms > 0.0 {
                frames as f32 * 1000.0 / drawn_ms
            } else {
                0.0
            });
            timeline
                .worst_ms
                .push(slice.iter().map(|s| s.worst).fold(0.0, f32::max));
            let read: Vec<&Second> = slice.iter().filter(|s| s.read).collect();
            let mean = |of: fn(&Second) -> f32| {
                if read.is_empty() {
                    0
                } else {
                    (read.iter().map(|s| of(s)).sum::<f32>() / read.len() as f32)
                        .round()
                        .clamp(0.0, 100.0) as u8
                }
            };
            timeline.cpu.push(mean(|s| s.cpu));
            timeline.gpu.push(mean(|s| s.gpu));
        }
        timeline
    }

    /// The session as it stands, ended at `now`: or, when frames were
    /// counted, with the last second one was counted in.
    pub fn finish(mut self, now: SystemTime, machine: Machine) -> Session {
        let played = self.played();
        let began = unix(self.began);
        let ended = match self.drawn_seconds().len() {
            0 => unix(now),
            drawn => (began + drawn as u64).min(unix(now)),
        }
        .max(began);
        self.stutters.sort_by(|a, b| a.at.total_cmp(&b.at));
        // A stutter is timed where its frame ended: a dropout came with it
        // from half a second before the frame began to half a second after.
        let mut sound = self.sound;
        sound.with_stutters = self
            .dropouts
            .iter()
            .filter(|&&at| {
                self.stutters.iter().any(|s| {
                    at >= s.at - s.frame_ms / 1000.0 - WITH_A_STUTTER && at <= s.at + WITH_A_STUTTER
                })
            })
            .count() as u32;
        let mut during = std::mem::take(&mut self.during);
        if self.read_secs > 0.0 {
            during.cpu_avg = (self.cpu_secs / self.read_secs) as f32;
            during.gpu_avg = (self.gpu_secs / self.read_secs) as f32;
            during.own_cpu_avg = (self.own_cpu_secs / self.read_secs) as f32;
            let mut background: Vec<Background> = self
                .background
                .iter()
                .map(|(name, secs)| Background {
                    name: name.to_string(),
                    cpu: (secs / self.read_secs) as f32,
                })
                .filter(|b| b.cpu >= 0.1)
                .collect();
            background.sort_by(|a, b| b.cpu.total_cmp(&a.cpu).then(a.name.cmp(&b.name)));
            background.truncate(6);
            during.background = background;
        }
        let mut drivers: Vec<DriverPeak> = self
            .drivers
            .iter()
            .map(|(driver, &highest_us)| DriverPeak {
                driver: driver.to_string(),
                highest_us,
            })
            .filter(|d| d.highest_us >= 100.0)
            .collect();
        drivers.sort_by(|a, b| {
            b.highest_us
                .total_cmp(&a.highest_us)
                .then(a.driver.cmp(&b.driver))
        });
        drivers.truncate(5);
        during.drivers = drivers;
        during.energy = Energy {
            cpu_wh: (self.joules[0] / 3600.0) as f32,
            cpu_secs: self.metered[0] as f32,
            gpu_wh: (self.joules[1] / 3600.0) as f32,
            gpu_secs: self.metered[1] as f32,
        };
        Session {
            version: VERSION,
            program: self.target.name.to_string(),
            pid: self.target.key.pid,
            started: self.target.started,
            began,
            ended,
            played,
            api: std::mem::take(&mut self.api),
            window: self.window.take(),
            frames: self.frames,
            fps: if played > 0.0 {
                self.frames as f32 / played
            } else {
                0.0
            },
            median_ms: percentile_ms(&self.histogram, 0.5),
            low1_ms: percentile_ms(&self.histogram, 0.99),
            low01_ms: percentile_ms(&self.histogram, 0.999),
            longest_ms: self.longest_ms,
            timeline: self.timeline(),
            histogram: std::mem::take(&mut self.histogram),
            stutters: std::mem::take(&mut self.stutters),
            stutter_count: self.stutter_count,
            during,
            machine,
            sampled: self.sampled,
            lost_events: self.lost_events,
            sound,
            notes: Vec::new(),
        }
    }
}

/// A kept session: the name of its file without the ending, and its
/// summary.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub id: String,
    pub summary: Summary,
}

/// The sessions kept in one folder, a file each: its summary on the first
/// line and the whole session on the second, both JSON.
#[derive(Clone, Debug)]
pub struct Store {
    dir: PathBuf,
}

impl Store {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn path(&self, id: &str) -> Option<PathBuf> {
        // An id is a file name of ours, nothing that walks out of the folder.
        let plain = !id.is_empty()
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
            && !id.contains("..");
        plain.then(|| self.dir.join(format!("{id}.json")))
    }

    /// Writes the session and forgets the oldest past [`KEPT`]; its id.
    pub fn save(&self, session: &Session) -> Result<String, String> {
        std::fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
        let name: String = session
            .program
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                    c
                } else {
                    '_'
                }
            })
            .take(60)
            .collect();
        let name = name.replace("..", "_");
        // By their start, so that the names sort by time.
        let mut id = format!("{:011}-{name}", session.began);
        let mut again = 1;
        while self.path(&id).is_some_and(|p| p.exists()) {
            again += 1;
            id = format!("{:011}-{name}-{again}", session.began);
        }
        let path = self.path(&id).ok_or("the session's name")?;
        let text = format!(
            "{}\n{}\n",
            serde_json::to_string(&session.summary()).map_err(|e| e.to_string())?,
            serde_json::to_string(session).map_err(|e| e.to_string())?
        );
        // Whole or not at all: a half-written session would be listed.
        let partial = path.with_extension("part");
        std::fs::write(&partial, text).map_err(|e| e.to_string())?;
        std::fs::rename(&partial, &path).map_err(|e| e.to_string())?;
        for old in self.list().iter().skip(KEPT) {
            self.delete(&old.id);
        }
        Ok(id)
    }

    /// The sessions kept, the latest first.
    pub fn list(&self) -> Vec<Entry> {
        use std::io::BufRead;
        let Ok(dir) = std::fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut found: Vec<Entry> = dir
            .flatten()
            .filter_map(|file| {
                let path = file.path();
                if path.extension()? != "json" {
                    return None;
                }
                let id = path.file_stem()?.to_str()?.to_string();
                let mut first = String::new();
                std::io::BufReader::new(std::fs::File::open(&path).ok()?)
                    .read_line(&mut first)
                    .ok()?;
                let summary: Summary = serde_json::from_str(&first).ok()?;
                Some(Entry { id, summary })
            })
            .collect();
        found.sort_by(|a, b| {
            b.summary
                .began
                .cmp(&a.summary.began)
                .then_with(|| b.id.cmp(&a.id))
        });
        found
    }

    pub fn load(&self, id: &str) -> Result<Session, String> {
        let path = self.path(id).ok_or("no such session")?;
        let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        let whole = text
            .lines()
            .nth(1)
            .ok_or("the session's file is cut short")?;
        serde_json::from_str(whole).map_err(|e| e.to_string())
    }

    pub fn delete(&self, id: &str) {
        if let Some(path) = self.path(id) {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// The machine as two sessions are compared by it.
pub fn machine(system: &SystemStats) -> Machine {
    // The card that does the drawing: the one with the most memory of its
    // own.
    let gpu = system
        .gpus
        .iter()
        .max_by_key(|g| (!g.integrated, g.dedicated_total))
        .map(|g| g.name.to_string())
        .unwrap_or_default();
    #[cfg(windows)]
    let (os, gpu_driver) = (
        crate::report::os_version().unwrap_or_default(),
        crate::gpu::driver_version(&gpu).unwrap_or_default(),
    );
    #[cfg(not(windows))]
    let (os, gpu_driver) = (String::new(), String::new());
    Machine {
        os,
        cpu: crate::hwinfo::cpu_brand(),
        gpu,
        gpu_driver,
        memory: system.memory.total,
    }
}

/// A stutter seen, waiting for the trace to deliver what ran meanwhile.
struct Waiting {
    end_ticks: i64,
    frame_ms: f32,
    typical_ms: f32,
    /// The thread that presented the frame.
    #[cfg_attr(not(windows), allow(dead_code))]
    presenter: u32,
    moment: Moment,
    started: Vec<String>,
    /// Refreshes it has waited for the trace.
    #[cfg_attr(not(windows), allow(dead_code))]
    asked: u32,
}

/// A recording as a collector runs it: fed every refresh with the frames,
/// the stutters and the machine's state, it asks what each stutter was
/// spent on and adds the session up.
pub struct Run {
    target: Target,
    store: Store,
    began: SystemTime,
    recording: Option<Recording>,
    #[cfg(windows)]
    evidence: Option<crate::evidence::EvidenceTracer>,
    unsampled: Option<Arc<str>>,
    waiting: VecDeque<Waiting>,
    /// Stutters up to here have been taken in.
    seen_until: Option<i64>,
    /// As many sound dropouts of the listener's count have been taken in.
    sound_seen: u64,
    /// The swap chain the frames come from: the stutters counted are its.
    chain: u64,
    weighed: VecDeque<(i64, Arc<Evidence>)>,
    paused: bool,
    gone: bool,
    over: bool,
    machine: Option<Machine>,
}

impl Run {
    /// Begins recording, and sampling the processors if that is allowed.
    pub fn start(target: Target, dir: PathBuf) -> Self {
        #[cfg(windows)]
        let mut run = Self::unsampled(target, dir, None);
        #[cfg(windows)]
        if !crate::hardening::may_trace() {
            run.unsampled = Some("needs administrator rights".into());
        } else {
            match crate::evidence::EvidenceTracer::start(run.target.key.pid) {
                Ok(tracer) => run.evidence = Some(tracer),
                Err(e) => run.unsampled = Some(Arc::from(e)),
            }
        }
        #[cfg(not(windows))]
        let run = Self::unsampled(target, dir, Some("not available on this system".into()));
        run
    }

    /// A recording of the frames alone.
    fn unsampled(target: Target, dir: PathBuf, why: Option<Arc<str>>) -> Self {
        Self {
            target,
            store: Store::new(dir),
            began: SystemTime::now(),
            recording: None,
            #[cfg(windows)]
            evidence: None,
            unsampled: why,
            waiting: VecDeque::new(),
            seen_until: None,
            sound_seen: 0,
            chain: 0,
            weighed: VecDeque::new(),
            paused: false,
            gone: false,
            over: false,
            machine: None,
        }
    }

    pub fn target(&self) -> &Target {
        &self.target
    }

    pub fn pause(&mut self, paused: bool) {
        self.paused = paused;
        if let Some(recording) = &mut self.recording {
            recording.pause(paused);
        }
    }

    /// The recording is over: the program has exited, or it has run for
    /// [`LONGEST_SECS`].
    pub fn over(&self) -> bool {
        self.gone || self.over
    }

    /// What ran during a stutter, if the trace can say yet: Err to ask
    /// again at the next refresh.
    #[cfg(windows)]
    fn weigh(&self, w: &Waiting, ticks_per_ms: f64) -> Result<Option<Evidence>, ()> {
        let Some(tracer) = &self.evidence else {
            return Ok(None);
        };
        let ask = crate::evidence::Ask {
            pid: self.target.key.pid,
            start: w.end_ticks - (f64::from(w.frame_ms) * ticks_per_ms) as i64,
            end: w.end_ticks,
            typical_ms: w.typical_ms,
            presenter: w.presenter,
        };
        match tracer.weigh(&ask) {
            Ok(evidence) => Ok(Some(evidence)),
            Err(crate::evidence::Missing::NotYet) if w.asked < ASKED_AT_MOST => Err(()),
            Err(_) => Ok(None),
        }
    }

    #[cfg(not(windows))]
    fn weigh(&self, _w: &Waiting, _ticks_per_ms: f64) -> Result<Option<Evidence>, ()> {
        Ok(None)
    }

    /// One refresh: `frames` as the frame trace just gave them (its
    /// stutters get what they were spent on written in), with the
    /// machine's state and the process list of the same refresh.
    pub fn observe(
        &mut self,
        frames: &mut FrameStats,
        system: &SystemStats,
        processes: &[ProcessInfo],
        seq: u64,
        secs: f32,
    ) {
        let pid = self.target.key.pid;
        let Some(process) = processes
            .iter()
            .find(|p| p.key == self.target.key && p.state != ProcState::Exited)
        else {
            self.gone = true;
            return;
        };
        if self.machine.is_none() {
            self.machine = Some(machine(system));
        }
        let paused = self.paused;
        let recording = self.recording.get_or_insert_with(|| {
            let mut recording = Recording::new(
                self.target.clone(),
                self.began,
                frames.now_ticks,
                frames.ticks_per_ms,
            );
            recording.pause(paused);
            recording
        });
        if let Some(recorded) = frames.recorded.as_ref().filter(|r| r.pid == pid)
            && !recorded.frames.is_empty()
        {
            recording.frames(&recorded.frames);
            self.chain = recorded.chain;
        }
        if recording.secs() >= LONGEST_SECS as f32 {
            self.over = true;
        }
        if let Some(drawing) = frames.processes.iter().find(|p| p.pid == pid) {
            recording.drawn(
                drawing.api.label(),
                drawing.window.as_ref().map(|w| Window {
                    monitor: w.monitor.to_string(),
                    refresh_hz: w.refresh_hz,
                    width: w.width,
                    height: w.height,
                    fullscreen: w.fullscreen,
                }),
            );
        }

        // The sound that dropped out since the refresh before, where the
        // program was among those playing or the device itself broke. A
        // recording's trouble is another matter.
        if let Some(audio) = &system.audio {
            if audio.count < self.sound_seen {
                // The listener began anew: all it lists is new.
                self.sound_seen = 0;
            }
            let fresh = audio.count.saturating_sub(self.sound_seen) as usize;
            let from = audio.dropouts.len().saturating_sub(fresh);
            for d in &audio.dropouts[from..] {
                let device = d.kind == DropoutKind::Device;
                let own = d.programs.iter().any(|(p, _)| *p == pid);
                if d.capture || !(device || own) {
                    continue;
                }
                recording.dropout(d.ticks, d.ms, device, own && d.programs.len() == 1);
            }
            self.sound_seen = audio.count;
        }

        // The stutters since the refresh before. The ones from before the
        // recording, and the ones drawn while nothing counts, are passed by.
        let newest = frames
            .stutters
            .iter()
            .filter(|s| s.pid == pid)
            .map(|s| s.end_ticks)
            .max();
        if let Some(seen) = self.seen_until
            && !paused
        {
            let moment = Moment {
                gpu: system.gpus.iter().map(|g| g.usage).fold(0.0, f32::max),
                disk: process.disk_read_rate + process.disk_write_rate,
                spilled: process.gpu_spilled,
            };
            // A stutter is known a moment after it was drawn: what started
            // in this refresh or the one before started around it.
            let started: Vec<String> = processes
                .iter()
                .filter(|p| p.first_seen > 0 && p.first_seen + 1 >= seq)
                .map(|p| p.name.to_string())
                .take(4)
                .collect();
            let chain = self.chain;
            for s in frames
                .stutters
                .iter()
                .filter(|s| s.pid == pid && s.chain == chain && s.end_ticks > seen)
            {
                self.waiting.push_back(Waiting {
                    end_ticks: s.end_ticks,
                    frame_ms: s.frame_ms,
                    typical_ms: s.typical_ms,
                    presenter: s.presenter,
                    moment,
                    started: started.clone(),
                    asked: 0,
                });
            }
        }
        self.seen_until = Some(newest.unwrap_or(0).max(self.seen_until.unwrap_or(0)));

        // What each was spent on, in the order they came.
        while let Some(w) = self.waiting.front() {
            let Ok(evidence) = self.weigh(w, frames.ticks_per_ms) else {
                if let Some(w) = self.waiting.front_mut() {
                    w.asked += 1;
                }
                break;
            };
            let Some(w) = self.waiting.pop_front() else {
                break;
            };
            if let Some(evidence) = &evidence {
                if self.weighed.len() == WEIGHED {
                    self.weighed.pop_front();
                }
                self.weighed
                    .push_back((w.end_ticks, Arc::new(evidence.clone())));
            }
            if let Some(recording) = &mut self.recording {
                recording.stutter(
                    w.end_ticks,
                    w.frame_ms,
                    w.typical_ms,
                    w.moment,
                    w.started,
                    evidence,
                );
            }
        }
        for s in frames.stutters.iter_mut().filter(|s| s.pid == pid) {
            s.evidence = self
                .weighed
                .iter()
                .rev()
                .find(|(at, _)| *at == s.end_ticks)
                .map(|(_, e)| e.clone());
        }

        let Some(recording) = &mut self.recording else {
            return;
        };
        #[cfg(windows)]
        let (sampled, lost) = (
            self.evidence.is_some(),
            self.evidence.as_ref().map_or(0, |t| t.lost()),
        );
        #[cfg(not(windows))]
        let (sampled, lost) = (false, 0);
        recording.traced(sampled, frames.lost_events.saturating_add(lost));

        // The card that is busiest is the one the game draws on.
        let card = system
            .gpus
            .iter()
            .max_by(|a, b| a.usage.total_cmp(&b.usage));
        let background: Vec<(Arc<str>, f32)> = processes
            .iter()
            .filter(|p| {
                p.pid != pid && !p.is_pseudo() && p.state != ProcState::Exited && p.cpu >= 0.3
            })
            .map(|p| (p.name.clone(), p.cpu))
            .collect();
        let drivers: Vec<(Arc<str>, f32)> = system.latency.as_ref().map_or(Vec::new(), |l| {
            l.drivers
                .iter()
                .map(|d| {
                    (
                        d.driver.clone(),
                        d.dpc.recent_highest_us.max(d.isr.recent_highest_us),
                    )
                })
                .filter(|(_, us)| *us >= 100.0)
                .collect()
        });
        recording.reading(
            frames.now_ticks,
            &Reading {
                secs,
                cpu: system.cpu.total,
                gpu: card.map_or(0.0, |g| g.usage),
                gpu_temp: card.and_then(|g| g.temperature),
                cpu_temp: system.cpu_temperature,
                vram_used: card.map_or(0, |g| g.dedicated_used),
                vram_total: card.map_or(0, |g| g.dedicated_total),
                memory_used: system.memory.used(),
                memory_total: system.memory.total,
                own_cpu: process.cpu,
                own_memory: process.private_bytes,
                own_spilled: process.gpu_spilled,
                cpu_w: crate::sensors::package_watts(&system.sensors),
                gpu_w: {
                    let cards: Vec<f32> = system.gpus.iter().filter_map(|g| g.power_w()).collect();
                    (!cards.is_empty()).then(|| cards.iter().sum())
                },
                background: &background,
                drivers: &drivers,
            },
        );
    }

    pub fn live(&self) -> Live {
        let mut live = match &self.recording {
            Some(recording) => recording.live(),
            None => Live {
                program: self.target.name.clone(),
                pid: self.target.key.pid,
                started: self.target.started,
                began: unix(self.began),
                paused: self.paused,
                ..Default::default()
            },
        };
        live.unsampled = self.unsampled.clone();
        live
    }

    /// Ends the recording and keeps the session if it is worth a file: its
    /// id and summary. Stutters still waiting go in unweighed.
    pub fn finish(mut self) -> Result<Option<Entry>, String> {
        let Some(mut recording) = self.recording.take() else {
            return Ok(None);
        };
        let ticks_per_ms = recording.ticks_per_ms;
        while let Some(w) = self.waiting.pop_front() {
            let evidence = self.weigh(&w, ticks_per_ms).ok().flatten();
            recording.stutter(
                w.end_ticks,
                w.frame_ms,
                w.typical_ms,
                w.moment,
                w.started,
                evidence,
            );
        }
        if !recording.worth_keeping() {
            return Ok(None);
        }
        let mut session = recording.finish(SystemTime::now(), self.machine.unwrap_or_default());
        if let Some(why) = &self.unsampled {
            session
                .notes
                .push(format!("The processors were not sampled: {why}."));
        }
        if self.gone {
            session.notes.push("The program exited.".into());
        }
        if self.over {
            session
                .notes
                .push("The recording ended by itself after 24 hours.".into());
        }
        let id = self.store.save(&session)?;
        Ok(Some(Entry {
            id,
            summary: session.summary(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::evidence::{ThreadWork, Wait};

    /// A tick is a microsecond.
    const MS: i64 = 1000;

    fn target() -> Target {
        Target {
            key: ProcKey {
                pid: 7,
                create_time: 0,
            },
            name: "game.exe".into(),
            started: Started::Game,
        }
    }

    fn recording() -> Recording {
        Recording::new(target(), UNIX_EPOCH, 0, MS as f64)
    }

    /// `count` frames of `ms` each from `from_ms` on; the time after them.
    fn draw(r: &mut Recording, from_ms: i64, count: usize, ms: f32) -> i64 {
        let step = (ms * MS as f32) as i64;
        let frames: Vec<(i64, f32)> = (1..=count as i64)
            .map(|i| (from_ms * MS + i * step, ms))
            .collect();
        r.frames(&frames);
        from_ms + (count as i64 * step) / MS
    }

    fn own(module: &str, ms: f32) -> Evidence {
        Evidence {
            frame_ms: ms + 8.0,
            typical_ms: 8.0,
            own_ms: ms + 4.0,
            own_usual_ms: 4.0,
            threads: vec![ThreadWork {
                tid: 31,
                presents: false,
                ms,
                usual_ms: 0.0,
                places: vec![crate::evidence::Place {
                    module: module.into(),
                    ms,
                    kernel: false,
                }],
            }],
            ..Default::default()
        }
    }

    #[test]
    fn a_percentile_read_from_the_buckets_is_close_to_the_frames_own() {
        let mut histogram = vec![0u32; BUCKETS];
        // 990 frames of 7 ms, nine of 20 ms and one of 45 ms.
        for ms in std::iter::repeat_n(7.0, 990)
            .chain(std::iter::repeat_n(20.0, 9))
            .chain([45.0])
        {
            histogram[bucket(ms)] += 1;
        }
        let near = |got: f32, want: f32| (got - want).abs() <= want * 0.025;
        assert!(near(percentile_ms(&histogram, 0.5), 7.0));
        assert!(near(percentile_ms(&histogram, 0.99), 7.0));
        assert!(near(percentile_ms(&histogram, 0.995), 20.0));
        assert!(near(percentile_ms(&histogram, 0.999), 20.0));
        assert!(near(percentile_ms(&histogram, 1.0), 45.0));
        assert_eq!(percentile_ms(&[0; BUCKETS], 0.99), 0.0);
        // The ends of the range hold what lies beyond them.
        assert_eq!(bucket(0.01), 0);
        assert_eq!(bucket(1e9), BUCKETS - 1);
    }

    #[test]
    fn a_recording_adds_up_its_frames_and_leaves_the_pauses_out() {
        let mut r = recording();
        // Ten seconds at 100 fps, a five-second loading screen (one long
        // "frame"), ten more seconds at 50 fps.
        let at = draw(&mut r, 0, 1000, 10.0);
        r.frames(&[((at + 5000) * MS, 5000.0)]);
        let end = draw(&mut r, at + 5000, 500, 20.0);
        assert_eq!(end, 25_000);
        let s = r.finish(
            UNIX_EPOCH + std::time::Duration::from_secs(25),
            Machine::default(),
        );
        assert_eq!(s.frames, 1500);
        assert!((s.played - 20.0).abs() < 0.01, "{}", s.played);
        assert!((s.fps - 75.0).abs() < 0.01);
        assert!((s.longest_ms - 20.0).abs() < 0.01);
        assert!((s.median_ms - 10.0).abs() < 0.3, "{}", s.median_ms);
        assert!((s.low1_ms - 20.0).abs() < 0.5, "{}", s.low1_ms);
        assert_eq!((s.began, s.ended), (0, 25));
        // A second a slice: 100 fps, then nothing drawn, then 50 fps.
        assert_eq!(s.timeline.secs, 1);
        assert_eq!(s.timeline.fps.len(), 26);
        assert!((s.timeline.fps[3] - 100.0).abs() < 1.1);
        assert_eq!(s.timeline.fps[12], 0.0);
        assert!((s.timeline.fps[20] - 50.0).abs() < 1.1);
        assert!((s.timeline.worst_ms[20] - 20.0).abs() < 0.01);
        // The last slice holds the one frame the recording ended on: its
        // pace is that frame's, not one frame a second.
        assert!(
            (s.timeline.fps[25] - 50.0).abs() < 0.01,
            "{:?}",
            s.timeline.fps
        );
    }

    #[test]
    fn nothing_counts_while_the_game_is_not_in_front() {
        let mut r = recording();
        let at = draw(&mut r, 0, 500, 10.0);
        r.pause(true);
        // In the background it draws at 20 fps.
        let at = draw(&mut r, at, 100, 50.0);
        r.reading(
            at * MS,
            &Reading {
                secs: 1.0,
                cpu: 90.0,
                ..Default::default()
            },
        );
        r.pause(false);
        draw(&mut r, at, 500, 10.0);
        let live = r.live();
        assert_eq!((live.frames, live.stutters), (1000, 0));
        assert!((live.played - 10.0).abs() < 0.01);
        // The time away is part of the session's length all the same.
        assert!((live.secs - 15.0).abs() < 0.01, "{}", live.secs);
        let s = r.finish(UNIX_EPOCH, Machine::default());
        assert_eq!(s.during.cpu_max, 0.0);
        assert!((s.fps - 100.0).abs() < 0.01);
    }

    #[test]
    fn a_session_ends_with_its_last_frame_not_with_the_wait_after_it() {
        let mut r = recording();
        // Ten seconds of play; then the game leaves the front and the
        // recording is ended five minutes later.
        let at = draw(&mut r, 0, 1000, 10.0);
        r.pause(true);
        for sec in 1..=300 {
            r.reading(
                (at + sec * 1000) * MS,
                &Reading {
                    secs: 1.0,
                    cpu: 5.0,
                    ..Default::default()
                },
            );
        }
        assert!((r.secs() - 310.0).abs() < 0.01);
        let s = r.finish(
            UNIX_EPOCH + std::time::Duration::from_secs(310),
            Machine::default(),
        );
        // The last frame came at exactly ten seconds: the eleventh second.
        assert_eq!((s.began, s.ended), (0, 11));
        assert_eq!(s.timeline.secs, 1);
        assert_eq!(s.timeline.fps.len(), 11);
        assert!(
            s.timeline.fps[..10]
                .iter()
                .all(|&fps| (fps - 100.0).abs() < 0.01)
        );
    }

    #[test]
    fn a_long_session_is_kept_in_longer_slices() {
        let mut r = recording();
        // Three hours: one frame a second is enough to make the seconds.
        let frames: Vec<(i64, f32)> = (1..=10_800).map(|s| (s * 1000 * MS, 1000.0)).collect();
        r.frames(&frames);
        let s = r.finish(UNIX_EPOCH, Machine::default());
        assert_eq!(s.timeline.secs, 20);
        assert!(s.timeline.fps.len() <= MAX_SLICES);
        assert_eq!(s.timeline.fps.len(), s.timeline.cpu.len());
        assert!((s.timeline.fps[100] - 1.0).abs() < 0.06);
    }

    #[test]
    fn readings_add_up_by_the_time_they_cover() {
        let mut r = recording();
        draw(&mut r, 0, 400, 10.0);
        let chrome: Arc<str> = "chrome.exe".into();
        let idle: Arc<str> = "updater.exe".into();
        let driver: Arc<str> = "nvlddmkm.sys".into();
        let first = [(chrome.clone(), 4.0), (idle.clone(), 0.05)];
        let spikes = [(driver.clone(), 180.0)];
        r.reading(
            1000 * MS,
            &Reading {
                secs: 1.0,
                cpu: 20.0,
                gpu: 60.0,
                gpu_temp: Some(64.0),
                vram_used: 6 << 30,
                vram_total: 24 << 30,
                own_cpu: 8.0,
                own_memory: 3 << 30,
                background: &first,
                drivers: &spikes,
                ..Default::default()
            },
        );
        let second = [(chrome.clone(), 1.0)];
        let spikes = [(driver, 420.0)];
        r.reading(
            4000 * MS,
            &Reading {
                secs: 3.0,
                cpu: 40.0,
                gpu: 100.0,
                gpu_temp: Some(71.0),
                vram_used: 9 << 30,
                vram_total: 24 << 30,
                own_cpu: 12.0,
                own_spilled: 1 << 30,
                background: &second,
                drivers: &spikes,
                ..Default::default()
            },
        );
        let s = r.finish(UNIX_EPOCH, Machine::default());
        let d = &s.during;
        assert!((d.cpu_avg - 35.0).abs() < 0.01 && d.cpu_max == 40.0);
        assert!((d.gpu_avg - 90.0).abs() < 0.01);
        assert!((d.own_cpu_avg - 11.0).abs() < 0.01);
        assert_eq!(d.gpu_temp_max, Some(71.0));
        assert_eq!((d.vram_peak, d.spilled_peak), (9 << 30, 1 << 30));
        // 4 % for a second and 1 % for three; the one that did next to
        // nothing is left out.
        assert_eq!(d.background.len(), 1);
        assert!((d.background[0].cpu - 1.75).abs() < 0.01);
        assert_eq!(
            d.drivers,
            vec![DriverPeak {
                driver: "nvlddmkm.sys".into(),
                highest_us: 420.0
            }]
        );
        // The second reading covers three seconds of the timeline.
        assert_eq!(&s.timeline.cpu[..5], &[0, 20, 40, 40, 40]);
        assert_eq!(s.timeline.gpu[4], 100);
    }

    #[test]
    fn energy_is_what_the_meters_read_while_it_played() {
        let mut r = recording();
        draw(&mut r, 0, 400, 10.0);
        let read = |r: &mut Recording, at_ms: i64, secs: f32, cpu_w, gpu_w| {
            r.reading(
                at_ms * MS,
                &Reading {
                    secs,
                    cpu_w,
                    gpu_w,
                    ..Default::default()
                },
            );
        };
        // No meter answered yet in the first second.
        read(&mut r, 1000, 1.0, None, None);
        read(&mut r, 2000, 1.0, Some(90.0), Some(200.0));
        read(&mut r, 4000, 2.0, Some(120.0), Some(260.0));
        // Not in front: what is drawn meanwhile is not the game's.
        r.pause(true);
        read(&mut r, 9000, 5.0, Some(60.0), Some(40.0));
        r.pause(false);
        let e = r.finish(UNIX_EPOCH, Machine::default()).during.energy;
        assert!((e.cpu_secs - 3.0).abs() < 1e-4 && (e.gpu_secs - 3.0).abs() < 1e-4);
        // 90 W for a second and 120 W for two; 200 W and 260 W.
        assert!((e.cpu_wh - 330.0 / 3600.0).abs() < 1e-5);
        assert!((e.gpu_wh - 720.0 / 3600.0).abs() < 1e-5);
        assert!((e.cpu_watts().unwrap() - 110.0).abs() < 0.01);
        assert!((e.gpu_watts().unwrap() - 240.0).abs() < 0.01);
        assert!((e.watts().unwrap() - 350.0).abs() < 0.01);
        assert_eq!(
            e.sentence().unwrap(),
            "0.3 Wh for the processor and the graphics card: 110 W and 240 W on average. The \
             rest of the PC is not measured."
        );

        // A card that does not say what it draws is said to be left out.
        let only = Energy {
            cpu_wh: 54.0,
            cpu_secs: 1800.0,
            ..Default::default()
        };
        assert_eq!(
            only.sentence().unwrap(),
            "54 Wh for the processor, 108 W on average. The graphics card does not say what \
             it draws, and the rest of the PC is not measured."
        );
        assert_eq!(Energy::default().sentence(), None);
        assert_eq!(Energy::default().watts(), None);
        assert_eq!(
            (energy(0.44), energy(212.4), energy(1240.0)),
            ("0.4 Wh".into(), "212 Wh".into(), "1.24 kWh".into())
        );
        // A session kept before energy was read still opens.
        let old: During = serde_json::from_str(
            r#"{"cpu_avg":1.0,"cpu_max":2.0,"gpu_avg":3.0,"gpu_max":4.0,"gpu_temp_max":null,
               "cpu_temp_max":null,"vram_peak":0,"vram_total":0,"spilled_peak":0,
               "memory_peak":0,"memory_total":0,"own_cpu_avg":0.0,"own_memory_peak":0,
               "background":[],"drivers":[]}"#,
        )
        .unwrap();
        assert_eq!(old.energy, Energy::default());
        assert!(!serde_json::to_string(&old).unwrap().contains("energy"));
    }

    #[test]
    fn stutters_at_equal_intervals_keep_a_beat() {
        let on_beat: Vec<f32> = (0..9).map(|i| 3.0 + i as f32 * 5.47).collect();
        let p = pattern(&on_beat).expect("a beat");
        assert!((p.every_secs - 5.47).abs() < 0.01);
        assert_eq!((p.kept, p.of), (9, 9));
        // One missed, and two others in between: still the same beat.
        let mut ragged: Vec<f32> = on_beat.clone();
        ragged.remove(4);
        ragged.extend([7.1, 31.0]);
        ragged.sort_by(f32::total_cmp);
        let p = pattern(&ragged).expect("a beat with gaps");
        assert!((p.every_secs - 5.47).abs() < 0.02, "{}", p.every_secs);
        // Scattered ones keep none.
        let scattered = [1.0, 2.3, 9.9, 11.0, 30.5, 31.1, 47.0, 80.2, 81.9, 120.0];
        assert_eq!(pattern(&scattered), None);
        // Too few to tell, and a low frame rate is not a beat.
        assert_eq!(pattern(&[1.0, 6.0, 11.0, 16.0]), None);
        let fast: Vec<f32> = (0..50).map(|i| i as f32 * 0.1).collect();
        assert_eq!(pattern(&fast), None);
    }

    fn session_with_stutters() -> Session {
        let mut r = recording();
        r.traced(true, 0);
        draw(&mut r, 0, 12_000, 10.0);
        // Nine on a beat that the game itself computed through, two it
        // waited through, one not weighed.
        for i in 0..9 {
            let at = (3_000 + i * 5_470) * MS;
            r.stutter(
                at,
                34.0 + i as f32,
                8.0,
                Moment::default(),
                Vec::new(),
                Some(own("game.exe", 26.0 + i as f32)),
            );
        }
        let waited = Evidence {
            frame_ms: 50.0,
            typical_ms: 8.0,
            own_ms: 4.0,
            own_usual_ms: 4.0,
            ..Default::default()
        };
        let busy_card = Moment {
            gpu: 99.0,
            ..Default::default()
        };
        r.stutter(
            70_000 * MS,
            50.0,
            8.0,
            busy_card,
            Vec::new(),
            Some(waited.clone()),
        );
        r.stutter(90_000 * MS, 50.0, 8.0, busy_card, Vec::new(), Some(waited));
        r.stutter(100_000 * MS, 30.0, 8.0, Moment::default(), Vec::new(), None);
        r.finish(
            UNIX_EPOCH + std::time::Duration::from_secs(120),
            Machine {
                os: "Windows 11 Pro 25H2 (build 26200.1)".into(),
                cpu: "A processor".into(),
                gpu: "A card".into(),
                gpu_driver: "32.0.15.7283".into(),
                memory: 64 << 30,
            },
        )
    }

    #[test]
    fn stutters_are_grouped_by_cause_and_the_commonest_leads_the_verdict() {
        let s = session_with_stutters();
        assert_eq!(s.stutter_count, 12);
        let groups = s.causes();
        assert_eq!(groups.len(), 3);
        assert_eq!(groups[0].title, "Its own work on another thread (game.exe)");
        assert_eq!(groups[0].count, 9);
        // The middle one of 26..=34 ms of work.
        assert!((groups[0].late_ms - 30.0).abs() < 0.01);
        let beat = groups[0].pattern.expect("on a beat");
        assert!((beat.every_secs - 5.47).abs() < 0.01);
        assert_eq!(groups[1].title, "Waiting, graphics card at its limit");
        assert_eq!(
            groups[1].example,
            Cause::Waited {
                on: Wait::Graphics(99.0)
            }
        );
        assert_eq!(groups[2].title, "Not sampled");

        let verdict = s.verdict();
        assert!(
            verdict[0].starts_with("100 fps on average over 2 min; 1 % low "),
            "{}",
            verdict[0]
        );
        assert!((s.low1_fps() - 100.0).abs() < 2.5 && (s.low01_fps() - 100.0).abs() < 2.5);
        assert_eq!(
            verdict[1],
            "12 stutters, 6.0 a minute; the longest frame took 10 ms."
        );
        assert!(
            verdict[2].starts_with("9 of 12, every 5.5 s: The program's own work: its thread 31"),
            "{}",
            verdict[2]
        );
        assert!(
            verdict[3].starts_with("2 of 12: It waited"),
            "{}",
            verdict[3]
        );
        assert_eq!(verdict.len(), 4, "{verdict:?}");

        let summary = s.summary();
        assert_eq!(
            summary.cause.as_deref(),
            Some("Its own work on another thread (game.exe)")
        );
        assert!((summary.every_secs.unwrap() - 5.47).abs() < 0.01);
        assert_eq!(summary.stutters, 12);
    }

    #[test]
    fn a_session_without_samples_says_so_instead_of_guessing() {
        let mut r = recording();
        draw(&mut r, 0, 6000, 10.0);
        r.stutter(5000 * MS, 40.0, 10.0, Moment::default(), Vec::new(), None);
        let s = r.finish(UNIX_EPOCH, Machine::default());
        let verdict = s.verdict();
        assert_eq!(
            verdict[1],
            "1 stutter, 1.0 a minute; the longest frame took 10 ms."
        );
        assert!(verdict[2].starts_with("The processors were not sampled"));
        assert_eq!(s.summary().cause, None);
        let none = recording().finish(UNIX_EPOCH, Machine::default());
        assert_eq!(none.verdict(), vec!["No frames were recorded.".to_string()]);
    }

    #[test]
    fn two_sessions_are_compared_by_their_numbers_and_their_machines() {
        let now = session_with_stutters().summary();
        let mut before = now.clone();
        before.fps = 125.0;
        before.low1_ms = 8.0;
        before.stutters = 2;
        before.machine.gpu_driver = "32.0.15.6614".into();
        before.window = Some(Window {
            refresh_hz: 144,
            width: 2560,
            height: 1440,
            fullscreen: true,
            ..Default::default()
        });
        let mut now_drawn = now.clone();
        now_drawn.low1_ms = 10.0;
        now_drawn.window = Some(Window {
            refresh_hz: 240,
            width: 2560,
            height: 1440,
            fullscreen: true,
            ..Default::default()
        });
        let lines = compare(&now_drawn, &before);
        assert_eq!(lines[0], "Average 100 fps, 125 before (-20 %)");
        assert_eq!(lines[1], "1 % low 100 fps, 125 before (-20 %)");
        assert_eq!(lines[2], "Stutters 6.0 a minute, 1.0 before");
        assert_eq!(
            lines[3],
            "The graphics driver changed: 32.0.15.7283 now, 32.0.15.6614 before"
        );
        assert_eq!(
            lines[4],
            "Drawn at 2560 x 1440 at 240 Hz, 2560 x 1440 at 144 Hz before"
        );
        assert_eq!(lines.len(), 5);
        assert!(changed(&now.machine, &now.machine).is_empty());
    }

    /// What a collector hands a run at one refresh.
    struct Refresh {
        frames: FrameStats,
        system: SystemStats,
        processes: Vec<ProcessInfo>,
    }

    /// A refresh a second long that ends at `now_ms`, in which the game
    /// drew at 100 fps on its swap chain 0xa.
    fn refresh(now_ms: i64) -> Refresh {
        let key = target().key;
        let mut game = ProcessInfo::blank(key, 0, "game.exe".into());
        game.cpu = 6.0;
        let mut other = ProcessInfo::blank(
            ProcKey {
                pid: 9,
                create_time: 0,
            },
            0,
            "other.exe".into(),
        );
        other.cpu = 2.0;
        Refresh {
            frames: FrameStats {
                recorded: Some(crate::frames::Recorded {
                    pid: key.pid,
                    chain: 0xa,
                    // The last of them a moment before the refresh.
                    frames: (1..=100)
                        .map(|i| ((now_ms - 1000 + i * 10) * MS - 1, 10.0))
                        .collect(),
                }),
                ticks_per_ms: MS as f64,
                now_ticks: now_ms * MS,
                ..Default::default()
            },
            system: SystemStats::default(),
            processes: vec![game, other],
        }
    }

    fn stutter(at_ms: i64, chain: u64) -> crate::frames::Stutter {
        crate::frames::Stutter {
            pid: 7,
            name: "game.exe".into(),
            at: UNIX_EPOCH,
            frame_ms: 80.0,
            typical_ms: 10.0,
            end_ticks: at_ms * MS,
            presenter: 70,
            chain,
            evidence: None,
        }
    }

    #[test]
    fn a_run_counts_the_sound_that_dropped_out_where_the_game_played() {
        use crate::audio::{AudioStats, Dropout};
        let dir = std::env::temp_dir().join(format!("anabolic-run-sound-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut asked = target();
        asked.started = Started::Asked;
        let mut run = Run::unsampled(asked, dir.clone(), None);
        let dropout = |at_ms: i64, kind: DropoutKind, programs: &[u32]| Dropout {
            at: UNIX_EPOCH,
            ticks: at_ms * MS,
            kind,
            capture: kind == DropoutKind::RecorderLate,
            ms: Some(40.0),
            more: false,
            what: "",
            programs: programs
                .iter()
                .map(|&pid| (pid, Arc::from("x.exe")))
                .collect(),
        };
        let observe = |run: &mut Run, now_ms: i64, seq: u64, heard: &[Dropout], count: u64| {
            let mut r = refresh(now_ms);
            r.system.audio = Some(Arc::new(AudioStats {
                dropouts: heard.to_vec(),
                count,
                ..Default::default()
            }));
            run.observe(&mut r.frames, &r.system, &r.processes, seq, 1.0);
        };
        let late = DropoutKind::ProgramLate;
        // The listener was on before the recording: what it heard then is
        // not the session's.
        let mut heard = vec![dropout(500, late, &[7])];
        observe(&mut run, 1000, 1, &heard, 1);
        assert_eq!(run.live().sound, 0);
        // The game's with nothing else playing, one with another program
        // playing too, another program's alone, a recording's, the device's.
        heard.extend([
            dropout(1200, late, &[7]),
            dropout(1300, late, &[7, 9]),
            dropout(1400, late, &[9]),
            dropout(1500, DropoutKind::RecorderLate, &[7]),
            dropout(1600, DropoutKind::Device, &[9]),
        ]);
        observe(&mut run, 2000, 2, &heard, 6);
        assert_eq!(run.live().sound, 3);
        // Listed still at the next refresh, with one more: each counts once.
        heard.push(dropout(2500, late, &[7]));
        observe(&mut run, 3000, 3, &heard, 7);
        assert_eq!(run.live().sound, 4);
        // The listener began anew, and its count with it.
        observe(&mut run, 4000, 4, &[dropout(3500, late, &[7])], 1);
        observe(&mut run, 5000, 5, &[dropout(3500, late, &[7])], 1);
        assert_eq!(run.live().sound, 5);
        let entry = run.finish().unwrap().expect("a session worth keeping");
        let session = Store::new(&dir).load(&entry.id).unwrap();
        assert_eq!(
            session.sound,
            Sound {
                dropouts: 5,
                longest_ms: 40.0,
                with_stutters: 0,
                device: 1,
                alone: 3,
            }
        );
        assert!(
            session
                .verdict()
                .iter()
                .any(|line| line.starts_with("Sound dropped out 5 times while it played")),
            "{:?}",
            session.verdict()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_run_takes_in_what_each_refresh_brings_and_keeps_the_session() {
        let dir = std::env::temp_dir().join(format!("anabolic-run-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut asked = target();
        asked.started = Started::Asked;
        let mut run = Run::unsampled(asked, dir.clone(), Some("a test".into()));
        let observe = |run: &mut Run, r: &mut Refresh, seq: u64| {
            run.observe(&mut r.frames, &r.system, &r.processes, seq, 1.0);
        };
        // The first refresh: a stutter from before the recording is listed
        // by the frame trace, and is not this session's.
        let mut first = refresh(1000);
        first.frames.stutters.push(stutter(400, 0xa));
        observe(&mut run, &mut first, 1);
        assert_eq!(run.live().stutters, 0);
        assert_eq!(run.live().frames, 0, "frames from before it began");
        // Then one of the game's, one on another swap chain (a page shown
        // beside the game), and the old one still listed.
        let mut second = refresh(2000);
        second.frames.stutters = vec![stutter(400, 0xa), stutter(1500, 0xa), stutter(1700, 0xb)];
        observe(&mut run, &mut second, 2);
        let live = run.live();
        assert_eq!((live.frames, live.stutters), (100, 1));
        assert!(
            (live.recent[0].at - 0.5).abs() < 0.01,
            "{}",
            live.recent[0].at
        );
        assert_eq!(live.unsampled.as_deref(), Some("a test"));
        // Not counted twice at the next refresh.
        let mut third = refresh(3000);
        third.frames.stutters = second.frames.stutters.clone();
        observe(&mut run, &mut third, 3);
        assert_eq!(run.live().stutters, 1);
        // While it is not in front nothing counts, stutters included.
        run.pause(true);
        let mut fourth = refresh(4000);
        fourth.frames.stutters.push(stutter(3500, 0xa));
        observe(&mut run, &mut fourth, 4);
        run.pause(false);
        let mut fifth = refresh(5000);
        fifth.frames.stutters = vec![stutter(3500, 0xa), stutter(4500, 0xa)];
        observe(&mut run, &mut fifth, 5);
        let live = run.live();
        assert_eq!((live.frames, live.stutters), (300, 2));
        assert!(!run.over());
        // The game exits.
        let mut last = refresh(6000);
        last.processes.remove(0);
        observe(&mut run, &mut last, 6);
        assert!(run.over());
        let entry = run.finish().unwrap().expect("a session worth keeping");
        assert_eq!(entry.summary.stutters, 2);
        assert_eq!(entry.summary.program, "game.exe");
        let session = Store::new(&dir).load(&entry.id).unwrap();
        assert_eq!(session.frames, 300);
        assert!((session.fps - 100.0).abs() < 0.5);
        assert!(!session.sampled);
        assert_eq!(
            session.notes,
            [
                "The processors were not sampled: a test.",
                "The program exited."
            ]
        );
        // The other program's share is its average over the readings.
        assert_eq!(session.during.background[0].name, "other.exe");
        assert!((session.during.background[0].cpu - 2.0).abs() < 0.01);
        assert!((session.during.own_cpu_avg - 6.0).abs() < 0.01);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sound_that_dropped_out_is_set_against_the_stutters() {
        let mut r = recording();
        r.traced(true, 0);
        draw(&mut r, 0, 12_000, 10.0);
        // A frame of 200 ms that ended five seconds in, and one of 40 ms.
        r.stutter(5_000 * MS, 200.0, 10.0, Moment::default(), Vec::new(), None);
        r.stutter(9_000 * MS, 40.0, 10.0, Moment::default(), Vec::new(), None);
        // While the long frame was being drawn, with nothing else playing;
        // 0.4 s after the second; far from both; and the device's own.
        r.dropout(4_850 * MS, Some(230.0), false, true);
        r.dropout(9_400 * MS, Some(30.0), false, false);
        r.dropout(7_000 * MS, None, false, false);
        r.dropout(11_000 * MS, Some(12.0), true, false);
        // From before the recording, and while nothing counts: passed by.
        r.dropout(-5 * MS, Some(500.0), false, true);
        r.pause(true);
        r.dropout(11_500 * MS, Some(900.0), false, true);
        r.pause(false);
        assert_eq!(r.live().sound, 4);
        let s = r.finish(
            UNIX_EPOCH + std::time::Duration::from_secs(12),
            Machine::default(),
        );
        assert_eq!(
            s.sound,
            Sound {
                dropouts: 4,
                longest_ms: 230.0,
                with_stutters: 2,
                device: 1,
                alone: 1,
            }
        );
        assert_eq!(
            s.verdict().last().map(String::as_str),
            Some(
                "Sound dropped out 4 times while it played, the longest for 230 ms; 2 of them \
                 within half a second of a stutter. In 2 of them other programs were playing \
                 sound too, and Windows does not say whose stream ran dry. In one of them the \
                 sound device's own stream broke, which carries every program's sound."
            )
        );
        // Kept with the session, and read back; a session without any is
        // written as it always was.
        let text = serde_json::to_string(&s).unwrap();
        assert!(text.contains("\"sound\":{\"dropouts\":4,"));
        assert_eq!(
            serde_json::from_str::<Session>(&text).unwrap().sound,
            s.sound
        );
        let quiet = Session {
            sound: Sound::default(),
            ..s.clone()
        };
        let text = serde_json::to_string(&quiet).unwrap();
        assert!(!text.contains("\"sound\""));
        assert_eq!(serde_json::from_str::<Session>(&text).unwrap(), quiet);
        assert_eq!(quiet.verdict().len(), s.verdict().len() - 1);

        let said = |sound: Sound| sound.sentence().unwrap_or_default();
        assert_eq!(said(Sound::default()), "");
        assert_eq!(
            said(Sound {
                dropouts: 1,
                longest_ms: 230.0,
                with_stutters: 1,
                device: 0,
                alone: 1,
            }),
            "Its sound dropped out once, for 230 ms; within half a second of a stutter."
        );
        assert_eq!(
            said(Sound {
                dropouts: 3,
                alone: 3,
                ..Default::default()
            }),
            "Its sound dropped out 3 times."
        );
        assert_eq!(
            said(Sound {
                dropouts: 2,
                longest_ms: 2000.0,
                device: 2,
                ..Default::default()
            }),
            "Sound dropped out 2 times while it played, the longest for 2000 ms. The sound \
             device's own stream broke, which carries every program's sound."
        );
        assert_eq!(
            said(Sound {
                dropouts: 2,
                longest_ms: 40.0,
                ..Default::default()
            }),
            "Sound dropped out 2 times while it played, the longest for 40 ms. Other programs \
             were playing sound too, and Windows does not say whose stream ran dry."
        );
    }

    #[test]
    fn a_recording_too_short_to_say_anything_is_not_kept() {
        let dir = std::env::temp_dir().join(format!("anabolic-run-short-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut run = Run::unsampled(target(), dir.clone(), None);
        for seq in 1..=5 {
            let mut r = refresh(seq as i64 * 1000);
            run.observe(&mut r.frames, &r.system, &r.processes, seq, 1.0);
        }
        // Four seconds of a game that came to the front by itself.
        assert_eq!(run.finish().unwrap(), None);
        assert!(!dir.exists());
    }

    #[test]
    fn sessions_are_kept_listed_and_read_back_whole() {
        let dir = std::env::temp_dir().join(format!("anabolic-sessions-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Store::new(&dir);
        assert!(store.list().is_empty());
        let mut first = session_with_stutters();
        first.began = 1_700_000_000;
        first.ended = first.began + 120;
        let mut second = first.clone();
        second.program = "other game: remastered.exe".into();
        second.began += 3600;
        let a = store.save(&first).unwrap();
        let b = store.save(&second).unwrap();
        // The same start again gets a name of its own.
        let c = store.save(&first).unwrap();
        assert_eq!(a, "01700000000-game.exe");
        assert_eq!(b, "01700003600-other_game__remastered.exe");
        assert_eq!(c, "01700000000-game.exe-2");
        let list = store.list();
        assert_eq!(
            list.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
            [&b, &c, &a]
        );
        assert_eq!(list[0].summary, second.summary());
        assert_eq!(store.load(&a).unwrap(), first);
        assert_eq!(store.load(&b).unwrap(), second);
        // Nothing outside the folder is an id.
        assert!(store.load("..\\..\\secrets").is_err());
        assert!(store.load("").is_err());
        store.delete(&c);
        assert_eq!(store.list().len(), 2);
        // A file cut short is not listed, and says so when asked for.
        std::fs::write(dir.join("00000000001-torn.json"), "{\"version\":1").unwrap();
        assert_eq!(store.list().len(), 2);
        assert!(store.load("00000000001-torn").is_err());
        let text = first.text("2023-11-14 22:13", &[second.summary()]);
        assert!(
            text.starts_with("game.exe, 2023-11-14 22:13, 2 min\n"),
            "{text}"
        );
        assert!(text.contains("\nStutters by cause\n- 9 x Its own work on another thread (game.exe) (about 30 ms late, every 5.5 s)\n"));
        assert!(text.contains("\nThe machine\n- Windows 11 Pro 25H2 (build 26200.1)\n- A processor, 64 GB of memory\n- A card, driver 32.0.15.7283\n"));
        assert!(
            text.contains(
                "\nAgainst the session before\n- Average 100 fps, 100 before (the same)\n"
            )
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_the_newest_sessions_are_kept() {
        let dir =
            std::env::temp_dir().join(format!("anabolic-sessions-kept-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Store::new(&dir);
        let mut s = recording().finish(UNIX_EPOCH, Machine::default());
        for i in 0..KEPT as u64 + 3 {
            s.began = 1_000 + i;
            store.save(&s).unwrap();
        }
        let list = store.list();
        assert_eq!(list.len(), KEPT);
        assert_eq!(list[0].summary.began, 1_000 + KEPT as u64 + 2);
        assert_eq!(list[KEPT - 1].summary.began, 1_003);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn spans_read_as_one_would_say_them() {
        assert_eq!(span(38.4), "38 s");
        assert_eq!(span(120.0), "2 min");
        assert_eq!(span(2520.0), "42 min");
        assert_eq!(span(3900.0), "1 h 05 min");
    }
}
