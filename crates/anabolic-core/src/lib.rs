// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! Everything Anabolic knows about the machine, without any UI.
//!
//! Threads: the collector samples on a fixed tick and publishes immutable
//! snapshots; the enrichment worker fills in slow per-process facts; the
//! action runner executes process control. None of them share a lock with the
//! UI thread.
//!
//! Each module says what it means on every platform; what reads it from
//! the system lives beside it, in `windows/` and `linux/`.

#[cfg(not(any(windows, target_os = "linux")))]
compile_error!("Anabolic runs on Windows and Linux.");

pub mod actions;
pub mod activity;
pub mod audio;
pub mod autoruns;
pub mod awake;
pub mod boot;
pub mod changes;
pub mod checkup;
pub mod collector;
pub mod coretrace;
pub mod cpu;
pub mod crashes;
pub mod datausage;
pub mod devices;
pub mod disk;
pub mod diskbench;
pub mod disktrace;
pub mod diskusage;
pub mod displays;
pub mod dnscache;
pub mod dnstools;
pub mod driverstore;
pub mod dump;
pub mod ending;
pub mod enrich;
pub mod evidence;
pub mod filefacts;
pub mod foreground;
pub mod frames;
pub mod gpu;
pub mod growth;
pub mod handles;
pub mod hardening;
pub mod health;
pub mod history;
pub mod hotkey;
pub mod hwinfo;
pub mod instance;
pub mod interrupts;
pub mod kdump;
pub mod latency;
pub mod limits;
pub mod lineage;
pub mod memmap;
pub mod memory;
pub mod memtools;
pub mod model;
pub mod modules;
pub mod net;
pub mod netquality;
pub mod nettrace;
pub mod placement;
pub mod power;
pub mod profile;
pub mod qos;
pub mod recorder;
pub mod report;
pub mod resolver;
pub mod scan;
pub mod sensors;
pub mod services;
pub mod sessions;
pub mod signin;
pub mod sockets;
pub mod space;
pub mod startup;
pub mod sysinfo;
pub mod threads;
pub mod timer;
pub mod topology;
pub mod update;
pub mod virustotal;
pub mod vms;
pub mod vram;
pub mod waits;
pub mod wifi;

// Windows only: Event Tracing for Windows, the event logs, the native API,
// NT paths, version resources and SIDs, and the registry.
#[cfg(windows)]
#[path = "windows/etw.rs"]
pub mod etw;
#[cfg(windows)]
#[path = "windows/evtlog.rs"]
pub(crate) mod evtlog;
#[cfg(windows)]
#[path = "windows/firewall.rs"]
pub mod firewall;
#[cfg(windows)]
#[path = "windows/hwerrors.rs"]
pub(crate) mod hwerrors;
#[cfg(windows)]
#[path = "windows/ntapi.rs"]
pub mod ntapi;
#[cfg(windows)]
#[path = "windows/ownstack.rs"]
pub mod ownstack;
#[cfg(windows)]
#[path = "windows/reg.rs"]
pub(crate) mod reg;
#[cfg(windows)]
#[path = "windows/shellmenu.rs"]
pub mod shellmenu;
#[cfg(windows)]
#[path = "windows/winfile.rs"]
pub mod winfile;
#[cfg(windows)]
#[path = "windows/wmi.rs"]
pub(crate) mod wmi;

// Linux only: reading /proc, the kernel's tracing (perf events, system calls)
// and netlink interfaces, ELF files, other processes' threads and memory
// (ptrace), the desktop's programs and icons, and the package manager's
// records.
#[cfg(target_os = "linux")]
#[path = "linux/apps.rs"]
mod apps;
#[cfg(target_os = "linux")]
#[path = "linux/elf.rs"]
mod elf;
#[cfg(target_os = "linux")]
#[path = "linux/netlink.rs"]
mod netlink;
#[cfg(target_os = "linux")]
#[path = "linux/packages.rs"]
pub mod packages;
#[cfg(target_os = "linux")]
#[path = "linux/perf.rs"]
mod perf;
#[cfg(target_os = "linux")]
#[path = "linux/procfs.rs"]
mod procfs;
#[cfg(target_os = "linux")]
#[path = "linux/ptrace.rs"]
mod ptrace;
#[cfg(target_os = "linux")]
#[path = "linux/syscalls.rs"]
mod syscalls;
// systemd's unit files as text, which the services read and write. Plain
// text work: its tests run on Windows too.
#[cfg(any(target_os = "linux", test))]
#[path = "linux/unitfile.rs"]
mod unitfile;

#[cfg_attr(windows, path = "windows/util.rs")]
#[cfg_attr(target_os = "linux", path = "linux/util.rs")]
mod util;

pub use util::random_hex;

/// The name desktops know Anabolic by on Linux: its .desktop file, the
/// window's app id, its portal registration and its notifications.
pub const APP_ID: &str = "io.github.RaptorTwentyOne.Anabolic";

pub use collector::{Collector, CollectorConfig, Command};
pub use enrich::{Arch, Enriched, Icon, Integrity, ProcessDetails};
pub use model::*;
