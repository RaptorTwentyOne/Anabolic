// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! Tools about the whole machine: the overview, CPU, memory, disks, GPUs,
//! sensors, monitors, hardware, frame times and driver latency, and the
//! history.

use std::sync::Arc;
use std::time::Duration;

use anabolic_core::Snapshot;
use anabolic_core::model::ProcState;
use anabolic_core::sensors::{self, Heat, Sensor, SensorKind};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, schemars, tool, tool_router};
use serde::Deserialize;
use serde_json::{Value, json};

use super::Trace;
use super::handler::{AnabolicMcp, blocking, fail, ok, progress};
use super::json::{self, pct};
use crate::fmt;
use crate::settings::McpKind;

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct Overview {
    /// How many of the busiest processes to list per resource (default 5).
    pub top: Option<u32>,
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct Traced {
    /// Seconds to trace before answering (0 to 30, default 0): turns on the
    /// trace that tells who uses the resource, which costs some CPU while it
    /// runs and stops by itself afterwards.
    pub trace_seconds: Option<u32>,
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct Watch {
    /// Seconds to watch before answering (0 to 60, default 5): frame times
    /// need some frames, driver timing some interrupts.
    pub watch_seconds: Option<u32>,
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct HistoryQuery {
    /// The day, YYYY-MM-DD (default today); list_history_days lists them.
    pub date: Option<String>,
    /// Local time of day to start at, HH:MM (default the day's start).
    pub from: Option<String>,
    /// Local time of day to end at, HH:MM (default the day's end).
    pub to: Option<String>,
    /// Processes listed per sample (default 3, at most 10).
    pub top: Option<u32>,
    /// At most this many samples, the latest kept (default 120, at most 2000).
    pub limit: Option<u32>,
}

/// The `n` processes with the most of `value`, above zero.
fn top_by(
    snap: &Snapshot,
    n: usize,
    value: impl Fn(&anabolic_core::ProcessInfo) -> f64,
) -> Vec<Value> {
    let mut rows: Vec<_> = snap
        .processes
        .iter()
        .filter(|p| p.state != ProcState::Exited && p.pid != 0)
        .map(|p| (value(p), p))
        .filter(|(v, _)| *v > 0.0)
        .collect();
    rows.sort_by(|a, b| b.0.total_cmp(&a.0));
    rows.into_iter()
        .take(n)
        .map(|(v, p)| json!({ "pid": p.pid, "name": &*p.name, "value": (v * 10.0).round() / 10.0 }))
        .collect()
}

fn memory_json(snap: &Snapshot) -> Value {
    let m = &snap.system.memory;
    let used = m.total.saturating_sub(m.available);
    json!({
        "total_bytes": m.total,
        "used_bytes": used,
        "available_bytes": m.available,
        "used_percent": if m.total > 0 { (used as f64 * 1000.0 / m.total as f64).round() / 10.0 } else { 0.0 },
        "used": format!("{} of {}", fmt::bytes(used), fmt::bytes(m.total)),
        "commit_bytes": m.commit,
        "commit_limit_bytes": m.commit_limit,
        "commit_peak_bytes": m.commit_peak,
        "file_cache_bytes": m.system_cache,
        "paged_pool_bytes": m.paged_pool,
        "nonpaged_pool_bytes": m.nonpaged_pool,
        "lists": m.lists.as_ref().map(|l| json!({
            "standby_bytes": l.standby,
            "modified_bytes": l.modified,
            "free_bytes": l.free,
            "zeroed_bytes": l.zeroed,
        })),
    })
}

/// A drive's health as it reports it; missing figures are left out.
fn health_json(h: &anabolic_core::health::Health) -> Value {
    use anabolic_core::health::Verdict;
    let mut v = json!({
        "verdict": match h.verdict {
            Verdict::Good => "good",
            Verdict::Watch => "watch",
            Verdict::Bad => "failing",
            Verdict::Unknown => "unknown",
        },
        "reasons": h.reasons,
        "protocol": h.protocol,
        "drive_reports_failing": h.drive_warns,
    });
    let figures = [
        ("wear_used_percent", h.wear_used.map(u64::from)),
        ("power_on_hours", h.power_on_hours),
        ("power_cycles", h.power_cycles),
        ("unsafe_shutdowns", h.unsafe_shutdowns),
        ("written_bytes", h.written),
        ("read_bytes", h.read),
        ("media_errors", h.media_errors),
        ("reallocated_sectors", h.reallocated),
        ("pending_sectors", h.pending),
        ("uncorrectable_sectors", h.uncorrectable),
    ];
    for (key, value) in figures {
        if let Some(value) = value {
            v[key] = json!(value);
        }
    }
    if let Some(t) = h.temperature {
        v["temperature_c"] = json!(t);
    }
    if let Some((left, warn)) = h.spare {
        v["spare_left_percent"] = json!(left);
        v["spare_warning_percent"] = json!(warn);
    }
    if let Some(note) = &h.note {
        v["note"] = json!(note);
    }
    v
}

fn disks_json(snap: &Snapshot) -> Vec<Value> {
    snap.system
        .disks
        .iter()
        .map(|d| {
            json!({
                "disk": d.number,
                "model": d.model,
                "bus": d.bus,
                "ssd": d.ssd,
                "size_bytes": d.size,
                "active_percent": pct(d.active),
                "read_bps": d.read_rate.round(),
                "write_bps": d.write_rate.round(),
                "read_iops": d.read_iops.round(),
                "write_iops": d.write_iops.round(),
                "response_ms": (d.response_ms * 10.0).round() / 10.0,
                "queue": d.queue,
                "temperature_c": d.temperature,
                "volumes": d.volumes.iter().map(|v| json!({
                    "letter": v.letter,
                    "label": v.label,
                    "total_bytes": v.total,
                    "free_bytes": v.free,
                })).collect::<Vec<_>>(),
                "partition_style": d.style.name(),
                "partitions": d.partitions.iter().map(|p| json!({
                    "number": p.number,
                    "device": (!p.device.is_empty()).then_some(&p.device),
                    "offset_bytes": p.offset,
                    "size_bytes": p.size,
                    "type": p.kind,
                    "role": p.role.name(),
                    "name": p.name,
                    "label": p.label,
                    "file_system": p.file_system,
                    "mounted_at": p.mounts,
                    "total_bytes": (p.total > 0).then_some(p.total),
                    "free_bytes": (p.total > 0).then_some(p.free),
                    "holds_running_system": p.system,
                })).collect::<Vec<_>>(),
            })
        })
        .collect()
}

fn sensor_json(s: &Sensor) -> Value {
    json!({
        "device": &*s.device,
        "sensor": &*s.label,
        "kind": match s.kind {
            SensorKind::Temperature => "temperature",
            SensorKind::Fan => "fan",
            SensorKind::Power => "power",
        },
        "value": pct(s.value),
        "unit": match s.kind {
            SensorKind::Temperature => "celsius",
            SensorKind::Fan => "rpm",
            SensorKind::Power => "watts",
        },
        "high": s.high.map(pct),
        "critical": s.critical.map(pct),
        "heat": (s.kind == SensorKind::Temperature).then(|| match s.heat() {
            Heat::Normal => "normal",
            Heat::Warm => "warm",
            Heat::Hot => "hot",
        }),
    })
}

fn gpus_json(snap: &Snapshot) -> Vec<Value> {
    snap.system
        .gpus
        .iter()
        .map(|g| {
            json!({
                "name": &*g.name,
                "usage_percent": pct(g.usage),
                "integrated": g.integrated,
                "dedicated_used_bytes": g.dedicated_used,
                "dedicated_total_bytes": g.dedicated_total,
                "shared_used_bytes": g.shared_used,
                "shared_total_bytes": g.shared_total,
                "spilled_bytes": g.spilled,
                "clock_mhz": (g.clock_mhz > 0).then_some(g.clock_mhz),
                "clock_max_mhz": (g.clock_max_mhz > 0).then_some(g.clock_max_mhz),
                "memory_clock_mhz": (g.memory_clock_mhz > 0).then_some(g.memory_clock_mhz),
                "power_percent_of_limit": g.power_pct.map(pct),
                "power_limit_watts": g.power_limit_w.map(pct),
                "performance_state": g.pstate.map(|p| format!("P{p}")),
                "clock_held_back_by": g.held_back.map(|h| h.words()),
                "memory_controller_load_percent": g.memory_load.map(pct),
                "pcie_receive_bps": g.pcie_rx_rate.map(f64::round),
                "pcie_send_bps": g.pcie_tx_rate.map(f64::round),
                "driver_resets_since_boot": g.resets,
                "temperature_c": g.temperature.map(pct),
                "sensors": g.sensors.iter().map(sensor_json).collect::<Vec<_>>(),
                "engines": g.engines.iter().filter(|e| e.usage > 0.0).map(|e| json!({
                    "engine": &*e.name,
                    "usage_percent": pct(e.usage),
                })).collect::<Vec<_>>(),
            })
        })
        .collect()
}

fn network_json(snap: &Snapshot) -> Value {
    let n = &snap.system.net;
    json!({
        "receive_bps": n.rx_rate.round(),
        "send_bps": n.tx_rate.round(),
        "adapters": n.adapters.iter().map(|a| json!({
            "name": a.name,
            "description": a.description,
            "link_bits_per_second": a.link_speed,
            "receive_bps": a.rx_rate.round(),
            "send_bps": a.tx_rate.round(),
            "received_bytes_total": a.rx_total,
            "sent_bytes_total": a.tx_total,
        })).collect::<Vec<_>>(),
    })
}

const DEVICES: &str = if cfg!(windows) {
    "Lists the machine's devices as Device Manager knows them, the ones with a problem first: \
each device's name, its kind (Device Manager's class: Display adapters, Disk drives, …), its \
maker, where it sits, its state (working, a problem with Device Manager's code and the problem \
in words with what usually helps, turned off, no driver, or known but not connected) and the \
driver it runs on (provider, version, date, INF file, service). By default the connected ones \
Device Manager shows; ask for the hidden system devices or the ones no longer connected. Use it \
when a device stopped working, a driver is suspect (get_crashes names the driver of a reset or a \
stop error) or to see which driver version is installed. It only reads."
} else {
    "Lists the machine's PCI and USB devices from sysfs, the ones with a problem first: each \
device's name (from pci.ids where the system has it), its kind, its maker, where it sits, and \
the kernel driver bound to it with its module's version; a device of a kind that needs a \
driver and has none is flagged. Use it when a device does not work or to see which driver runs \
it. It only reads."
};

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct DeviceArgs {
    /// Only the devices with a problem or no driver.
    pub problems_only: Option<bool>,
    /// Also the devices known but not connected now.
    pub include_not_connected: Option<bool>,
    /// Also the system devices Device Manager hides.
    pub include_hidden: Option<bool>,
    /// Only devices whose name, kind, maker or driver contains this text.
    pub filter: Option<String>,
    /// Every USB device this PC has known, connected or not, the last
    /// connected first (in the manner of USBDeview), with when each was
    /// first and last connected and last removed.
    pub usb_history: Option<bool>,
}

fn device_row(d: &anabolic_core::devices::Device) -> Value {
    use anabolic_core::devices::{DeviceState, problem_words};
    let mut row = json!({
        "name": d.full_name(),
        "kind": d.class,
        "state": d.state.label(),
        "id": d.id,
    });
    if let DeviceState::Problem(code) = d.state {
        row["problem_code"] = json!(code);
        if let Some((what, helps)) = problem_words(code) {
            row["problem"] = json!(what);
            row["what_usually_helps"] = json!(helps);
        }
    }
    if let Some(code) = d.status_code {
        row["driver_status"] = json!(format!("0x{code:08X}"));
    }
    for (key, value) in [("maker", &d.manufacturer), ("where", &d.location)] {
        if let Some(v) = value {
            row[key] = json!(v);
        }
    }
    if let Some(dr) = &d.driver {
        let mut driver = serde_json::Map::new();
        for (key, value) in [
            ("provider", &dr.provider),
            ("version", &dr.version),
            ("inf", &dr.inf),
            ("service", &dr.service),
        ] {
            if let Some(v) = value {
                driver.insert(key.into(), json!(v));
            }
        }
        if let Some(t) = dr.date {
            driver.insert(
                "date".into(),
                json!(anabolic_core::sysinfo::local_time(t).map(|t| t[..10].to_string())),
            );
        }
        row["driver"] = Value::Object(driver);
    }
    for (key, value) in [
        ("first_installed", d.installed),
        ("last_connected", d.arrived),
        ("last_removed", d.removed),
    ] {
        if let Some(t) = value {
            row[key] = json!(anabolic_core::sysinfo::local_time(t));
        }
    }
    row
}

const CHECKUP: &str = if cfg!(windows) {
    "Checks what costs speed without saying so, the things otherwise looked up one by one in \
CPU-Z, GPU-Z, HWiNFO and Windows' settings: memory below the speed its part number is sold at \
(EXPO/XMP off), all modules on one channel or mixed kits, no page file; a graphics card or NVMe \
drive on fewer PCIe lanes or an older generation than it has; Resizable BAR; Xbox Game Bar's \
background recording, Windows Game Mode, hardware-accelerated GPU scheduling; a monitor below \
its refresh rate or resolution; the power plan and power mode, USB selective suspend, fast \
startup, a restart updates wait for; TRIM; a wired adapter held to 100 Mbps; memory integrity \
(VBS/HVCI); mouse acceleration. Each with a verdict (change, consider, info, good), what it is \
now, what it costs and where to change it. Use it when a PC or game feels slower than its \
hardware should be. It only reads; changing is left to the user."
} else {
    "Checks what costs speed without saying so: memory below the speed its part number is sold \
at, all modules on one channel or mixed kits, no swap; a graphics card or NVMe drive on fewer \
PCIe lanes or an older generation than it has; a monitor below its refresh rate or resolution; \
the processor's frequency governor or energy preference and the platform profile; a restart \
the packages wait for; TRIM. Each with a verdict (change, consider, info, good), what it is now, \
what it costs and how to change it. It only reads."
};

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct ChangesArgs {
    /// How many days back (1 to 365, default 14).
    pub days: Option<u32>,
    /// Only this kind: "Update", "Update failed", "Driver", "Installed",
    /// "Removed" or "Service".
    pub kind: Option<String>,
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct CheckupArgs {
    /// Also the checks that are as they should be (by default only
    /// those to change or consider, and the settings worth knowing).
    pub include_good: Option<bool>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ProgramHistoryArgs {
    /// The program's file name, any case: "chrome.exe".
    pub name: String,
    /// How many recorded days, newest first (1 to 31, default 7).
    #[serde(default)]
    pub days: Option<u32>,
}

/// Parses HH:MM into seconds since midnight.
fn time_of_day(text: &str) -> Option<u32> {
    let (h, m) = text.trim().split_once(':')?;
    let (h, m): (u32, u32) = (h.parse().ok()?, m.parse().ok()?);
    (h < 24 && m < 60).then_some(h * 3600 + m * 60)
}

const TIMER: &str = "Gets the system timer's resolution (how often Windows' clock interrupt \
fires: 15.6 ms apart by default, down to 0.5 ms) and every program that asked for a finer one, \
with what it asked for, as TimerResolution tools and powercfg /energy show it. A finer timer \
helps programs sleep and pace frames on time and costs power and heat at idle. Use it when a \
PC idles hot or drains its battery, or to see whether a game got the timer it asked for. Who \
asked needs Anabolic running as administrator. It only reads. Windows only.";

const INTERRUPTS: &str = "Lists how each PCI device interrupts the processor, as the MSI \
utilities show it: by message (MSI or MSI-X, with how many messages) or line-based (a shared \
wire), what its hardware can do, what Windows' setting will give it at the next start, and the \
processors its interrupts are held to. Use it with get_stutters when a driver's interrupts hold \
the processors, or to check a device after its interrupt mode was changed in Anabolic (the \
Devices view's Interrupts; this tool only reads). Windows only.";

#[tool_router(router = system_tools, vis = "pub(super)")]
impl AnabolicMcp {
    #[tool(
        description = "A report of this PC in Markdown, to paste into a forum post or a \
                       support ticket, in the manner of Speccy: the system and firmware, \
                       processor, memory and its speed, graphics with their drivers, monitors, \
                       drives with their health and free space, network adapters, what the \
                       checkup found, devices with a problem and the last week's crashes. \
                       Names, serial numbers and addresses are left out. Takes a few seconds.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn get_pc_report(&self) -> Result<CallToolResult, ErrorData> {
        if let Some(refused) = self.refuse(McpKind::Read) {
            return refused;
        }
        let snap = self.snapshot().await;
        let text = blocking(move || {
            let hw = anabolic_core::hwinfo::hardware_info();
            let displays = anabolic_core::displays::displays();
            let health = anabolic_core::health::read();
            let devices = anabolic_core::devices::read().ok();
            let crashes = anabolic_core::crashes::read().ok();
            let checkup = anabolic_core::checkup::read();
            anabolic_core::report::build(&anabolic_core::report::Parts {
                snap: &snap,
                hw: &hw,
                displays: Some(&displays),
                health: &health,
                devices: devices.as_ref(),
                crashes: crashes.as_ref(),
                checkup: Some(&checkup),
            })
        })
        .await;
        ok(json!({ "report": text }))
    }

    #[tool(
        description = "What changed on this PC, newest first, in the manner of Reliability \
                       Monitor and WinUpdatesView: updates installed and those that failed (with \
                       the error), drivers installed or updated on a device, programs installed \
                       and removed, services and kernel drivers set up; on Linux the package \
                       manager's installs, upgrades and removals. Also each day's crash count. \
                       Use it with get_crashes when something began to fail on a given day: \
                       what came that day is the first suspect.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn get_changes(
        &self,
        Parameters(args): Parameters<ChangesArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Some(refused) = self.refuse(McpKind::Read) {
            return refused;
        }
        let days = args.days.unwrap_or(14).clamp(1, 365) as i64;
        let kind = args.kind.as_deref().map(str::to_lowercase);
        let (read, crashes) = blocking(|| {
            (
                anabolic_core::changes::read(),
                anabolic_core::crashes::read().ok(),
            )
        })
        .await;
        let read = match read {
            Ok(r) => r,
            Err(e) => return fail(e),
        };
        let since = anabolic_core::sysinfo::now_filetime() - days * 86_400 * 10_000_000;
        let kept: Vec<anabolic_core::changes::Change> = read
            .changes
            .iter()
            .filter(|c| c.at >= since)
            .filter(|c| {
                kind.as_deref()
                    .is_none_or(|k| c.kind.label().to_lowercase() == k)
            })
            .cloned()
            .collect();
        let by_day = anabolic_core::changes::days(&kept, crashes.as_ref());
        ok(json!({
            "days": by_day.iter().map(|d| json!({
                "day": d.day,
                "crashes": d.crashes,
                "changes": d.changes.iter().map(|&i| {
                    let c = &kept[i];
                    json!({
                        "time": (!c.day_only).then(|| anabolic_core::sysinfo::local_time(c.at)),
                        "kind": c.kind.label(),
                        "what": c.what,
                        "detail": c.detail,
                        "times": (c.times > 1).then_some(c.times),
                    })
                }).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
            "changes": kept.iter().map(|c| json!({
                "when": anabolic_core::sysinfo::local_time(c.at).map(|t| {
                    if c.day_only { t.chars().take(10).collect() } else { t.chars().take(16).collect::<String>() }
                }),
                "kind": c.kind.label(),
                "what": c.what,
                "detail": c.detail,
                "times": (c.times > 1).then_some(c.times),
            })).collect::<Vec<_>>(),
            "notes": read.notes,
        }))
    }

    #[tool(
        description = TIMER,
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn get_timer_resolution(&self) -> Result<CallToolResult, ErrorData> {
        use anabolic_core::timer::words;
        if let Some(refused) = self.refuse(McpKind::Read) {
            return refused;
        }
        let t = match blocking(anabolic_core::timer::read).await {
            Ok(t) => t,
            Err(e) => return fail(e),
        };
        let mut out = json!({
            "now": words(t.current_ms),
            "default_ms": t.coarsest_ms,
            "finest_ms": t.finest_ms,
            "raised": t.raised(),
            "requests": t.requests.iter().map(|r| json!({
                "program": r.name,
                "pid": r.pid,
                "asks_for_ms": r.ms,
                "path": r.path,
            })).collect::<Vec<_>>(),
        });
        if let Some(e) = &t.requests_unknown {
            out["requests_unknown"] = json!(e);
        }
        ok(out)
    }

    #[tool(
        description = INTERRUPTS,
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn list_interrupts(&self) -> Result<CallToolResult, ErrorData> {
        if let Some(refused) = self.refuse(McpKind::Read) {
            return refused;
        }
        let devices = match blocking(anabolic_core::interrupts::read).await {
            Ok(d) => d,
            Err(e) => return fail(e),
        };
        let rows: Vec<Value> = devices
            .iter()
            .map(|d| {
                json!({
                    "device": d.name,
                    "kind": d.kind.label(),
                    "now": d.now_words(),
                    "next_start": if d.messages_next() { "MSI" } else { "line-based" },
                    "waits_for_restart": d.pending(),
                    "hardware_can": d.can_words(),
                    "processors": d.cores.map_or("any".into(), anabolic_core::interrupts::cores_words),
                    "id": d.id,
                })
            })
            .collect();
        ok(json!({ "devices": rows }))
    }

    #[tool(
        description = CHECKUP,
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn get_checkup(
        &self,
        Parameters(args): Parameters<CheckupArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        use anabolic_core::checkup::Verdict;
        if let Some(refused) = self.refuse(McpKind::Read) {
            return refused;
        }
        let read = blocking(anabolic_core::checkup::read).await;
        let good = args.include_good.unwrap_or(false);
        let rows: Vec<Value> = read
            .checks
            .iter()
            .filter(|c| good || c.verdict != Verdict::Good)
            .map(|c| {
                let mut row = json!({
                    "check": c.key,
                    "area": c.area.label(),
                    "title": c.title,
                    "verdict": c.verdict.key(),
                    "now": c.now,
                });
                if !c.why.is_empty() {
                    row["why"] = json!(c.why);
                }
                if let Some(f) = &c.fix {
                    row["how_to_change"] = json!(f.words());
                }
                row
            })
            .collect();
        ok(json!({
            "checks": rows,
            "to_change": read.count(Verdict::Change),
            "worth_a_look": read.count(Verdict::Consider),
            "good": read.count(Verdict::Good),
        }))
    }

    #[tool(
        description = DEVICES,
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn get_devices(
        &self,
        Parameters(args): Parameters<DeviceArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        use anabolic_core::devices::DeviceState;
        if let Some(refused) = self.refuse(McpKind::Read) {
            return refused;
        }
        let read = match blocking(anabolic_core::devices::read).await {
            Ok(read) => read,
            Err(e) => return fail(format!("The devices could not be read: {e}")),
        };
        let filter = args
            .filter
            .as_deref()
            .map(str::trim)
            .filter(|f| !f.is_empty())
            .map(str::to_lowercase);
        let problems = args.problems_only.unwrap_or(false);
        let gone = args.include_not_connected.unwrap_or(false);
        let hidden = args.include_hidden.unwrap_or(false);
        let usb = args.usb_history.unwrap_or(false);
        let mut kept: Vec<&anabolic_core::devices::Device> = read
            .devices
            .iter()
            .filter(|d| !usb || anabolic_core::devices::plugged(d))
            .filter(|d| usb || !problems || d.state.bad())
            .filter(|d| usb || gone || d.state != DeviceState::NotConnected || d.state.bad())
            .filter(|d| usb || hidden || !d.hidden || d.state.bad())
            .filter(|d| {
                filter.as_deref().is_none_or(|f| {
                    [Some(&d.name), Some(&d.class), d.manufacturer.as_ref()]
                        .into_iter()
                        .flatten()
                        .chain(d.driver.as_ref().and_then(|x| x.provider.as_ref()))
                        .chain(d.driver.as_ref().and_then(|x| x.service.as_ref()))
                        .any(|s| s.to_lowercase().contains(f))
                })
            })
            .collect();
        // The ones to look at first; USB by when last connected.
        if usb {
            kept = anabolic_core::devices::usb_history(&read.devices)
                .into_iter()
                .filter(|d| kept.iter().any(|k| std::ptr::eq(*k, *d)))
                .collect();
        } else {
            kept.sort_by_key(|d| !d.state.bad());
        }
        let bad = read.devices.iter().filter(|d| d.state.bad()).count();
        let mut out = json!({
            "devices": kept.iter().map(|d| device_row(d)).collect::<Vec<_>>(),
            "shown": kept.len(),
            "known": read.devices.len(),
            "with_a_problem": bad,
        });
        if !read.notes.is_empty() {
            out["notes"] = json!(read.notes);
        }
        ok(out)
    }

    /// Turns a trace on (through the UI, which owns them) and waits for its
    /// data; the latest snapshot after.
    pub(super) async fn traced(
        &self,
        trace: Trace,
        secs: u32,
        context: &RequestContext<RoleServer>,
    ) -> Arc<Snapshot> {
        let secs = if self.shared.allowed(McpKind::Trace).is_ok() {
            secs
        } else {
            0
        };
        if secs > 0 {
            self.shared
                .wants
                .want(trace, Duration::from_secs(secs as u64 + 5));
            crate::repaint(&self.shared.ctx);
            for done in 0..secs {
                progress(context, done as f64, Some(secs as f64), "tracing").await;
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
        self.snapshot().await
    }

    #[tool(
        description = "The state of the whole PC right now: CPU, memory, disks, network, GPUs, \
                       process/thread/handle counts, uptime, the busiest processes per resource, \
                       and anything that needs attention (hung windows, processes that cannot \
                       end, memory pressure, leaks). The place to start.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn get_system_overview(
        &self,
        Parameters(args): Parameters<Overview>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Some(refused) = self.refuse(McpKind::Read) {
            return refused;
        }
        let snap = self.snapshot().await;
        let n = args.top.unwrap_or(5).clamp(1, 30) as usize;
        let s = &snap.system;
        let m = &s.memory;
        let mut attention = Vec::new();
        if m.total > 0 && m.available * 10 < m.total {
            attention.push(format!(
                "Memory is short: {} of {} available.",
                fmt::bytes(m.available),
                fmt::bytes(m.total)
            ));
        }
        if m.commit_limit > 0 && m.commit * 100 > m.commit_limit * 90 {
            attention.push(format!(
                "Commit charge is at {} of its {} limit.",
                fmt::bytes(m.commit),
                fmt::bytes(m.commit_limit)
            ));
        }
        for p in snap.processes.iter().filter(|p| p.not_responding) {
            attention.push(format!("{} (PID {}) is not responding.", p.name, p.pid));
        }
        for p in snap.processes.iter().filter(|p| p.ending) {
            attention.push(format!(
                "{} (PID {}) is ending but cannot finish (why_process_will_not_end says why).",
                p.name, p.pid
            ));
        }
        for d in s.disks.iter().filter(|d| d.active >= 90.0) {
            attention.push(format!(
                "Disk {} ({}) is {:.0} % active.",
                d.number, d.model, d.active
            ));
        }
        for leak in self.shared.leaks.load().iter() {
            attention.push(fmt::leak(leak));
        }
        for r in crate::runaway::find(&snap, crate::runaway::DEFAULT_AT, &[]) {
            attention.push(format!(
                "{}: a script or a build gone wrong, most likely.",
                r.headline()
            ));
        }
        for t in s.sensors.iter().filter(|t| t.heat() == Heat::Hot) {
            attention.push(format!(
                "{} {} is at {:.0} °C{}.",
                t.device,
                t.label,
                t.value,
                t.critical.map_or(String::new(), |c| format!(
                    ", close to its critical {c:.0} °C"
                ))
            ));
        }
        ok(json!({
            "anabolic_elevated": self.shared.elevated,
            "uptime_seconds": s.uptime.as_secs(),
            "uptime": fmt::duration(s.uptime),
            "processes": s.processes,
            "threads": s.threads,
            "handles": s.handles,
            "cpu": json::cpu_times(&s.cpu),
            "cpu_temperature_c": s.cpu_temperature.map(pct),
            "hottest_sensor": s
                .sensors
                .iter()
                .filter(|t| t.kind == SensorKind::Temperature)
                .max_by(|a, b| a.value.total_cmp(&b.value))
                .map(sensor_json),
            "logical_processors": s.cores.len(),
            "memory": memory_json(&snap),
            "disks": disks_json(&snap),
            "network": network_json(&snap),
            "gpus": gpus_json(&snap),
            "busiest": {
                "cpu_percent": top_by(&snap, n, |p| p.cpu as f64),
                "private_bytes": top_by(&snap, n, |p| p.private_bytes as f64),
                "disk_bps": top_by(&snap, n, |p| p.disk_read_rate + p.disk_write_rate),
                "network_bps": top_by(&snap, n, |p| p.net_rx_rate + p.net_tx_rate),
                "gpu_percent": top_by(&snap, n, |p| p.gpu as f64),
                "handles": top_by(&snap, n, |p| p.handles as f64),
            },
            "attention": attention,
            "sampled_every_ms": snap.interval.as_millis() as u64,
        }))
    }

    #[tool(
        description = "CPU: total and per logical processor (user, kernel, DPC, interrupt, \
                       clock), interrupt and context switch rates, the processor's name and \
                       topology. With trace_seconds > 0, also who ran on each core (threads and \
                       processes with their share), from a context switch trace.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn get_cpu(
        &self,
        Parameters(args): Parameters<Traced>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Some(refused) = self.refuse(McpKind::Read) {
            return refused;
        }
        let secs = args.trace_seconds.unwrap_or(0).min(30);
        let snap = self.traced(Trace::Cores, secs, &context).await;
        let s = &snap.system;
        let topology = blocking(anabolic_core::topology::topology).await;
        let cores: Vec<Value> =
            s.cores
                .iter()
                .enumerate()
                .map(|(i, c)| {
                    let mut core = json::cpu_times(c);
                    core["cpu"] = json!(i);
                    if let Some(t) = topology.cpus.get(i) {
                        core["physical_core"] = json!(t.core);
                        core["efficiency_class"] = json!(t.efficiency_class);
                        core["numa_node"] = json!(t.numa);
                    }
                    if let Some(a) = s.core_activity.get(i) {
                        core["processes"] =
                            json!(a.processes.iter().take(5).map(|u| json!({
                        "pid": u.pid, "name": &*u.name, "share_percent": pct(u.share),
                    })).collect::<Vec<_>>());
                        core["threads"] = json!(
                            a.threads
                                .iter()
                                .take(5)
                                .map(|u| json!({
                                    "pid": u.pid, "tid": u.tid, "process": &*u.name,
                                    "share_percent": pct(u.share),
                                }))
                                .collect::<Vec<_>>()
                        );
                    }
                    core
                })
                .collect();
        ok(json!({
            "name": anabolic_core::sysinfo::cpu_name(),
            "total": json::cpu_times(&s.cpu),
            "interrupts_per_second": s.cpu.interrupt_rate.round(),
            "dpcs_per_second": s.cpu.dpc_rate.round(),
            "context_switches_per_second": s.cpu.context_switch_rate.round(),
            "temperature_c": s.cpu_temperature.map(pct),
            "temperatures": s
                .sensors
                .iter()
                .filter(|t| &*t.device == sensors::CPU)
                .map(sensor_json)
                .collect::<Vec<_>>(),
            "physical_cores": topology.cores,
            "logical_processors": s.cores.len(),
            "per_logical_processor": cores,
            "who_ran_traced": !s.core_activity.is_empty(),
            "trace_error": s.core_trace_error,
            "busiest_processes": top_by(&snap, 10, |p| p.cpu as f64),
        }))
    }

    #[tool(
        description = "Memory right now: used, available, commit charge and limit, file cache, page \
                       files (swap on Linux), on Windows also the paged and non-paged pools and the \
                       standby, modified and free lists; and the 15 processes with the most private \
                       memory and the 10 with the largest working set. A live snapshot, cheap to \
                       call. For one process' memory in detail use get_process; for memory that \
                       keeps growing, get_leaks; for how it looked earlier, get_history.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn get_memory(&self) -> Result<CallToolResult, ErrorData> {
        if let Some(refused) = self.refuse(McpKind::Read) {
            return refused;
        }
        let snap = self.snapshot().await;
        let mut memory = memory_json(&snap);
        memory["page_files"] = json!(snap.system.page_files.iter().map(|p| json!({
            "path": p.path, "size_bytes": p.size, "used_bytes": p.used, "peak_bytes": p.peak,
        })).collect::<Vec<_>>());
        memory["most_private_bytes"] = json!(top_by(&snap, 15, |p| p.private_bytes as f64));
        memory["most_working_set_bytes"] = json!(top_by(&snap, 10, |p| p.working_set as f64));
        ok(memory)
    }

    #[tool(
        description = "Disks: every physical disk with its partitions (type, file system, \
                       where mounted, space) and volumes, activity, throughput, IOPS, \
                       response time, queue and temperature, and its health as the drive \
                       reports it (an NVMe drive's health log, a SATA drive's SMART data): a \
                       verdict with its reasons, wear used, hours, power cycles, unsafe \
                       shutdowns, data written, and the errors that mean it is failing; a \
                       sleeping drive is not woken to ask. With trace_seconds > 0, also which \
                       processes read and write each disk and which files, from a disk I/O \
                       trace.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn get_disks(
        &self,
        Parameters(args): Parameters<Traced>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Some(refused) = self.refuse(McpKind::Read) {
            return refused;
        }
        let secs = args.trace_seconds.unwrap_or(0).min(30);
        let snap = self.traced(Trace::Disks, secs, &context).await;
        let health = super::handler::blocking(anabolic_core::health::read).await;
        let mut disks = disks_json(&snap);
        for disk in &mut disks {
            let number = disk["disk"].as_u64().unwrap_or(u64::MAX) as u32;
            if let Some(h) = health.iter().find(|h| h.number == number) {
                disk["health"] = health_json(h);
            }
            if let Some(a) = snap.system.disk_activity.iter().find(|a| a.disk == number) {
                disk["processes"] = json!(a.processes.iter().take(15).map(|u| json!({
                    "pid": u.pid, "name": &*u.name,
                    "read_bps": u.io.read_rate.round(), "write_bps": u.io.write_rate.round(),
                    "response_ms": (u.io.response_ms * 10.0).round() / 10.0,
                })).collect::<Vec<_>>());
                disk["files"] = json!(a.files.iter().take(25).map(|f| json!({
                    "path": &*f.path, "pid": f.pid, "process": &*f.process,
                    "read_bps": f.io.read_rate.round(), "write_bps": f.io.write_rate.round(),
                    "response_ms": (f.io.response_ms * 10.0).round() / 10.0,
                })).collect::<Vec<_>>());
            }
        }
        ok(json!({
            "disks": disks,
            "read_bps": snap.system.disk_read_rate.round(),
            "write_bps": snap.system.disk_write_rate.round(),
            "per_process_traced": snap.system.disk_tracing,
            "trace_error": snap.system.disk_trace_error,
            "busiest_processes": top_by(&snap, 10, |p| p.disk_read_rate + p.disk_write_rate),
        }))
    }

    #[tool(
        description = "Temperatures, fan speeds and power draw: every sensor Anabolic reads (the \
                       processor's package and cores, GPUs, disks, memory modules, network \
                       adapters, thermal zones, fans), each with the hardware's high and \
                       critical marks and how close it is to them. On Windows only drivers may \
                       read the processor's own temperature: the firmware's thermal zones stand \
                       in where it has any (many desktops have none), and the processor's power \
                       comes from its energy meter.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn get_sensors(&self) -> Result<CallToolResult, ErrorData> {
        if let Some(refused) = self.refuse(McpKind::Read) {
            return refused;
        }
        let snap = self.snapshot().await;
        let s = &snap.system;
        ok(json!({
            "cpu_temperature_c": s.cpu_temperature.map(pct),
            "sensors": s.sensors.iter().map(sensor_json).collect::<Vec<_>>(),
        }))
    }

    #[tool(
        description = "GPUs right now: each adapter's usage, its engines (3D, copy, video...), \
                       dedicated (video) and shared memory, clocks, temperature and power, and \
                       for NVIDIA's also the power limit, performance state, what holds the clock \
                       back, memory controller load and PCIe traffic, as far as the driver \
                       reports them; the 10 processes using the GPU most, the 10 holding the most \
                       video memory, and those spilling: bytes a process wanted in the card's \
                       own memory but keeps in system memory as it is full (spilled_bytes, a \
                       common cause of stutter). A live snapshot; the list is empty on a machine \
                       without a GPU the system can read. get_process shows one process' use of \
                       each GPU; get_displays covers the monitors, get_sensors every \
                       temperature, get_hardware the processor and board.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn get_gpus(&self) -> Result<CallToolResult, ErrorData> {
        if let Some(refused) = self.refuse(McpKind::Read) {
            return refused;
        }
        let snap = self.snapshot().await;
        ok(json!({
            "gpus": gpus_json(&snap),
            "busiest_processes": top_by(&snap, 10, |p| p.gpu as f64),
            "most_gpu_memory_bytes": top_by(&snap, 10, |p| p.gpu_dedicated as f64),
            "spilling_bytes": top_by(&snap, 10, |p| p.gpu_spilled as f64),
        }))
    }

    #[tool(
        description = "Monitors right now: each one's name, GPU, connection and position, its \
                       resolution against its native one, its refresh rate against the best it \
                       offers at this resolution and at any, HDR and scaling. below_max_refresh and \
                       below_native_resolution are true for a monitor left below what it can do, \
                       such as a 144 Hz monitor running at 60 Hz, a common reason a game feels \
                       slow. The list is empty where no monitor is connected. For the GPU's load \
                       use get_gpus.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn get_displays(&self) -> Result<CallToolResult, ErrorData> {
        if let Some(refused) = self.refuse(McpKind::Read) {
            return refused;
        }
        let displays = blocking(anabolic_core::displays::displays).await;
        ok(json!({ "displays": displays.iter().map(|d| json!({
            "name": d.name,
            "device": d.device,
            "gpu": d.gpu,
            "connection": d.connection,
            "primary": d.primary,
            "position": [d.x, d.y],
            "resolution": [d.width, d.height],
            "native_resolution": [d.native.0, d.native.1],
            "refresh_hz": (d.refresh_hz * 100.0).round() / 100.0,
            "max_refresh_hz_at_this_resolution": d.max_hz_here,
            "max_refresh_hz": d.max_hz,
            "below_max_refresh": d.below_max(),
            "below_native_resolution": d.below_native(),
            "hdr_supported": d.hdr_supported,
            "hdr_on": d.hdr_on,
            "bits_per_color": d.bits_per_color,
            "scale_percent": d.scale_pct,
        })).collect::<Vec<_>>() }))
    }

    #[tool(
        description = "What the machine is built from, which does not change while it runs: the \
                       processor (model, cores, caches, clocks, features, virtualisation), the \
                       board and BIOS, the memory modules (size, rated and configured speed, maker, \
                       part number) and the core topology (which cores are performance and which \
                       efficiency cores). Use it to identify the hardware or to spot memory running \
                       below its rated speed; for what the processor and memory are doing now use \
                       get_cpu and get_memory, for temperatures get_sensors.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn get_hardware(&self) -> Result<CallToolResult, ErrorData> {
        if let Some(refused) = self.refuse(McpKind::Read) {
            return refused;
        }
        let hw = blocking(anabolic_core::hwinfo::hardware_info).await;
        let c = &hw.cpu;
        let mut classes: Vec<u8> = hw
            .topology
            .cpus
            .iter()
            .map(|c| c.efficiency_class)
            .collect();
        classes.sort_unstable();
        classes.dedup();
        ok(json!({
            "cpu": {
                "brand": c.brand,
                "vendor": c.vendor,
                "family": c.family, "model": c.model, "stepping": c.stepping,
                "socket": c.socket,
                "sockets": c.sockets,
                "cores": c.cores,
                "threads": c.threads,
                "numa_nodes": c.numa_nodes,
                "base_mhz": c.base_mhz,
                "max_mhz": c.max_mhz,
                "caches": c.caches.iter().map(|(name, kb, count)| json!({
                    "cache": name, "size_kb": kb, "count": count,
                })).collect::<Vec<_>>(),
                "features": c.features,
                "virtualization_enabled": c.virtualization_enabled,
                "hypervisor_present": c.hypervisor_present,
                "microcode": c.microcode,
            },
            "board": {
                "manufacturer": hw.board.manufacturer,
                "product": hw.board.product,
                "bios_vendor": hw.board.bios_vendor,
                "bios_version": hw.board.bios_version,
                "bios_date": hw.board.bios_date,
            },
            "memory": {
                "installed_bytes": hw.memory.installed,
                "slots": hw.memory.slots,
                "max_capacity_bytes": hw.memory.max_capacity,
                "error_correction": hw.memory.error_correction,
                "modules": hw.memory.modules.iter().map(|m| json!({
                    "slot": m.locator, "bank": m.bank, "size_bytes": m.size, "kind": m.kind,
                    "form_factor": m.form_factor, "rated_mts": m.speed,
                    "running_mts": m.configured_speed, "manufacturer": m.manufacturer,
                    "part_number": m.part_number, "rank": m.rank, "voltage_mv": m.voltage_mv,
                })).collect::<Vec<_>>(),
            },
            "topology": {
                "physical_cores": hw.topology.cores,
                "logical_processors": hw.topology.cpus.len(),
                "efficiency_classes": classes,
            },
        }))
    }

    #[tool(
        description = "Stutters: frame rate, 1 % lows, frame times and stutter counts of every \
                       program that draws (games), the latest stutters, and DPC/ISR time per \
                       driver (LatencyMon style) with the longest spikes. Watches for \
                       watch_seconds first (default 5) if the trace was not already running. No \
                       game is opened.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn get_stutters(
        &self,
        Parameters(args): Parameters<Watch>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Some(refused) = self.refuse(McpKind::Read) {
            return refused;
        }
        let secs = args.watch_seconds.unwrap_or(5).min(60);
        let snap = self.traced(Trace::Frames, secs, &context).await;
        let s = &snap.system;
        let frames = s.frames.as_ref().map(|f| {
            json!({
                "programs": f.processes.iter().map(|p| json!({
                    "pid": p.pid, "name": &*p.name, "api": format!("{:?}", p.api),
                    "fps": (p.fps * 10.0).round() / 10.0,
                    "low_1_percent_fps": (p.low_fps * 10.0).round() / 10.0,
                    "average_frame_ms": (p.avg_ms * 100.0).round() / 100.0,
                    "p99_frame_ms": (p.p99_ms * 100.0).round() / 100.0,
                    "worst_frame_ms": (p.max_ms * 100.0).round() / 100.0,
                    "stutters": p.stutters,
                    "window": p.window.as_ref().map(|w| json!({
                        "monitor": &*w.monitor, "refresh_hz": w.refresh_hz,
                        "size": [w.width, w.height], "fullscreen": w.fullscreen,
                        "in_front": w.foreground,
                    })),
                })).collect::<Vec<_>>(),
                "latest_stutters": f.stutters.iter().rev().take(30).map(|st| json!({
                    "at": json::system_time(st.at), "pid": st.pid, "name": &*st.name,
                    "frame_ms": (st.frame_ms * 10.0).round() / 10.0,
                    "typical_ms": (st.typical_ms * 10.0).round() / 10.0,
                })).collect::<Vec<_>>(),
                "lost_events": f.lost_events,
            })
        });
        let latency = s.latency.as_ref().map(|l| json!({
            "measured_seconds": json::secs(l.measured),
            "drivers": l.drivers.iter().take(20).map(|d| json!({
                "driver": &*d.driver, "path": &*d.path,
                "dpc": { "count": d.dpc.count, "per_second": d.dpc.per_sec.round(),
                         "busy_percent": pct(d.dpc.busy * 100.0), "longest_us": d.dpc.highest_us.round() },
                "isr": { "count": d.isr.count, "per_second": d.isr.per_sec.round(),
                         "busy_percent": pct(d.isr.busy * 100.0), "longest_us": d.isr.highest_us.round() },
            })).collect::<Vec<_>>(),
            "longest_spikes": l.spikes.iter().take(20).map(|sp| json!({
                "at": json::system_time(sp.at), "driver": &*sp.driver,
                "kind": format!("{:?}", sp.kind), "cpu": sp.cpu, "us": sp.us.round(),
            })).collect::<Vec<_>>(),
            "highest_us_per_cpu": l.per_cpu_highest_us.iter().map(|u| u.round()).collect::<Vec<_>>(),
        }));
        ok(json!({
            "frames": frames,
            "frame_trace_error": s.frame_trace_error,
            "driver_latency": latency,
            "latency_trace_error": s.latency_trace_error,
        }))
    }

    #[tool(
        description = "Lists the days the history holds, each with its date and size on disk, to \
                       pick one for get_history. The history is what Anabolic records every 10 \
                       seconds while its window runs (also hidden in the notification area): the \
                       machine's totals and the processes that led. It keeps 7 days unless Settings \
                       says otherwise (1 to 90); the list is empty when the history is turned off. \
                       Call it first when the user asks about an earlier time.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn list_history_days(&self) -> Result<CallToolResult, ErrorData> {
        if let Some(refused) = self.refuse(McpKind::Read) {
            return refused;
        }
        let Some(dir) = self.shared.data_dir.as_ref().map(|d| d.join("history")) else {
            return fail("Anabolic has no data folder here.");
        };
        let days = blocking(move || anabolic_core::recorder::days(&dir)).await;
        ok(
            json!({ "days": days.iter().map(|d| json!({ "date": d.date, "bytes": d.bytes })).collect::<Vec<_>>() }),
        )
    }

    #[tool(
        description = "One program over the last days, whatever its processes and PIDs were: \
                       each day's processor time (in seconds of one core), most private memory, \
                       disk and I/O and network bytes, and each hour's CPU share of the machine \
                       (average and busiest ten seconds), memory and bytes moved. From the \
                       history, which records every program's minutes while Anabolic runs. Use \
                       it for \"is it always like this\" or \"when did it start using so \
                       much\"; get_history says what the whole machine did at a time.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn get_program_history(
        &self,
        Parameters(args): Parameters<ProgramHistoryArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Some(refused) = self.refuse(McpKind::Read) {
            return refused;
        }
        let Some(dir) = self.shared.data_dir.as_ref().map(|d| d.join("history")) else {
            return fail("Anabolic has no data folder, so it keeps no history.");
        };
        let days = args.days.unwrap_or(7).clamp(1, 31) as usize;
        let name = args.name.trim().to_string();
        let wanted = name.clone();
        let records =
            blocking(move || anabolic_core::recorder::program_history(&dir, &wanted, days)).await;
        if records.is_empty() {
            return ok(json!({
                "name": name,
                "note": "Nothing recorded for this program: Anabolic records each program's \
                         minutes while it runs (from 0.8 on), under its file name.",
            }));
        }
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get()) as f64;
        // Each hour and each day added up: the minutes would be too many.
        // (hour, CPU percent-seconds, seconds, CPU peak, private peak,
        // disk and I/O bytes, network bytes, GPU memory peak)
        type Hour = (u64, f64, f64, f32, u64, u64, u64, u64);
        let mut hours: Vec<Hour> = Vec::new();
        for r in &records {
            let hour = r.start - r.start % 3600;
            if hours.last().is_none_or(|h| h.0 != hour) {
                hours.push((hour, 0.0, 0.0, 0.0, 0, 0, 0, 0));
            }
            let h = hours.last_mut().unwrap();
            h.1 += r.cpu_avg as f64 * r.secs as f64;
            h.2 += r.secs as f64;
            h.3 = h.3.max(r.cpu_max);
            h.4 = h.4.max(r.private);
            h.5 += r.disk.max(r.io);
            h.6 += r.net;
            h.7 = h.7.max(r.gpu_memory);
        }
        let at = |unix: u64| {
            anabolic_core::sysinfo::local_time((unix as i64 + 11_644_473_600) * 10_000_000)
        };
        let mut by_day: Vec<(String, f64, u64, u64, u64, u32, u64)> = Vec::new();
        for r in &records {
            let day = anabolic_core::recorder::local_day(r.start).0;
            if by_day.last().is_none_or(|d| d.0 != day) {
                by_day.push((day, 0.0, 0, 0, 0, 0, 0));
            }
            let d = by_day.last_mut().unwrap();
            d.1 += r.cpu_avg as f64 / 100.0 * r.secs as f64 * cores;
            d.2 = d.2.max(r.private);
            d.3 += r.disk.max(r.io);
            d.4 += r.net;
            d.5 += 1;
            d.6 = d.6.max(r.gpu_memory);
        }
        ok(json!({
            "name": name,
            "days": by_day.iter().rev().map(|d| json!({
                "date": d.0,
                "cpu_core_seconds": d.1.round(),
                "private_max_bytes": d.2,
                "disk_and_io_bytes": d.3,
                "network_bytes": d.4,
                "gpu_memory_max_bytes": d.6,
                "minutes_recorded": d.5,
            })).collect::<Vec<_>>(),
            "hours": hours.iter().map(|h| json!({
                "hour": at(h.0),
                "cpu_percent_of_machine": ((h.1 / h.2.max(1.0)) * 100.0).round() / 100.0,
                "cpu_percent_busiest_10s": (h.3 as f64 * 100.0).round() / 100.0,
                "private_max_bytes": h.4,
                "disk_and_io_bytes": h.5,
                "network_bytes": h.6,
                "gpu_memory_max_bytes": h.7,
            })).collect::<Vec<_>>(),
        }))
    }

    #[tool(
        description = "What happened at a time: the history's samples for a day (or part of one), \
                       each with CPU, memory, commit, disk and network totals, the GPU, the \
                       processes that led, and the processes that started, exited or hung. \
                       Answers \"why was the PC slow at 14:32\".",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn get_history(
        &self,
        Parameters(args): Parameters<HistoryQuery>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Some(refused) = self.refuse(McpKind::Read) {
            return refused;
        }
        let Some(dir) = self.shared.data_dir.as_ref().map(|d| d.join("history")) else {
            return fail("Anabolic has no data folder here.");
        };
        let date = args.date.clone().unwrap_or_else(|| {
            anabolic_core::recorder::local_day(anabolic_core::recorder::unix_now()).0
        });
        let from = match args.from.as_deref().map(time_of_day) {
            Some(None) => return fail("from must be HH:MM (24-hour, local time)."),
            Some(Some(s)) => s,
            None => 0,
        };
        let to = match args.to.as_deref().map(time_of_day) {
            Some(None) => return fail("to must be HH:MM (24-hour, local time)."),
            Some(Some(s)) => s + 59,
            None => 86_400,
        };
        let top = args.top.unwrap_or(3).min(10) as usize;
        let limit = args.limit.unwrap_or(120).clamp(1, 2000) as usize;
        let day = date.clone();
        let buckets = match blocking(move || anabolic_core::recorder::load(&dir, &day)).await {
            Ok(b) => b,
            Err(e) => return fail(format!("No history for {date}: {e}")),
        };
        let chosen: Vec<_> = buckets
            .iter()
            .filter(|b| {
                let (_, secs) = anabolic_core::recorder::local_day(b.start);
                (from..=to).contains(&secs)
            })
            .collect();
        let skipped = chosen.len().saturating_sub(limit);
        let samples: Vec<Value> = chosen[skipped..]
            .iter()
            .map(|b| {
                let mut procs: Vec<_> = b.processes.iter().collect();
                procs.sort_by(|a, b| b.cpu_avg.total_cmp(&a.cpu_avg));
                json!({
                    "at": json::unix(b.start),
                    "seconds": b.secs,
                    "cpu_average_percent": pct(b.cpu_avg),
                    "cpu_max_percent": pct(b.cpu_max),
                    "memory_used_bytes": b.memory_used,
                    "memory_total_bytes": b.memory_total,
                    "commit_bytes": b.commit,
                    "disk_read_bytes": b.disk_read,
                    "disk_write_bytes": b.disk_write,
                    "disk_active_percent": pct(b.disk_active),
                    "net_received_bytes": b.net_rx,
                    "net_sent_bytes": b.net_tx,
                    "gpu_max_percent": pct(b.gpu_max),
                    "gpu_memory_max_bytes": b.gpu_memory,
                    "gpu_spilled_max_bytes": b.gpu_spilled,
                    "leading_processes": procs.iter().take(top).map(|p| json!({
                        "pid": p.pid, "name": &*p.name,
                        "cpu_average_percent": pct(p.cpu_avg), "cpu_max_percent": pct(p.cpu_max),
                        "private_bytes": p.private, "io_bytes": p.io, "disk_bytes": p.disk,
                        "net_bytes": p.net, "gpu_average_percent": pct(p.gpu_avg),
                        "gpu_memory_max_bytes": p.gpu_memory,
                    })).collect::<Vec<_>>(),
                    "started": b.started.iter().map(|e| json!({ "pid": e.pid, "name": &*e.name, "count": e.count })).collect::<Vec<_>>(),
                    "exited": b.exited.iter().map(|e| json!({ "pid": e.pid, "name": &*e.name, "count": e.count })).collect::<Vec<_>>(),
                    "not_responding": b.hung.iter().map(|e| json!({ "pid": e.pid, "name": &*e.name })).collect::<Vec<_>>(),
                })
            })
            .collect();
        ok(json!({
            "date": date,
            "samples": samples,
            "earlier_samples_left_out": skipped,
        }))
    }
}
