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
pub struct VmArgs {
    /// Also Hyper-V's virtual machines that are off or saved (default: only
    /// those that are on).
    pub all: Option<bool>,
    /// Also the processes in WSL's running distributions, the one with
    /// most in memory first (default false): name, where it runs (the
    /// distribution, or the Docker container), memory, processor share and
    /// command line.
    pub processes: Option<bool>,
    /// How many of those processes to list (default 30, at most 500).
    pub limit: Option<u32>,
    /// Also what Docker keeps on its disk and how much of it nothing uses:
    /// images, build cache, volumes, containers, as `docker system df`
    /// counts them (default false). The engine takes some seconds over it.
    pub space: Option<bool>,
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
/// A virtual machine: what it is called, its state, and what it holds.
fn machine_json(vm: &anabolic_core::vms::Vm, snap: &Snapshot) -> Value {
    let mut row = json!({
        "name": vm.name,
        "kind": vm.kind.label(),
        "state": vm.state,
    });
    if let Some(bytes) = anabolic_core::vms::holds(vm, &snap.processes) {
        row["memory_bytes"] = json!(bytes);
    }
    // Of one whose memory is a process's: what the commit limit counts,
    // in memory or not.
    if let Some(bytes) = anabolic_core::vms::committed(vm, &snap.processes) {
        row["set_aside_bytes"] = json!(bytes);
    }
    // Its vmmem: the machine's processor time is counted there, and it
    // is as old as the machine has run.
    let now = anabolic_core::sysinfo::now_filetime();
    if let Some(up) = anabolic_core::vms::up(vm, &snap.processes, now) {
        row["up"] = json!(fmt::days(up));
    }
    if let Some(p) = anabolic_core::vms::memory_process(vm, &snap.processes) {
        row["cpu_percent"] = json!(pct(p.cpu));
        row["vmmem_pid"] = json!(p.pid);
    }
    // Not told of WSL's where Anabolic is not elevated.
    if !vm.id.is_empty() {
        row["id"] = json!(vm.id);
    }
    row
}

/// A share of processors in percent, to two places: with many processors
/// a process's share is small.
fn share(percent: f32) -> f64 {
    (f64::from(percent) * 100.0).round() / 100.0
}

/// A distribution of WSL: what it is, what keeps it running, and its disk.
fn distribution_json(d: &anabolic_core::vms::Distribution) -> Value {
    // In the order a table of them reads best: it shows the first few.
    let mut row = json!({
        "name": d.name,
        "running": d.running,
    });
    if let Some(os) = &d.os {
        row["system"] = json!(os);
    }
    // The programs started from Windows in it: WSL keeps it running while
    // one of them does.
    if !d.kept_by.is_empty() {
        row["kept_running_by"] = json!(d.kept_by.join(", "));
    } else if d.in_use == Some(true) {
        row["kept_running_by"] = json!("a program started from Windows");
    } else if d.in_use == Some(false) {
        row["kept_running_by"] = json!("nothing started from Windows");
    }
    if let Some(n) = d.processes {
        row["processes"] = json!(n);
    }
    if let Some(disk) = &d.disk {
        row["disk_file_takes_bytes"] = json!(disk.size);
    }
    if let Some(used) = d.used {
        row["linux_uses_bytes"] = json!(used);
    }
    // A disk's file only grows: what Linux frees in it stays the file's
    // until it is compacted.
    if let Some(slack) = d.slack().filter(|slack| *slack > 0) {
        row["unused_in_disk_file_bytes"] = json!(slack);
    }
    if let Some(disk) = &d.disk {
        row["disk_file"] = json!(disk.path);
    }
    row["default"] = json!(d.default);
    row["wsl_version"] = json!(d.version);
    if d.seldom {
        row["note"] = json!(
            "Nothing started from Windows runs in it, so WSL stops it within seconds unless \
             its files are open. Reading them counts as that: it is read once and then left \
             alone for a minute and a half, and what is told here is from that reading."
        );
    }
    row
}

/// A process in Linux, with the name of its container where Docker has it.
fn linux_process_json(
    p: &anabolic_core::vms::LinuxProcess,
    docker: Option<&anabolic_core::vms::Docker>,
) -> Value {
    let mut row = json!({
        "name": p.name,
        "pid": p.pid,
        "memory_bytes": p.memory,
    });
    if let Some(cpu) = p.cpu {
        row["cpu_percent"] = json!(share(cpu));
    }
    row["threads"] = json!(p.threads);
    row["distribution"] = json!(p.distribution);
    if let Some(id) = &p.container {
        row["container"] = match docker.and_then(|d| d.by_id(id)) {
            Some(container) => json!(container.name),
            None => json!(id.chars().take(12).collect::<String>()),
        };
    }
    if let Some(command) = &p.command {
        row["command_line"] = json!(command);
    }
    row
}

fn wsl_json(
    wsl: &anabolic_core::vms::Wsl,
    snap: &Snapshot,
    docker: Option<&anabolic_core::vms::Docker>,
    limit: usize,
) -> Value {
    let mut out = match wsl.memory_limit {
        Some(limit) => json!({
            "memory_limit_bytes": limit,
            "memory_limit_from": ".wslconfig",
        }),
        None => json!({
            "memory_limit_bytes": snap.system.memory.total / 2,
            "memory_limit_from": "WSL's default: half of this PC's memory",
        }),
    };
    if let Some(reclaim) = &wsl.reclaim {
        out["gives_memory_back"] = json!(reclaim);
    }
    // What Linux says of the machine's memory: what is only cached files
    // comes back when WSL is asked for it.
    if let Some(linux) = wsl.linux {
        out["linux_programs_use_bytes"] = json!(linux.used);
        out["linux_keeps_files_cached_bytes"] = json!(linux.cache);
        out["linux_free_bytes"] = json!(linux.free);
        out["linux_sees_bytes"] = json!(linux.total);
        if linux.swap > 0 {
            out["linux_swap_bytes"] = json!(linux.swap);
            out["linux_swap_used_bytes"] = json!(linux.swap_used);
        }
    }
    if let Some(version) = &wsl.version {
        out["wsl"] = json!(version);
    }
    if let Some(machine) = &wsl.machine {
        if let Some(kernel) = &machine.kernel {
            out["kernel"] = json!(kernel);
        }
        if machine.processors > 0 {
            out["processors"] = json!(machine.processors);
        }
        // How many programs ran or waited to run: as many as there are
        // processors is all of them busy.
        if let Some(load) = machine.load {
            out["load_over_1_5_15_minutes"] = json!(load.map(share));
        }
        // The share of the last ten seconds in which programs waited.
        if let Some(short) = machine.memory_pressure {
            out["programs_waited_for_memory_percent"] = json!(share(short.now));
        }
        if let Some(short) = machine.disk_pressure {
            out["programs_waited_for_disk_percent"] = json!(share(short.now));
        }
    }
    if !wsl.settings.is_empty() {
        out["wslconfig"] = Value::Object(
            wsl.settings
                .iter()
                .map(|(key, value)| (key.clone(), json!(value)))
                .collect(),
        );
    }
    out["distributions"] = json!(
        wsl.distributions
            .iter()
            .map(distribution_json)
            .collect::<Vec<_>>()
    );
    if let Some(processes) = &wsl.processes {
        let not_listed = processes.len().saturating_sub(limit) + wsl.processes_more;
        out["linux_processes"] = json!(
            processes
                .iter()
                .take(limit)
                .map(|p| linux_process_json(p, docker))
                .collect::<Vec<_>>()
        );
        if not_listed > 0 {
            out["linux_processes_not_listed"] = json!(not_listed);
        }
    }
    out
}

/// One kind of what Docker keeps on its disk.
fn stored_json(stored: &anabolic_core::vms::Stored) -> Value {
    json!({
        "count": stored.count,
        "in_use": stored.in_use,
        "size_bytes": stored.size,
        "used_by_nothing_bytes": stored.unused,
    })
}

/// A container of Docker's with what it uses.
fn container_json(c: &anabolic_core::vms::Container) -> Value {
    // In the order a table of them reads best: it shows the first few.
    let mut row = json!({ "name": c.name });
    if let Some(cpu) = c.cpu {
        row["cpu_percent"] = json!(share(cpu));
    }
    if let Some(bytes) = c.memory {
        row["memory_bytes"] = json!(bytes);
    }
    if let Some(limit) = c.memory_limit {
        row["memory_limit_bytes"] = json!(limit);
    }
    if let Some(rates) = &c.rates {
        row["net_receive_bps"] = json!(rates.received.round());
        row["net_send_bps"] = json!(rates.sent.round());
        row["disk_read_bps"] = json!(rates.read.round());
        row["disk_write_bps"] = json!(rates.written.round());
    }
    row["status"] = json!(c.status);
    // The ports of this PC that lead into it.
    if !c.ports.is_empty() {
        row["ports"] = json!(c.ports.join(", "));
    }
    row["image"] = json!(c.image);
    if let Some(tasks) = c.tasks {
        row["threads"] = json!(tasks);
    }
    if let Some(project) = &c.project {
        row["compose_project"] = json!(project);
    }
    if let Some(service) = &c.service {
        row["compose_service"] = json!(service);
    }
    row
}

fn docker_json(docker: &anabolic_core::vms::Docker, vms: &anabolic_core::vms::Vms) -> Value {
    use anabolic_core::vms::Place;
    let mut out = json!({ "engine": docker.engine });
    if let Some(platform) = &docker.platform {
        out["platform"] = json!(platform);
    }
    match &docker.place {
        Place::Wsl => out["containers_run_in"] = json!("WSL 2's virtual machine"),
        Place::Machine(id) => {
            if let Some(vm) = vms.by_id(id) {
                out["containers_run_in"] = json!(format!("the virtual machine {}", vm.name));
            }
        }
        Place::Unknown => {}
    }
    out["memory_bytes"] = json!(docker.memory());
    if docker.more > 0 {
        out["containers_not_listed"] = json!(docker.more);
    }
    out["containers"] = json!(
        docker
            .containers
            .iter()
            .map(container_json)
            .collect::<Vec<_>>()
    );
    if !docker.stopped.is_empty() {
        out["containers_not_running"] = json!(
            docker
                .stopped
                .iter()
                .map(|c| json!({ "name": c.name, "status": c.status, "image": c.image }))
                .collect::<Vec<_>>()
        );
    }
    if docker.stopped_more > 0 {
        out["containers_not_running_not_listed"] = json!(docker.stopped_more);
    }
    // The file on a Windows drive all of it is kept in. It only grows.
    if let Some(disk) = &docker.disk {
        out["disk_file"] = json!(disk.path);
        out["disk_file_takes_bytes"] = json!(disk.size);
    }
    if let Some(space) = &docker.space {
        out["keeps_on_disk"] = json!({
            "size_bytes": space.size(),
            "used_by_nothing_bytes": space.unused(),
            "images": stored_json(&space.images),
            "build_cache": stored_json(&space.build_cache),
            "volumes": stored_json(&space.volumes),
            "containers": stored_json(&space.containers),
        });
    }
    out
}

/// How many machines are on and what they hold together, as far as that
/// is told (`told` of them say).
fn machines_summary(on: usize, told: usize, held: u64) -> String {
    let held = fmt::bytes(held);
    match (on, told) {
        (0, _) => "No virtual machine is on".to_string(),
        (1, 1) => format!("1 virtual machine is on, holding {held}"),
        (1, _) => "1 virtual machine is on; what it holds is not told".to_string(),
        (n, t) if t == n => format!("{n} virtual machines are on, holding {held} together"),
        (n, 0) => format!("{n} virtual machines are on; what they hold is not told"),
        (n, t) => format!(
            "{n} virtual machines are on; {t} of them hold {held} together, and what the \
             rest hold is not told"
        ),
    }
}

/// The most processes of Linux listed when none is asked for, and at all.
const LINUX_PROCESSES: usize = 30;
const LINUX_PROCESSES_MOST: usize = 500;

/// Whether a second reading would tell more: what is a rate (a
/// container's processor share, what it sends and writes, a Linux
/// process's share) takes two.
fn rates_missing(vms: &anabolic_core::vms::Vms) -> bool {
    let containers = vms
        .docker
        .as_ref()
        .is_some_and(|d| d.containers.iter().any(|c| c.rates.is_none()));
    let processes = vms
        .wsl
        .as_ref()
        .and_then(|wsl| wsl.processes.as_ref())
        .is_some_and(|all| !all.is_empty() && all.iter().all(|p| p.cpu.is_none()));
    containers || processes
}

/// The virtual machines and what is in them; `all`: also those that are
/// off. `limit`: the most processes of Linux listed.
fn vms_json(vms: &anabolic_core::vms::Vms, snap: &Snapshot, all: bool, limit: usize) -> Value {
    let on: Vec<&anabolic_core::vms::Vm> = vms.machines.iter().filter(|m| m.on).collect();
    let held: Vec<u64> = on
        .iter()
        .filter_map(|m| anabolic_core::vms::holds(m, &snap.processes))
        .collect();
    let mut out = json!({
        "summary": machines_summary(on.len(), held.len(), held.iter().sum()),
    });
    let off = vms.machines.len() - on.len();
    if !all && off > 0 {
        out["off_and_not_listed"] = json!(off);
    }
    if !vms.notes.is_empty() {
        out["notes"] = json!(vms.notes);
    }
    out["virtual_machines"] = json!(
        vms.machines
            .iter()
            .filter(|m| all || m.on)
            .map(|m| machine_json(m, snap))
            .collect::<Vec<_>>()
    );
    if let Some(wsl) = &vms.wsl {
        out["wsl"] = wsl_json(wsl, snap, vms.docker.as_ref(), limit);
    }
    if let Some(docker) = &vms.docker {
        out["docker"] = docker_json(docker, vms);
    }
    out
}

/// For a process of a virtual machine (vmmem, vmwp.exe): which machine,
/// and what is in it. None for every other process.
pub(super) async fn virtual_machine_of(
    p: &anabolic_core::ProcessInfo,
    snap: &Snapshot,
) -> Option<Value> {
    use anabolic_core::vms::{Role, VmKind, Which};
    let (which, role) = anabolic_core::vms::of_process(p)?;
    let wsl_on = anabolic_core::vms::wsl_runs(&snap.processes);
    let vms = blocking(move || anabolic_core::vms::read(wsl_on)).await;
    let this = match role {
        Role::Memory => "the machine's memory and processor time, shown as a process",
        Role::Worker => "the worker that runs the machine",
    };
    let Some(vm) = vms.find(&which) else {
        let mut out = json!({ "this_process_is": this });
        match &which {
            Which::Id(id) => out["id"] = json!(id),
            Which::Name { .. } => {
                out["which_machine"] =
                    json!("told to an administrator only: Anabolic does not run as one");
            }
        }
        if !vms.notes.is_empty() {
            out["notes"] = json!(vms.notes);
        }
        return Some(out);
    };
    let mut out = machine_json(vm, snap);
    out["this_process_is"] = json!(this);
    if vm.kind == VmKind::Wsl
        && let Some(wsl) = &vms.wsl
    {
        out["wsl"] = wsl_json(wsl, snap, vms.docker.as_ref(), LINUX_PROCESSES);
    }
    if let Some(docker) = vms.docker_in(vm) {
        out["docker"] = docker_json(docker, &vms);
    }
    Some(out)
}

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

const VMS: &str = "The virtual machines of this PC and what is in them. Windows shows a virtual \
machine as a process called vmmem (vmmemWSL for the one WSL 2 runs Linux in) and does not say \
whose it is; one of Hyper-V's shows no memory there at all, so what it holds is in no process. \
This names each: Hyper-V's by its name in Hyper-V Manager, with its state, the memory it holds \
now and how long it has run; one whose memory is a process's (WSL's) also with what Windows has \
set aside for it (set_aside_bytes), which is what the commit limit counts: Windows takes out of \
memory what such a machine has not touched for long, so this can be many times what it has in \
memory; WSL's with the most memory it may take and what else .wslconfig \
sets, how it gives memory back, and what Linux itself says: how much its programs use and how \
much is only files kept cached (linux_keeps_files_cached_bytes), which Windows gets back when \
WSL drops it (`wsl --shutdown` ends the machine; autoMemoryReclaim in .wslconfig has WSL do it \
when idle), its swap, load and kernel, and whether its programs wait for memory or disk. Each \
distribution with what it is, whether it runs and what keeps it running (kept_running_by: the \
programs started from Windows in it, a terminal's shell, an editor's server, Docker's own; WSL \
stops a distribution a few seconds after the last of them ends), and the file on a Windows \
drive that is its disk with what Linux uses in it: such a file only grows, so it can be far \
larger than its content (unused_in_disk_file_bytes) until it is compacted with WSL shut down. \
Docker's containers, largest first, each with image, status, ports, memory and its \
limit, and from the second reading on (this tool takes one itself, a second later, when it has \
to) the share of all the machine's processors it uses (`docker stats` counts one processor as \
100 %) and what it sends, receives, reads and writes; those not running; and the file Docker \
keeps everything in. With space=true, what Docker keeps there as `docker system df` counts it, \
and how much of each kind nothing uses: `docker image prune -a`, `docker builder prune`, \
`docker volume prune -a` (this one deletes data for good) and `docker container prune` remove \
that; this tool runs none of them. With processes=true, the processes in the running \
distributions as Linux tells them, each with the container it belongs to. Use it when vmmem or \
vmmemWSL takes memory or processor time, when more memory is in use than the processes account \
for, when a drive fills up and ext4.vhdx or Docker's disk file is large, or to see what runs \
in WSL and Docker without opening a shell there. It only reads, from outside: nothing is run in \
a virtual machine, a distribution or a container, and a distribution that does not run is not \
started. Hyper-V's names need Anabolic running as administrator, or an account that may manage \
Hyper-V; the rest is told to any account. Windows only.";

const SLEEP: &str = "What keeps this PC awake and what may wake it, in one answer. Who asks \
Windows now to stay awake or to keep the screen on (programs, services, drivers), each with its \
reason in its own words, as `powercfg /requests` prints them (one that asks for both is in \
both lists); for a sound device's driver, the \
programs that have sound running on it; what the power plan does without input (screen off, \
sleep, hibernate) and how this PC sleeps (the old way, S3, or modern standby); the timers set to \
wake it and the devices allowed to (`powercfg /waketimers`, `/devicequery wake_armed`); and the \
last times it slept and woke, with what woke it (the System log). Use it when a PC does not go \
to sleep, its screen never turns off, or it is on again by itself at night. A request holds off \
only the sleep that comes by itself: sleep the user chooses still happens. Who asks and the \
wake timers need Anabolic running as administrator; the rest is told to any account. It only \
reads, and opens no process. Windows only.";

/// Who asks, for a request or a wake timer.
fn asker_json(asker: &anabolic_core::awake::Asker) -> Value {
    use anabolic_core::awake::Asker;
    let mut out = json!({
        "who": asker.name(),
        "kind": asker.kind().to_lowercase(),
    });
    match asker {
        Asker::Program { pid, .. } => out["pid"] = json!(pid),
        Asker::Service { pid, path, name } => {
            out["pid"] = json!(pid);
            if name.is_some() {
                out["hosted_in"] = json!(path.rsplit('\\').next().unwrap_or(path));
            }
        }
        Asker::Driver { device, .. } => {
            if !device.is_empty() {
                out["device"] = json!(device);
            }
        }
    }
    if asker.nameless() {
        out["note"] = json!(
            "It asks the old way, without a name: Windows cannot say which driver it is \
             (powercfg lists it as Legacy Kernel Caller)."
        );
    }
    out
}

/// What keeps the PC awake and what may wake it.
fn sleep_json(a: &anabolic_core::awake::Awake, snap: &Snapshot) -> Value {
    use anabolic_core::awake::{self, Effect, Request};
    let row = |r: &Request| -> Value {
        let mut row = asker_json(&r.asker);
        row["asks"] = json!(
            r.asks
                .iter()
                .map(|a| a.label())
                .collect::<Vec<_>>()
                .join(", ")
        );
        if let Some(reason) = &r.reason {
            row["reason"] = json!(reason);
        }
        if r.times > 1 {
            row["requests"] = json!(r.times);
        }
        if !r.sound.is_empty() {
            row["sound"] = json!(
                r.sound
                    .iter()
                    .map(|s| json!({
                        "endpoint": s.endpoint,
                        "recording": s.recording,
                        "programs": crate::awake_view::sound_names(snap, &s.pids),
                    }))
                    .collect::<Vec<_>>()
            );
        }
        row
    };
    let requests = |effect: Effect| -> Vec<Value> { a.with(effect).into_iter().map(row).collect() };
    let mut out = json!({
        "verdict": a.verdict(),
        "sleeps": if a.modern {
            "the modern way: standby with the network on (S0)"
        } else if a.can_sleep {
            "the old way: everything off but the memory (S3)"
        } else {
            "not at all: the firmware offers no sleep"
        },
        "hibernation": if a.can_hibernate { "on" } else { "off" },
    });
    if !a.notes.is_empty() {
        out["notes"] = json!(a.notes);
    }
    if a.requests.is_some() {
        out["holds_sleep_off"] = json!(requests(Effect::NoSleep));
        let away = requests(Effect::AwayMode);
        if !away.is_empty() {
            out["turns_sleep_into_away_mode"] = json!(away);
        }
        // Every request that asks for the screen: one that holds sleep off
        // as well is in both lists.
        out["keeps_screen_on"] = json!(a.for_screen().into_iter().map(row).collect::<Vec<_>>());
        out["asks_for_something_else"] = json!(requests(Effect::Neither));
    }
    if let Some(plan) = &a.plan {
        let after = |secs: Option<u32>| secs.map(awake::span);
        out["power_plan"] = json!({
            "name": plan.name,
            "on_battery": plan.on_battery,
            "screen_off_after": after(plan.screen_off),
            "sleep_after": after(plan.sleep),
            "hibernate_after": after(plan.hibernate),
            "wake_timers": plan.wake_timers.map(awake::wake_timers_label),
        });
    }
    if let Some(timers) = &a.timers {
        out["wake_timers"] = json!(
            timers
                .iter()
                .map(|t| {
                    let mut row = asker_json(&t.asker);
                    row["due"] = super::json::filetime(t.due);
                    row["in_s"] = json!((t.due - a.at).max(0) / 10_000_000);
                    if let Some(reason) = &t.reason {
                        row["reason"] = json!(reason);
                    }
                    row
                })
                .collect::<Vec<_>>()
        );
    }
    out["devices_allowed_to_wake_it"] = json!(a.armed);
    match &a.wakes_unknown {
        Some(e) => out["woke_before_unknown"] = json!(e),
        None => {
            out["woke_before"] = json!(
                a.wakes
                    .iter()
                    .map(|w| json!({
                        "slept": super::json::filetime(w.slept),
                        "woke": super::json::filetime(w.woke),
                        "asleep_s": (w.woke - w.slept).max(0) / 10_000_000,
                        "from": if w.hibernated { "hibernation" } else { "sleep" },
                        "by": w.by.sentence(),
                    }))
                    .collect::<Vec<_>>()
            );
            if a.wakes.is_empty()
                && let Some(from) = a.log_from
            {
                out["no_sleep_on_record_since"] = super::json::filetime(from);
            }
        }
    }
    out
}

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
        description = SLEEP,
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn get_sleep(&self) -> Result<CallToolResult, ErrorData> {
        if let Some(refused) = self.refuse(McpKind::Read) {
            return refused;
        }
        if cfg!(not(windows)) {
            return fail(
                "This is read on Windows only. On Linux `systemd-inhibit --list` says who \
                 holds sleep off.",
            );
        }
        let snap = self.snapshot().await;
        let read = blocking(anabolic_core::awake::read).await;
        ok(sleep_json(&read, &snap))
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
        description = VMS,
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn get_virtual_machines(
        &self,
        Parameters(args): Parameters<VmArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Some(refused) = self.refuse(McpKind::Read) {
            return refused;
        }
        if cfg!(not(windows)) {
            return fail(
                "On Linux a virtual machine is a process like any other (qemu, say) with its \
                 memory, and a container's processes are in the list: list_processes has them.",
            );
        }
        let snap = self.snapshot().await;
        let wsl_on = anabolic_core::vms::wsl_runs(&snap.processes);
        let more = anabolic_core::vms::More {
            distributions: true,
            processes: args.processes.unwrap_or(false),
            space: args.space.unwrap_or(false),
        };
        let vms = blocking(move || {
            let first = anabolic_core::vms::read_more(wsl_on, more);
            if !rates_missing(&first) {
                return first;
            }
            // What is a rate takes two readings.
            std::thread::sleep(Duration::from_secs(1));
            anabolic_core::vms::read_more(wsl_on, more)
        })
        .await;
        let limit = args.limit.map_or(LINUX_PROCESSES, |n| {
            (n as usize).clamp(1, LINUX_PROCESSES_MOST)
        });
        ok(vms_json(&vms, &snap, args.all.unwrap_or(false), limit))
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
                       common cause of stutter). When a card's own memory is full, \
                       video_memory_full names it, the programs that are short and by how \
                       much, who holds its memory, and what closing would free. A live snapshot; \
                       the list is empty on a machine \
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
        let mut out = json!({
            "gpus": gpus_json(&snap),
            "busiest_processes": top_by(&snap, 10, |p| p.gpu as f64),
            "most_gpu_memory_bytes": top_by(&snap, 10, |p| p.gpu_dedicated as f64),
            "spilling_bytes": top_by(&snap, 10, |p| p.gpu_spilled as f64),
        });
        if let Some(full) = anabolic_core::vram::full(&snap, false) {
            let programs = |list: &[anabolic_core::vram::Holding]| -> Vec<Value> {
                list.iter()
                    .take(8)
                    .map(|h| {
                        json!({
                            "name": &*h.name,
                            "bytes": h.bytes,
                            "processes": h.processes,
                            "largest_pid": h.key.pid,
                        })
                    })
                    .collect()
            };
            out["video_memory_full"] = json!({
                "gpu": &*full.name,
                "used_bytes": full.used,
                "total_bytes": full.total,
                "kept_in_system_memory_bytes": full.spilled,
                "short_programs": programs(&full.short),
                "holders": programs(&full.holders),
                "what_it_means": crate::vram_alert::told(&full, snap.own_pid),
            });
        }
        ok(out)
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
                       program that draws (games), the latest stutters, DPC/ISR time per \
                       driver (LatencyMon style) with the longest spikes, and the sound that \
                       dropped out as Windows' audio engine saw it: when, for how long, what \
                       broke (a program's stream ran dry, recorded sound was not taken, or the \
                       device's own stream) and the programs playing then. The engine names the \
                       stream, not its program, so with several playing it is one of them. A \
                       stream a program leaves running empty is told apart and not counted. A \
                       dropout is known about three seconds after it ends. Watches for \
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
        let sound = s.audio.as_ref().map(|a| {
            json!({
                "dropouts_since_listening": a.count,
                "latest_dropouts": a.dropouts.iter().rev().take(30).map(|d| json!({
                    "at": json::system_time(d.at),
                    "lasted_ms": d.ms.map(|ms| (f64::from(ms) * 10.0).round() / 10.0),
                    // Said only where it is so.
                    "went_on_longer": d.more.then_some(true),
                    "what": d.what,
                    "playing_then": d.programs.iter().map(|(_, name)| &**name)
                        .collect::<Vec<_>>().join(", "),
                    "kind": d.kind.key(),
                    "of_a_recording": d.capture.then_some(true),
                    "pids_then": d.programs.iter().map(|(pid, _)| *pid).collect::<Vec<_>>(),
                })).collect::<Vec<_>>(),
                "playing_now": a.playing.iter().map(|name| &**name).collect::<Vec<_>>(),
                "streams_left_running_unused": a.idle_streams,
                "not_counted_at_the_edge_of_a_sound": a.at_an_edge,
                "lost_events": a.lost_events,
            })
        });
        ok(json!({
            "frames": frames,
            "frame_trace_error": s.frame_trace_error,
            "driver_latency": latency,
            "latency_trace_error": s.latency_trace_error,
            "sound": sound,
            "sound_trace_error": s.audio_trace_error,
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
                       each day's processor time (in seconds of one core), most private memory \
                       and GPU memory, disk and I/O and network bytes, and each hour's CPU share of the machine \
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
