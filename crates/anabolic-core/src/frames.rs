// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! Frame times of the programs that draw (games), and the stutters in them.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::SystemTime;

#[cfg_attr(windows, path = "windows/frames.rs")]
#[cfg_attr(target_os = "linux", path = "linux/frames.rs")]
mod imp;
pub use imp::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PresentApi {
    Dxgi,
    D3d9,
    /// Seen only by the kernel: Vulkan, OpenGL or anything else presenting
    /// without DXGI or Direct3D 9.
    Other,
}

impl PresentApi {
    pub fn label(self) -> &'static str {
        match self {
            PresentApi::Dxgi => "DXGI",
            PresentApi::D3d9 => "Direct3D 9",
            PresentApi::Other => "Vulkan / OpenGL",
        }
    }
}

/// The window a program draws in, and the monitor it is on.
#[derive(Clone, Debug)]
pub struct PresentWindow {
    /// The display device, like `\\.\DISPLAY2`.
    pub monitor: Arc<str>,
    pub primary: bool,
    /// The monitor's current refresh rate (its maximum under variable
    /// refresh).
    pub refresh_hz: u32,
    pub width: u32,
    pub height: u32,
    /// Covers its whole monitor: fullscreen or borderless.
    pub fullscreen: bool,
    pub foreground: bool,
}

#[derive(Clone, Debug)]
pub struct ProcessFrames {
    pub pid: u32,
    /// Filled in by the collector from its process list.
    pub name: Arc<str>,
    pub api: PresentApi,
    /// Presents in the last second.
    pub fps: f32,
    /// Over the last ten seconds.
    pub avg_ms: f32,
    /// 99th percentile frame time over the last ten seconds.
    pub p99_ms: f32,
    /// "1 % low": the frame rate the slowest 1 % of frames ran at
    /// (1000 / p99_ms).
    pub low_fps: f32,
    pub max_ms: f32,
    /// Stutters in the last ten seconds.
    pub stutters: u32,
    /// The most recent frame times in ms, oldest first.
    pub frame_times: Arc<[f32]>,
    pub window: Option<PresentWindow>,
}

/// A frame that took far longer than the ones around it.
#[derive(Clone, Debug)]
pub struct Stutter {
    pub pid: u32,
    pub name: Arc<str>,
    /// When the late frame was presented.
    pub at: SystemTime,
    pub frame_ms: f32,
    /// The typical frame time just before it.
    pub typical_ms: f32,
    /// The trace's clock when it was presented: what the frame is known by
    /// among the traces.
    pub end_ticks: i64,
    /// The thread that presented it.
    pub presenter: u32,
    /// The swap chain it was drawn on (0 as the kernel sees it): what tells
    /// a game's frames from those of a launcher or a page it shows beside
    /// them.
    pub chain: u64,
    /// What it was spent on, for a program being recorded, once that has
    /// been weighed.
    pub evidence: Option<Arc<crate::evidence::Evidence>>,
}

/// The frames a recorded program drew since the refresh before.
#[derive(Clone, Debug, Default)]
pub struct Recorded {
    pub pid: u32,
    /// The swap chain they were drawn on: see [`Stutter::chain`].
    pub chain: u64,
    /// When each was presented, on the trace's clock in ticks, and how long
    /// after the one before, ms.
    pub frames: Vec<(i64, f32)>,
}

#[derive(Clone, Debug, Default)]
pub struct FrameStats {
    /// Programs drawing frames now, the highest frame rate first.
    pub processes: Vec<ProcessFrames>,
    /// Since tracing started, newest last.
    pub stutters: Vec<Stutter>,
    /// Vulkan and OpenGL programs are seen too (DxgKrnl is on).
    pub kernel_presents: bool,
    /// Events the session dropped so far.
    pub lost_events: u32,
    /// The program being recorded, with every frame it drew since the
    /// refresh before.
    pub recorded: Option<Recorded>,
    /// The trace's clock: ticks in a millisecond, and its time now.
    pub ticks_per_ms: f64,
    pub now_ticks: i64,
}

/// What the stutters still listed were spent on. A recording finds it out
/// (see [`crate::sessions`]) and ends; the list goes on saying it for as
/// long as it shows those stutters.
#[derive(Default)]
pub struct Explained {
    by: HashMap<(u32, i64), Arc<crate::evidence::Evidence>>,
    order: VecDeque<(u32, i64)>,
}

impl Explained {
    /// As many as a list of stutters holds.
    const KEPT: usize = 256;

    /// Remembers what this refresh's stutters were found to be spent on,
    /// and says it of the ones found out earlier.
    pub fn apply(&mut self, stutters: &mut [Stutter]) {
        for s in stutters {
            let key = (s.pid, s.end_ticks);
            match &s.evidence {
                Some(evidence) => {
                    if self.by.insert(key, evidence.clone()).is_none() {
                        self.order.push_back(key);
                        if self.order.len() > Self::KEPT
                            && let Some(oldest) = self.order.pop_front()
                        {
                            self.by.remove(&oldest);
                        }
                    }
                }
                None => s.evidence = self.by.get(&key).cloned(),
            }
        }
    }

    /// The trace ended, and its list of stutters with it.
    pub fn clear(&mut self) {
        self.by.clear();
        self.order.clear();
    }
}

#[cfg(test)]
mod explained {
    use super::*;
    use crate::evidence::Evidence;

    fn stutter(pid: u32, end_ticks: i64, evidence: Option<Arc<Evidence>>) -> Stutter {
        Stutter {
            pid,
            name: "game.exe".into(),
            at: SystemTime::UNIX_EPOCH,
            frame_ms: 40.0,
            typical_ms: 7.0,
            end_ticks,
            presenter: 0,
            chain: 0,
            evidence,
        }
    }

    #[test]
    fn what_a_stutter_was_spent_on_stays_with_it_after_the_recording() {
        let mut explained = Explained::default();
        let found = Arc::new(Evidence {
            frame_ms: 40.0,
            ..Default::default()
        });
        // While recording: the first has been weighed, the second not yet.
        let mut list = vec![stutter(7, 100, Some(found.clone())), stutter(7, 200, None)];
        explained.apply(&mut list);
        assert!(list[1].evidence.is_none());
        // The recording has ended: the trace lists them bare again.
        let mut list = vec![
            stutter(7, 100, None),
            stutter(7, 200, None),
            stutter(8, 100, None),
        ];
        explained.apply(&mut list);
        assert!(
            list[0]
                .evidence
                .as_ref()
                .is_some_and(|e| Arc::ptr_eq(e, &found))
        );
        assert!(list[1].evidence.is_none());
        // Another program's stutter at the same moment is not this one.
        assert!(list[2].evidence.is_none());
        explained.clear();
        let mut list = vec![stutter(7, 100, None)];
        explained.apply(&mut list);
        assert!(list[0].evidence.is_none());
    }
}
