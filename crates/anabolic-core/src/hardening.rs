// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! Keeps Anabolic itself responsive when the machine is drowning: high CPU
//! and I/O priority, no power throttling, and memory the system may not
//! take back; and what rights it runs with.

#[cfg_attr(windows, path = "windows/hardening.rs")]
#[cfg_attr(target_os = "linux", path = "linux/hardening.rs")]
mod imp;
pub use imp::*;

/// How a thread of Anabolic's own stands next to its others.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ThreadPriority {
    /// Background work (enrichment, name lookups) that must not slow the rest.
    BelowNormal,
    /// The collector and the traces, which must keep up under load.
    AboveNormal,
    /// The reader of a trace that times a game: it takes every event as it
    /// comes, whatever Anabolic's own standing is then (see `give_way`). A
    /// reader that fell behind would lose events, and a lost frame reads
    /// as a stutter.
    Urgent,
    /// Long reading the user did not wait for (finding duplicates): the
    /// lowest CPU, disk and memory priority, so what the user does goes
    /// first.
    Background,
}

#[derive(Clone, Debug)]
pub struct HardeningItem {
    pub what: &'static str,
    pub result: Result<(), String>,
}
