// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! Sound that dropped out, as Windows' audio engine saw it.
//!
//! The engine comes for every program's sound once a period (10 ms) and
//! mixes what it finds. It writes a glitch event when a stream had nothing
//! for it, when recorded sound was not taken in time, and when the
//! device's own stream broke. Nothing is written while all is well, so
//! listening costs nothing.
//!
//! An event names the stream by its address in the engine, not the program
//! whose it is: the programs playing sound at that moment are read beside
//! them, as the audio service lists them. And an empty stream is not always
//! a dropout. Some programs keep a stream running with nothing in it, and a
//! stream is empty for a moment where its sound begins or ends: those are
//! told apart here and not counted.

// What puts the events together is plain arithmetic and is tested
// everywhere; only Windows has an engine to feed it.
#![cfg_attr(not(windows), allow(dead_code))]

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::SystemTime;

#[cfg(windows)]
#[path = "windows/audio.rs"]
mod imp;
#[cfg(windows)]
pub use imp::AudioTracer;
#[cfg(windows)]
pub(crate) use imp::endpoints;

/// Nothing to listen to where the engine is not Windows'.
#[cfg(not(windows))]
pub struct AudioTracer;

#[cfg(not(windows))]
impl AudioTracer {
    pub fn start() -> Result<Self, String> {
        Err("Sound dropouts are read from Windows' audio engine".into())
    }

    pub fn take(&mut self, _name_of: impl Fn(u32) -> Option<Arc<str>>) -> AudioStats {
        AudioStats::default()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropoutKind {
    /// A program's stream had nothing in it when the engine came: the
    /// program was late with its sound.
    ProgramLate,
    /// Recorded sound did not reach the program recording it.
    RecorderLate,
    /// The device's own stream broke: the engine or the driver did not
    /// keep up, and every program's sound is in it.
    Device,
}

impl DropoutKind {
    /// A word for it that stays the same, for other programs to read.
    pub fn key(self) -> &'static str {
        match self {
            DropoutKind::ProgramLate => "program_late",
            DropoutKind::RecorderLate => "recorder_late",
            DropoutKind::Device => "device",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Dropout {
    /// When it began: by the clock on the wall, and on the counter the
    /// frame trace's times are on.
    pub at: SystemTime,
    pub ticks: i64,
    pub kind: DropoutKind,
    /// Of sound being recorded, not played.
    pub capture: bool,
    /// How long it went on, ms; None where one event is all Windows wrote.
    pub ms: Option<f32>,
    /// It went on past `ms`.
    pub more: bool,
    /// What the engine saw, in words.
    pub what: &'static str,
    /// The programs playing sound when it happened (recording it, for a
    /// recording's trouble), by pid and name: the one whose stream it was
    /// is among them. One program when the event itself says whose.
    pub programs: Vec<(u32, Arc<str>)>,
}

#[derive(Clone, Debug, Default)]
pub struct AudioStats {
    /// The latest, newest last.
    pub dropouts: Vec<Dropout>,
    /// How many there were since listening began: `dropouts` are the last
    /// of them.
    pub count: u64,
    /// Streams left running unused: empty, or never read, every time the
    /// engine comes. That is no dropout.
    pub idle_streams: usize,
    /// Found while a program began or stopped playing: most likely the
    /// edge of its sound, and not counted.
    pub at_an_edge: u32,
    /// The programs playing sound now.
    pub playing: Vec<Arc<str>>,
    /// Events the session dropped so far.
    pub lost_events: u32,
}

/// The engine's glitch events, by their ids in Microsoft-Windows-Audio.
pub(crate) const FIRST: u16 = 26;
pub(crate) const LAST: u16 = 49;
/// A stream that had nothing when the engine came for it.
pub(crate) const STARVED: u16 = 33;
/// Recorded sound dropped: the program had not taken what came before.
const NOT_TAKEN: u16 = 34;
/// Marks the end of a glitch another event began.
const GLITCH_ENDED: u16 = 41;

/// What kind of trouble an event is, and what the engine saw. None for one
/// that is not a glitch of its own.
pub(crate) fn kind_of(id: u16) -> Option<(DropoutKind, &'static str)> {
    use DropoutKind::*;
    Some(match id {
        26 => (Device, "Playback broke, as the engine's monitor heard it"),
        27 => (Device, "Recording broke, as the engine's monitor heard it"),
        28 => (Device, "The format converter met an infinite value"),
        29 => (RecorderLate, "A recording program found no sound waiting"),
        30 => (
            RecorderLate,
            "A recording program got a piece of the wrong size",
        ),
        31 => (
            ProgramLate,
            "The engine read past what the program had written",
        ),
        32 => (ProgramLate, "The program wrote over sound not yet played"),
        33 => (
            ProgramLate,
            "A program's stream was empty when the engine came",
        ),
        34 => (
            RecorderLate,
            "Recorded sound dropped: the program had not taken it",
        ),
        35 => (
            RecorderLate,
            "Recorded sound overwritten before the program read it",
        ),
        36 => (Device, "Device stream: no packet outstanding"),
        37 => (Device, "Device stream: the driver took too long to answer"),
        38 => (Device, "Device stream: a buffer completed out of turn"),
        39 => (Device, "Device stream: the last buffer was missing"),
        40 => (Device, "Device stream: buffers out of order"),
        42 => (
            Device,
            "Recording device: its position ran ahead of the hardware's",
        ),
        43 => (Device, "Recording device: its position fell too far behind"),
        44 => (
            Device,
            "Playback device: written past the end of its buffer",
        ),
        45 => (Device, "Recording device: read ahead of what was recorded"),
        46 => (Device, "Recording device: fell behind what was recorded"),
        47 => (Device, "The recording device was not read in time"),
        48 => (Device, "The playback device ran out of sound"),
        49 => (Device, "Playback device: wrong buffer count"),
        _ => return None,
    })
}

/// Whether an event is of sound being recorded.
pub(crate) fn capture_side(id: u16) -> bool {
    matches!(id, 27 | 29 | 30 | 34 | 35 | 42 | 43 | 45 | 46 | 47)
}

/// Whether an event is written by the program itself (its process is the
/// one that glitched), not by the engine.
pub(crate) fn by_the_program(id: u16) -> bool {
    (29..=32).contains(&id)
}

/// Written once each period for as long as a program is behind: a run of n
/// went on for n periods, and a run without end is a stream left unused.
fn each_period(id: u16) -> bool {
    matches!(id, STARVED | NOT_TAKEN)
}

/// Events of one kind about one stream closer together than this are one
/// glitch going on.
const GAP_MS: f64 = 50.0;
/// The engine's period.
const PERIOD_MS: f64 = 10.0;
/// A stream behind for longer than this is not dropping out: its program
/// has left it running unused. A device's trouble is said at this length,
/// however long it goes on.
const LONG_MS: f64 = 2000.0;
/// A trace hands its events over up to a second late, and not in the order
/// they were written (each processor's come by themselves): events are put
/// in order once this long has passed without more of their run.
const SETTLE_MS: f64 = 2500.0;
/// How long a stream found unused stays so without a word from it: a day.
/// A program that feeds its stream only while it has something to play is
/// empty between its sounds, for a moment as well as for long, and may
/// play for hours in between. What is lost is a real dropout of a stream
/// that was once left unused; what is spared is a dropout said at every
/// pause of such a program.
const FORGET_MS: f64 = 86_400_000.0;
/// The streams remembered as unused, at the most.
const UNUSED: usize = 256;
/// A stream behind this soon after listening began was behind before: for
/// how long is not known, and a stream caught empty at a chosen moment is
/// far more likely one left unused than one dropping out just then.
const BEFORE_MS: f64 = 200.0;
/// Events of one kind about one stream kept waiting to be put in order.
/// More than this without being asked is a flood, and taken for a long run.
const WAITING: usize = 4096;

/// The events of one kind about one stream that are not put together yet.
#[derive(Default)]
struct Heard {
    /// When each was written, in the order they arrived.
    times: Vec<i64>,
    /// The process that wrote the last, for events a program writes itself.
    pid: u32,
    /// A long run of them was said and goes on: up to here so far.
    long: Option<i64>,
    /// More arrived than are kept.
    flood: bool,
}

/// What a run of events came to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Found {
    pub id: u16,
    /// On the trace's clock.
    pub began: i64,
    pub ended: i64,
    pub ms: Option<f32>,
    /// It went on past `ms`.
    pub more: bool,
    /// Whose it was, where the event says (0 where not).
    pub pid: u32,
}

/// Puts the engine's events together: one each period while a glitch goes
/// on becomes one glitch with its length, and a stream that is always
/// behind becomes none. The order the events arrive in does not matter.
pub(crate) struct Runs {
    ticks_per_ms: f64,
    heard: HashMap<(u16, u64), Heard>,
    /// Streams found left unused, and when each was last heard.
    unused: HashMap<(u16, u64), i64>,
    /// When listening began, where that is known.
    since: Option<i64>,
}

impl Runs {
    pub fn new(ticks_per_ms: f64) -> Self {
        Self {
            ticks_per_ms: ticks_per_ms.max(1e-9),
            heard: HashMap::new(),
            unused: HashMap::new(),
            since: None,
        }
    }

    /// Listening began at `at`: what is behind right then was so before.
    pub fn listening_since(&mut self, at: i64) {
        self.since = Some(at);
    }

    fn ticks(&self, ms: f64) -> i64 {
        (ms * self.ticks_per_ms) as i64
    }

    /// Event `id` was written about `stream` at `at`, by process `pid`.
    pub fn event(&mut self, id: u16, stream: u64, at: i64, pid: u32) {
        if id == GLITCH_ENDED || kind_of(id).is_none() {
            return;
        }
        let key = (id, stream);
        if let Some(heard) = self.unused.get_mut(&key) {
            *heard = at.max(*heard);
            return;
        }
        let gap = self.ticks(GAP_MS);
        let heard = self.heard.entry(key).or_default();
        if by_the_program(id) {
            heard.pid = pid;
        }
        // More of a long run that was said already.
        if let Some(until) = heard.long
            && at <= until + gap
        {
            heard.long = Some(until.max(at));
            return;
        }
        if heard.times.len() < WAITING {
            heard.times.push(at);
        } else {
            heard.flood = true;
        }
    }

    /// What was found since the last call, oldest first. A run is taken
    /// for ended once nothing more of it has come for a while before `now`.
    pub fn take(&mut self, now: i64) -> Vec<Found> {
        let (gap, long, settle) = (
            self.ticks(GAP_MS),
            self.ticks(LONG_MS),
            self.ticks(SETTLE_MS),
        );
        let per_ms = self.ticks_per_ms;
        let before = self.since.map(|since| since + self.ticks(BEFORE_MS));
        let mut found = Vec::new();
        let mut unused = Vec::new();
        self.heard.retain(|&(id, stream), heard| {
            if heard.long.is_some_and(|until| now - until > settle) {
                heard.long = None;
            }
            let mut times = std::mem::take(&mut heard.times);
            times.sort_unstable();
            let flood = std::mem::take(&mut heard.flood);
            let mut from = 0;
            while from < times.len() {
                // One run: as far as the events follow each other closely.
                let mut to = from;
                while to + 1 < times.len() && times[to + 1] - times[to] <= gap {
                    to += 1;
                }
                let (began, ended) = (times[from], times[to]);
                if each_period(id) && before.is_some_and(|before| began <= before) {
                    // Behind already when listening began.
                    unused.push(((id, stream), times[times.len() - 1]));
                    return false;
                }
                if ended - began > long || (flood && to + 1 == times.len()) {
                    if each_period(id) {
                        // Left running unused: not a dropout, and neither
                        // is what it says from here on.
                        unused.push(((id, stream), ended));
                        return false;
                    }
                    // Said once, while it goes on.
                    found.push(Found {
                        id,
                        began,
                        ended,
                        ms: Some(LONG_MS as f32),
                        more: true,
                        pid: heard.pid,
                    });
                    heard.long = Some(ended);
                } else if now - ended > settle {
                    let span = (ended - began) as f64 / per_ms;
                    found.push(Found {
                        id,
                        began,
                        ended,
                        ms: if each_period(id) {
                            // One event each period it was behind.
                            Some((span + PERIOD_MS) as f32)
                        } else if to > from {
                            Some(span as f32)
                        } else {
                            None
                        },
                        more: false,
                        pid: heard.pid,
                    });
                } else {
                    // Still going on, for all that is known: looked at
                    // again with what comes next.
                    heard.times.extend_from_slice(&times[from..]);
                    break;
                }
                from = to + 1;
            }
            !heard.times.is_empty() || heard.long.is_some()
        });
        self.unused.extend(unused);
        let forget = self.ticks(FORGET_MS);
        self.unused.retain(|_, heard| now - *heard < forget);
        while self.unused.len() > UNUSED {
            // The one not heard for the longest goes.
            let Some(oldest) = self
                .unused
                .iter()
                .min_by_key(|(_, heard)| **heard)
                .map(|(key, _)| *key)
            else {
                break;
            };
            self.unused.remove(&oldest);
        }
        found.sort_by_key(|f| f.began);
        found
    }

    /// Streams left running unused, heard in the last seconds.
    pub fn unused(&self, now: i64) -> usize {
        let recent = self.ticks(SETTLE_MS * 2.0);
        self.unused
            .values()
            .filter(|heard| now - **heard < recent)
            .count()
    }
}

/// The programs with sound running at a moment of the trace's clock, by
/// pid (0: the sounds of Windows itself).
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Sample {
    pub at: i64,
    pub playing: Vec<u32>,
    pub recording: Vec<u32>,
}

impl Sample {
    fn of(&self, capture: bool) -> &[u32] {
        if capture {
            &self.recording
        } else {
            &self.playing
        }
    }
}

/// Whom a glitch found may be laid to.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Verdict {
    /// A dropout, among these programs' sound.
    Dropout(Vec<u32>),
    /// A program began or stopped playing around it: the edge of its
    /// sound, most likely.
    Edge,
}

/// Sets a glitch against who had sound running before it began and after
/// it ended. A program behind beside one that just began or stopped is not
/// counted: a stream is empty for a moment at both ends of a sound.
pub(crate) fn judge(found: &Found, samples: &VecDeque<Sample>) -> Verdict {
    if found.pid != 0 {
        return Verdict::Dropout(vec![found.pid]);
    }
    let capture = capture_side(found.id);
    let before = samples
        .iter()
        .rev()
        .find(|s| s.at <= found.began)
        .map(|s| s.of(capture));
    let after = samples
        .iter()
        .find(|s| s.at >= found.ended)
        .map(|s| s.of(capture));
    match (before, after) {
        (Some(before), Some(after)) => {
            if each_period(found.id) && before != after {
                return Verdict::Edge;
            }
            Verdict::Dropout(
                before
                    .iter()
                    .filter(|pid| after.contains(pid))
                    .copied()
                    .collect(),
            )
        }
        // Not watched long enough to know both sides of it.
        (None, Some(known)) | (Some(known), None) => Verdict::Dropout(known.to_vec()),
        (None, None) => Verdict::Dropout(Vec::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A clock of one tick a millisecond.
    fn runs() -> Runs {
        Runs::new(1.0)
    }

    #[test]
    fn events_each_period_are_one_dropout_with_its_length() {
        let mut r = runs();
        // As measured: a stream starved for 220 ms writes 23 events, 10 ms
        // apart.
        for i in 0..23 {
            r.event(STARVED, 0xA, 1000 + i * 10, 500);
        }
        // Not ended yet for all the trace knows: more may be on the way.
        assert!(r.take(1300).is_empty());
        let found = r.take(1220 + 2501);
        assert_eq!(found.len(), 1);
        assert_eq!((found[0].began, found[0].ended), (1000, 1220));
        assert_eq!((found[0].ms, found[0].more), (Some(230.0), false));
        // The engine wrote it, not the program: nobody is named by it.
        assert_eq!(found[0].pid, 0);
        // Said once.
        assert!(r.take(10_000).is_empty());
    }

    #[test]
    fn a_pause_parts_two_dropouts_and_streams_are_kept_apart() {
        let mut r = runs();
        // The second and third arrive the wrong way round.
        for at in [100, 120, 110, 400, 410] {
            r.event(STARVED, 0xA, at, 0);
        }
        // Another stream, empty meanwhile.
        r.event(STARVED, 0xB, 115, 0);
        let found = r.take(10_000);
        assert_eq!(
            found.iter().map(|f| (f.began, f.ms)).collect::<Vec<_>>(),
            [(100, Some(30.0)), (115, Some(10.0)), (400, Some(20.0))]
        );
    }

    #[test]
    fn the_order_the_events_arrive_in_does_not_matter() {
        // As seen on a live trace: the engine's thread changed processors in
        // the middle of a run, and the later processor's events came first.
        let mut r = runs();
        for at in [1000, 1010, 1020] {
            r.event(STARVED, 0xA, at, 0);
        }
        for i in 0..14 {
            r.event(STARVED, 0xA, 1090 + i * 10, 0);
        }
        // Asked in between: nothing is said of a run that may go on.
        assert!(r.take(1500).is_empty());
        for at in [1030, 1040, 1050, 1060, 1070, 1080] {
            r.event(STARVED, 0xA, at, 0);
        }
        let found = r.take(10_000);
        assert_eq!(found.len(), 1);
        assert_eq!(
            (found[0].began, found[0].ended, found[0].ms),
            (1000, 1220, Some(230.0))
        );
        // A flood nobody asked about for a long time is a long run.
        for i in 0..5000 {
            r.event(44, 0xD, 20_000 + i, 0);
        }
        let found = r.take(40_000);
        assert_eq!(found.len(), 1);
        assert!(found[0].more);
        for i in 0..5000 {
            r.event(STARVED, 0xB, 50_000 + i, 0);
        }
        assert!(r.take(60_000).is_empty());
        assert_eq!(r.unused(54_100), 1);
    }

    #[test]
    fn a_stream_left_running_unused_is_no_dropout() {
        let mut r = runs();
        // As measured: one of this PC's programs keeps a stream running and
        // feeds it nothing, 100 events a second for as long as it lives.
        for i in 0..1000 {
            r.event(STARVED, 0xA, i * 10, 0);
        }
        assert!(r.take(10_000).is_empty());
        assert_eq!(r.unused(10_000), 1);
        // It plays something, then is empty again, for a moment only: its
        // habit, not a dropout.
        for at in [20_000, 20_010, 20_020] {
            r.event(STARVED, 0xA, at, 0);
        }
        assert!(r.take(30_000).is_empty());
        assert_eq!(r.unused(30_000), 0);
        // The same of a recording nobody reads.
        for i in 0..300 {
            r.event(NOT_TAKEN, 0xC, 40_000 + i * 10, 0);
        }
        assert!(r.take(50_000).is_empty());
        // Not heard for a day: forgotten, and the address may be another
        // stream's.
        assert!(r.take(20_020 + 86_400_001).is_empty());
        r.event(STARVED, 0xA, 90_000_000, 0);
        assert_eq!(r.take(90_010_000).len(), 1);
        // No more are remembered than there is room for.
        for stream in 0..300 {
            for i in 0..300 {
                r.event(STARVED, 0x1000 + stream, 100_000_000 + i * 10, 0);
            }
        }
        assert!(r.take(100_004_000).is_empty());
        assert_eq!(r.unused(100_004_000), UNUSED);
    }

    #[test]
    fn a_stream_behind_when_listening_begins_is_taken_for_unused() {
        let mut r = runs();
        r.listening_since(1000);
        // As seen live: empty when the first period came, and fed 1.3 s
        // later. Its program plays now and then; it was no dropout.
        for i in 0..130 {
            r.event(STARVED, 0xA, 1005 + i * 10, 0);
        }
        // Another ran dry half a second in.
        for i in 0..5 {
            r.event(STARVED, 0xB, 1500 + i * 10, 0);
        }
        // The device's trouble at the first moment is trouble all the same.
        r.event(48, 0xD, 1010, 0);
        let found = r.take(10_000);
        assert_eq!(
            found.iter().map(|f| (f.id, f.began)).collect::<Vec<_>>(),
            [(48, 1010), (STARVED, 1500)]
        );
        // Empty again for a moment after its sound: its habit.
        r.event(STARVED, 0xA, 20_000, 0);
        assert!(r.take(30_000).is_empty());
    }

    #[test]
    fn the_devices_trouble_is_said_once_while_it_goes_on() {
        let mut r = runs();
        // One event: Windows does not say for how long.
        r.event(48, 0xD, 50, 0);
        // A flood of them, for three seconds.
        for i in 0..300 {
            r.event(44, 0xD, 1000 + i * 10, 0);
        }
        let found = r.take(20_000);
        assert_eq!(found.len(), 2);
        assert_eq!((found[0].id, found[0].ms, found[0].more), (48, None, false));
        assert_eq!(
            (found[1].id, found[1].ms, found[1].more),
            (44, Some(2000.0), true)
        );
        // Asked about while it goes on: said once all the same.
        for i in 0..250 {
            r.event(44, 0xF, 100_000 + i * 10, 0);
        }
        assert_eq!(r.take(102_500).len(), 1);
        for i in 250..600 {
            r.event(44, 0xF, 100_000 + i * 10, 0);
        }
        assert!(r.take(106_000).is_empty());
        assert!(r.take(120_000).is_empty());
        // Two of a kind close together: the time between them.
        r.event(37, 0xD, 121_000, 0);
        r.event(37, 0xD, 121_030, 0);
        assert_eq!(r.take(130_000)[0].ms, Some(30.0));
        // The end of a glitch is no glitch of its own, and neither is an
        // event of another kind.
        r.event(GLITCH_ENDED, 0xD, 130_000, 0);
        r.event(12, 0xD, 130_000, 0);
        assert!(r.take(140_000).is_empty());
        // What a program writes itself names it.
        r.event(31, 0xE, 150_000, 777);
        assert_eq!(r.take(160_000)[0].pid, 777);
    }

    #[test]
    fn every_glitch_event_has_its_words() {
        for id in FIRST..=LAST {
            assert_eq!(kind_of(id).is_none(), id == GLITCH_ENDED, "{id}");
        }
        assert_eq!(kind_of(FIRST - 1), None);
        assert_eq!(kind_of(LAST + 1), None);
        assert_eq!(kind_of(33).map(|k| k.0), Some(DropoutKind::ProgramLate));
        assert_eq!(kind_of(34).map(|k| k.0), Some(DropoutKind::RecorderLate));
        assert_eq!(kind_of(48).map(|k| k.0), Some(DropoutKind::Device));
        assert!(capture_side(34) && capture_side(47));
        assert!(!capture_side(33) && !capture_side(48));
    }

    #[test]
    fn a_stream_behind_where_a_sound_begins_or_ends_is_not_counted() {
        let found = |id, began, ended| Found {
            id,
            began,
            ended,
            ms: Some((ended - began) as f32),
            more: false,
            pid: 0,
        };
        let sample = |at, playing: &[u32], recording: &[u32]| Sample {
            at,
            playing: playing.to_vec(),
            recording: recording.to_vec(),
        };
        let samples: VecDeque<Sample> = [
            sample(1000, &[7, 9], &[]),
            sample(2000, &[7, 9], &[]),
            sample(3000, &[7], &[20]),
            sample(4000, &[7, 11], &[20]),
            sample(5000, &[7, 11], &[20]),
        ]
        .into();
        // The same two played before and after: a dropout, of one of them.
        assert_eq!(
            judge(&found(STARVED, 1200, 1400), &samples),
            Verdict::Dropout(vec![7, 9])
        );
        // 9 stopped playing around it; 11 began around the next.
        assert_eq!(judge(&found(STARVED, 2500, 2600), &samples), Verdict::Edge);
        assert_eq!(judge(&found(STARVED, 3500, 3600), &samples), Verdict::Edge);
        // The device's trouble is nobody's beginning or end.
        assert_eq!(
            judge(&found(48, 2500, 2600), &samples),
            Verdict::Dropout(vec![7])
        );
        // A recording's trouble is laid to who records: 20 began around
        // the first, and was at it before and after the second.
        assert_eq!(
            judge(&found(NOT_TAKEN, 2500, 2600), &samples),
            Verdict::Edge
        );
        assert_eq!(
            judge(&found(NOT_TAKEN, 3500, 3600), &samples),
            Verdict::Dropout(vec![20])
        );
        // Before anybody was listed, or after the last look: who is known.
        assert_eq!(
            judge(&found(STARVED, 500, 600), &samples),
            Verdict::Dropout(vec![7, 9])
        );
        assert_eq!(
            judge(&found(STARVED, 5500, 5600), &samples),
            Verdict::Dropout(vec![7, 11])
        );
        assert_eq!(
            judge(&found(STARVED, 5, 6), &VecDeque::new()),
            Verdict::Dropout(Vec::new())
        );
        // A program that wrote the event itself is the one.
        let own = Found {
            pid: 42,
            ..found(31, 2500, 2600)
        };
        assert_eq!(judge(&own, &samples), Verdict::Dropout(vec![42]));
    }
}
