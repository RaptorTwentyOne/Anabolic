// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! GPU usage per adapter and engine, and per process.

use crate::model::ProcKey;
use crate::sensors::{Sensor, SensorKind};
use std::collections::HashMap;
use std::sync::Arc;

#[cfg_attr(windows, path = "windows/gpu.rs")]
#[cfg_attr(target_os = "linux", path = "linux/gpu.rs")]
mod imp;
pub use imp::*;

#[derive(Clone, Debug)]
pub struct EngineStats {
    pub name: Arc<str>,
    /// Busy share of the interval, 0..=100.
    pub usage: f32,
}

#[derive(Clone, Debug, Default)]
pub struct AdapterGpuStats {
    pub name: Arc<str>,
    /// The busiest engine, which is what Task Manager reports as "GPU".
    pub usage: f32,
    pub engines: Vec<EngineStats>,
    pub dedicated_used: u64,
    pub dedicated_total: u64,
    pub shared_used: u64,
    pub shared_total: u64,
    /// °C, as its driver reports it; None when it reports none, or the GPU
    /// sleeps and is not woken to be asked.
    pub temperature: Option<f32>,
    /// Everything its driver reports: temperatures with their limits,
    /// fans, power draw.
    pub sensors: Vec<Sensor>,
    /// The processor's own GPU: its "dedicated" memory is system memory
    /// the firmware set aside.
    pub integrated: bool,
    /// Bytes programs wanted in its own memory but keep in system memory,
    /// as its own is full: the sum of [`ProcAdapter::spilled`].
    pub spilled: u64,
    /// The clock of its busiest-clocked engine and the most it runs at,
    /// and its memory's, in MHz; 0 where the driver does not say.
    pub clock_mhz: u32,
    pub clock_max_mhz: u32,
    pub memory_clock_mhz: u32,
    pub memory_clock_max_mhz: u32,
    /// What it draws, as a share of its power limit, percent.
    pub power_pct: Option<f32>,
    /// From NVIDIA's management library: the power limit it holds to (W),
    /// its performance state (0 fastest), what holds its clock back, how
    /// busy its memory is (percent of the time), and its PCIe traffic in
    /// bytes per second.
    pub power_limit_w: Option<f32>,
    pub pstate: Option<u8>,
    pub held_back: Option<HeldBack>,
    pub memory_load: Option<f32>,
    pub pcie_rx_rate: Option<f64>,
    pub pcie_tx_rate: Option<f64>,
    /// Times its driver stopped responding and was reset since the system
    /// started.
    pub resets: u32,
}

impl AdapterGpuStats {
    /// The temperature sensor `temperature` comes from, with its limits.
    pub fn temperature_sensor(&self) -> Option<&Sensor> {
        self.sensors
            .iter()
            .find(|s| s.kind == SensorKind::Temperature)
    }

    /// Its power draw in watts, where the driver reports it.
    pub fn power_w(&self) -> Option<f32> {
        self.sensors
            .iter()
            .find(|s| s.kind == SensorKind::Power)
            .map(|s| s.value)
    }
}

/// What keeps a GPU's clock below its most, as NVIDIA's driver reports it
/// (its clock event reasons).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HeldBack(pub u64);

impl HeldBack {
    const IDLE: u64 = 0x1;
    /// NVML's bits, in a few words each.
    const REASONS: [(u64, &'static str); 8] = [
        (0x4, "power limit"),
        (0x20, "temperature"),
        (0x40, "temperature (card)"),
        (0x8, "hardware slowdown"),
        (0x80, "power brake"),
        (0x2, "a set clock"),
        (0x100, "display clock"),
        (0x10, "sync boost"),
    ];

    /// Nothing to do: the clock is down because there is no work.
    pub fn idle(self) -> bool {
        self.0 & Self::IDLE != 0
    }

    /// What holds it back, in words; empty when nothing does.
    pub fn reasons(self) -> Vec<&'static str> {
        Self::REASONS
            .iter()
            .filter(|(bit, _)| self.0 & bit != 0)
            .map(|&(_, words)| words)
            .collect()
    }

    /// Held back by heat or power, not by a setting or the lack of work.
    pub fn limited(self) -> bool {
        self.0 & (0x4 | 0x8 | 0x20 | 0x40 | 0x80) != 0
    }

    /// In a few words, for a status line.
    pub fn words(self) -> String {
        let reasons = self.reasons();
        if !reasons.is_empty() {
            reasons.join(", ")
        } else if self.idle() {
            "nothing (idle)".into()
        } else {
            "nothing".into()
        }
    }
}

/// One process' use of one GPU.
#[derive(Clone, Debug, Default)]
pub struct ProcAdapter {
    /// Which GPU: its place in `SystemStats::gpus`.
    pub gpu: usize,
    /// Its busiest engine there, percent, and each engine's share in the
    /// GPU's engine order (empty when none worked for it).
    pub usage: f32,
    pub engines: Vec<f32>,
    /// Bytes of the GPU's own memory it holds, and of system memory it
    /// lets the GPU use.
    pub dedicated: u64,
    pub shared: u64,
    /// Bytes it wanted in the GPU's own memory but keeps in system memory,
    /// as the GPU's is full (part of `shared`). A game short of video
    /// memory reads them across PCIe, and stutters.
    pub spilled: u64,
    /// How much of the GPU's own memory the system lets it have now; 0
    /// where unknown.
    pub budget: u64,
}

/// One process' use of the GPUs.
#[derive(Clone, Debug, Default)]
pub struct ProcGpu {
    /// Its busiest engine on any GPU, percent.
    pub usage: f32,
    /// Its memory on all GPUs together; see [`ProcAdapter`].
    pub dedicated: u64,
    pub shared: u64,
    pub spilled: u64,
    pub adapters: Vec<ProcAdapter>,
}

impl ProcGpu {
    /// Adds one GPU's use to the totals.
    pub fn add(&mut self, a: ProcAdapter) {
        self.usage = self.usage.max(a.usage);
        self.dedicated += a.dedicated;
        self.shared += a.shared;
        self.spilled += a.spilled;
        self.adapters.push(a);
    }

    pub fn is_empty(&self) -> bool {
        self.usage <= 0.0 && self.dedicated == 0 && self.shared == 0
    }
}

/// Each process' use of the GPUs, published by its own thread.
pub type GpuProcessMap = HashMap<ProcKey, ProcGpu>;

/// Sums the processes' spilled bytes into their GPUs.
pub fn add_spilled(gpus: &mut [AdapterGpuStats], procs: &GpuProcessMap) {
    for g in gpus.iter_mut() {
        g.spilled = 0;
    }
    for p in procs.values() {
        for a in &p.adapters {
            if let Some(g) = gpus.get_mut(a.gpu) {
                g.spilled += a.spilled;
            }
        }
    }
}

#[cfg(test)]
mod common_tests {
    use super::*;

    #[test]
    fn reasons_in_words() {
        assert_eq!(HeldBack(0x1).words(), "nothing (idle)");
        assert_eq!(HeldBack(0x400).words(), "nothing");
        assert_eq!(HeldBack(0x4 | 0x1).words(), "power limit");
        assert_eq!(HeldBack(0x4 | 0x20).words(), "power limit, temperature");
        assert!(HeldBack(0x20).limited());
        assert!(!HeldBack(0x2).limited());
    }

    #[test]
    fn totals_add_up() {
        let mut p = ProcGpu::default();
        p.add(ProcAdapter {
            gpu: 0,
            usage: 30.0,
            dedicated: 100,
            shared: 50,
            spilled: 20,
            ..Default::default()
        });
        p.add(ProcAdapter {
            gpu: 1,
            usage: 5.0,
            dedicated: 10,
            ..Default::default()
        });
        assert_eq!(
            (p.usage, p.dedicated, p.shared, p.spilled),
            (30.0, 110, 50, 20)
        );
        let mut gpus = vec![AdapterGpuStats::default(), AdapterGpuStats::default()];
        let map: GpuProcessMap = [(
            ProcKey {
                pid: 9,
                create_time: 1,
            },
            p,
        )]
        .into();
        add_spilled(&mut gpus, &map);
        assert_eq!((gpus[0].spilled, gpus[1].spilled), (20, 0));
    }
}
