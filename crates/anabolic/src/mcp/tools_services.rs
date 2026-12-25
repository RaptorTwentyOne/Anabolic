// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! Tools about services (Windows' or systemd's) and the programs that
//! start with Windows or the Linux session, read the way the Services and
//! Startup pages read them.

use std::collections::HashMap;

use anabolic_core::services::Service;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
use rmcp::{ErrorData, schemars, tool, tool_router};
use serde::Deserialize;
use serde_json::{Value, json};

use super::handler::{AnabolicMcp, blocking, fail, ok};
use crate::settings::McpKind;

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct ServiceListArgs {
    /// Only services whose name or display name contains this (any case).
    pub filter: Option<String>,
    /// running, stopped or all (default all).
    pub state: Option<String>,
    /// At most this many (default 300, at most 1000).
    pub limit: Option<u32>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ServiceName {
    #[cfg_attr(
        windows,
        doc = "The service's name (as in `sc query`), not its display name."
    )]
    #[cfg_attr(
        target_os = "linux",
        doc = "The unit's name (sshd.service; \"(user)\" after it for the user's own), not \
               its description."
    )]
    pub name: String,
}

/// The key that says an entry is the system's own.
const PART_OF_SYSTEM: &str = if cfg!(windows) {
    "part_of_windows"
} else {
    "part_of_the_system"
};

const LIST_SERVICES: &str = if cfg!(windows) {
    "Windows services: name, display name, state, startup type, the process each runs in (and \
     whether that process hosts others). Filter by text and state."
} else {
    "systemd services, the system's and the user's own (marked \"(user)\"): unit name, \
     description, state, startup type (enabled, disabled, masked, static), the process each \
     runs in. Filter by text and state."
};

const LIST_STARTUP: &str = if cfg!(windows) {
    "Programs that start with Windows: Run keys, Startup folders and tasks at sign-in or boot, \
     with their command, publisher, whether each is on, whether its file is missing, and what \
     it costs now if it runs."
} else {
    "Programs that start with the session: autostart entries, systemd user units and Plasma's \
     scripts, with their command, whether each is on, whether its program is missing, and what \
     it costs now if it runs."
};

const BOOTS: &str = "Lists the machine's last boots, newest first, from the system's own \
logs. Each start in its steps: the firmware, the system's loader, Windows to the sign-in screen, \
the sign-in, and the sign-in to the desktop, with Group Policy's time and the slow sign-in steps \
(the time the sign-in screen waited for someone is apart). How the session before it ended: \
clean, a stop error (blue screen) with its code and dump, the power button held, or not shut down \
at all with when it was last seen running; who asked for a shutdown or restart (the program, as \
which user, the reason, its words: Windows Update, an installer, the user), how long shutting down \
took and how long the machine was off. What failed as it started (services that did not start or \
answer, drivers that did not load), and how the session went: how long it ran, its sleeps, the \
services that stopped unexpectedly. Where Windows keeps its own boot measurement it adds that \
and what it found slower than usual; on Linux, this boot's timings and slowest units from \
systemd. Use it when a PC starts slowly, restarted by itself or keeps crashing; \
list_startup_items lists what starts at sign-in. It only reads.";

const CRASHES: &str = if cfg!(windows) {
    "Lists what crashed, from Windows' own records (Windows Error Reporting, the Application \
and System logs, its report folders): programs that crashed (the module the fault was in, the \
exception in words, how long the process had run, its .NET exception and stack, the dump Windows \
kept), programs that hung and were closed or stopped responding a while, programs Windows' \
resource exhaustion detector thought were leaking memory, display drivers it reset, and stop \
errors (blue screens). For a stop error or a driver Windows reset, the kernel dump it kept is \
read: the stop's parameters, the driver to blame (module) and why, what it is and when it was \
built, whether the same file is still installed, and the drivers on the stack. Newest first, \
with a summary by program: how many times, the latest and the module most of its crashes were \
in. Filter by program. Use it when a program keeps closing, \
a game crashes to the desktop, the screen goes black for a moment or the PC restarted with a \
blue screen; get_boot_history says how each session ended. Hardware error records are in the \
same list (what: Hardware error): what the processor, memory and PCI Express links reported \
through WHEA, with the device at the other end of the link; a disk's bad blocks, failed or \
repeated operations and resets; and file systems found corrupt. Each says which part it was \
(hardware.part), whether that part is this PC's own (hardware.this_pcs_own: false for a USB or \
virtual disk, absent when the disk is not attached any more; errors of a mounted image that was \
taken away look like a dying drive and are not one), whether it was corrected, and how many \
events the line stands for (times). It only reads."
} else {
    "Lists what crashed, from systemd-coredump: every program that stopped on a signal that \
leaves a core (a segmentation fault, an abort), newest first, with the signal in words and \
whether its core is still kept, and a summary by program. Filter by program. Use it when a \
program keeps closing; get_boot_history says how each session ended. It only reads."
};

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct CrashArgs {
    /// How many, newest first (1 to 200, default 30).
    pub limit: Option<u32>,
    /// Only this program's: part of its name, any case (say "chrome").
    pub program: Option<String>,
    /// Only what went away: crashes, hangs that ended a program, driver
    /// resets, stop errors, and hardware errors on this PC's own parts that
    /// were not corrected; not stalls or leak warnings.
    pub serious_only: Option<bool>,
}

fn crash_row(c: &anabolic_core::crashes::Crash) -> Value {
    let mut row = json!({
        "when": anabolic_core::sysinfo::local_time(c.at),
        "program": c.program,
        "what": c.kind.label(),
    });
    let texts = [
        ("path", &c.path),
        ("version", &c.version),
        ("package", &c.package),
        ("module", &c.module),
        ("module_path", &c.module_path),
        ("module_version", &c.module_version),
        ("detail", &c.detail),
        ("dump", &c.dump),
        ("report", &c.report),
    ];
    for (key, value) in texts {
        if let Some(v) = value {
            row[key] = json!(v);
        }
    }
    if let Some(cause) = anabolic_core::crashes::cause(c) {
        row["cause"] = json!(cause);
    }
    if let Some(h) = c.hardware {
        // The code is the event's id in the System log.
        if let Some(id) = c.code {
            row["event"] = json!(id);
        }
        let mut hardware = json!({
            "part": h.part.label(),
            "corrected": h.corrected,
        });
        if let Some(own) = h.own {
            hardware["this_pcs_own"] = json!(own);
        }
        row["hardware"] = hardware;
    } else if let Some(code) = c.code {
        row["code"] = json!(if cfg!(windows) {
            format!("0x{code:08X}")
        } else {
            code.to_string()
        });
    }
    if c.burst > 1 {
        row["times"] = json!(c.burst);
    }
    if let Some(o) = c.offset {
        row["offset"] = json!(format!("0x{o:X}"));
    }
    if let Some(pid) = c.pid {
        row["pid"] = json!(pid);
    }
    if let Some(ms) = c.ran_ms {
        row["ran_seconds"] = json!(seconds(ms));
    }
    if let Some(k) = &c.kernel {
        let mut kernel = json!({ "parameters": k.params.map(|p| format!("0x{p:X}")) });
        let texts = [
            ("why_this_driver", k.how.map(|h| h.words())),
            ("no_driver", k.no_driver().map(str::to_string)),
            ("what_the_driver_is", k.maker()),
            ("driver_built", k.built_day()),
            ("driver_installed_now", k.installed_words()),
            (
                "dump_kind",
                (!k.dump_kind.is_empty()).then(|| k.dump_kind.to_string()),
            ),
        ];
        for (key, value) in texts {
            if let Some(v) = value {
                kernel[key] = json!(v);
            }
        }
        if !k.stack.is_empty() {
            kernel["drivers_on_the_stack"] = json!(k.stack);
        }
        if k.build != 0 {
            kernel["windows_build"] = json!(k.build);
        }
        row["kernel"] = kernel;
    }
    row
}

const AUTORUNS: &str = if cfg!(windows) {
    "Lists everything that starts by itself, in the manner of Autoruns: Run keys, Startup \
folders and Active Setup, Explorer's shell extensions, overlays and browser helpers, Winlogon's \
shell and Userinit, services and drivers set to start, every scheduled task, Image File \
Execution Options debuggers and other hijacks (the .exe association, the command prompt's \
AutoRun), AppInit and AppCert DLLs, Known DLLs, BootExecute, LSA packages, print monitors and \
network providers. Each with the file it runs, who signed it (or that it is not signed or not \
there) and a note when a setting is off Windows' default. Windows' own (Microsoft-signed) \
entries are left out unless asked; what deserves a look comes first. Use it to find what \
slows sign-in or what a program left behind, or when looking for persistence. It only reads; \
list_startup_items lists the sign-in programs that can be turned off."
} else {
    "Lists everything that starts by itself: enabled systemd units (the system's and the \
user's) and timers, cron's tables, the desktop's autostart entries, /etc/ld.so.preload, \
rc.local and the shell's start files, and kernel modules loaded at boot, each with the file \
it runs and whether the system's packages own it. Entries the packages put in place are left \
out unless asked. It only reads."
};

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct AutorunArgs {
    /// Also Windows' own entries (Microsoft-signed), or on Linux the
    /// packages' own.
    pub include_system: Option<bool>,
    /// Only those worth a look: not signed, file missing, or off the
    /// default.
    pub suspicious_only: Option<bool>,
    /// Only this kind: "Services", "Drivers", "Scheduled tasks", ….
    pub category: Option<String>,
    /// How many (1 to 1000, default 200).
    pub limit: Option<u32>,
}

/// The system's part of a boot, by its name on each system.
const READY_KEY: &str = if cfg!(windows) {
    "to_sign_in_seconds"
} else {
    "to_desktop_seconds"
};

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
#[serde(default)]
pub struct BootArgs {
    /// How many boots, newest first (1 to 60, default 15).
    pub limit: Option<u32>,
}

/// Milliseconds as seconds with a tenth.
fn seconds(ms: u64) -> f64 {
    (ms as f64 / 100.0).round() / 10.0
}

fn boot_row(b: &anabolic_core::boot::Boot) -> Value {
    use anabolic_core::boot::{BootKind, Shutdown};
    let mut row = json!({
        "started": anabolic_core::sysinfo::local_time(b.started),
        "kind": match b.kind {
            BootKind::Cold => "full",
            BootKind::FastStartup => "fast_startup",
            BootKind::Hibernation => "from_hibernation",
            BootKind::Unknown => "unknown",
        },
        "firmware_seconds": b.firmware_ms.map(seconds),
        "shutdown_before": match b.before {
            Shutdown::Clean => "clean",
            Shutdown::Crashed(_) => "stop_error",
            Shutdown::PowerButton => "power_button_held",
            Shutdown::Unexpected => "not_shut_down",
            Shutdown::Unknown => "unknown",
        },
    });
    row[READY_KEY] = json!(b.ready_ms.map(seconds));
    if let Shutdown::Crashed(code) = b.before {
        row["stop_code"] = json!(format!("0x{code:X}"));
    }
    if let Some(m) = b.measured {
        row["windows_measure"] = json!({
            "whole_seconds": seconds(m.total_ms),
            "to_desktop_seconds": seconds(m.main_path_ms),
            "after_desktop_seconds": seconds(m.after_ms),
        });
    }
    let steps = [
        ("loader_seconds", b.loader_ms),
        ("to_sign_in_screen_seconds", b.to_screen_ms),
        ("sign_in_to_desktop_seconds", b.to_desktop_ms),
        ("group_policy_at_start_seconds", b.policy_start_ms),
        ("group_policy_at_sign_in_seconds", b.policy_sign_in_ms),
    ];
    for (key, ms) in steps {
        if let Some(ms) = ms {
            row[key] = json!(seconds(ms));
        }
    }
    if !b.sign_in_steps.is_empty() {
        row["slow_sign_in_steps"] = json!(
            b.sign_in_steps
                .iter()
                .map(|(step, ms)| json!({ "step": step, "seconds": seconds(*ms) }))
                .collect::<Vec<_>>()
        );
    }
    let e = &b.ended;
    let mut ended = serde_json::Map::new();
    let texts = [
        ("asked_by_program", &e.by),
        ("as_user", &e.user),
        ("action", &e.action),
        ("reason", &e.reason),
        ("comment", &e.comment),
        ("stop_error", &e.crash),
        ("dump", &e.dump),
    ];
    for (key, value) in texts {
        if let Some(v) = value {
            ended.insert(key.into(), json!(v));
        }
    }
    if let Some(t) = e.asked_at {
        ended.insert(
            "asked_at".into(),
            json!(anabolic_core::sysinfo::local_time(t)),
        );
    }
    if let Some(ms) = e.shutdown_ms {
        ended.insert("shutting_down_seconds".into(), json!(seconds(ms)));
    }
    if let Some(t) = e.last_alive {
        ended.insert(
            "last_seen_running".into(),
            json!(anabolic_core::sysinfo::local_time(t)),
        );
    }
    if let Some(ms) = e.off_ms {
        ended.insert("off_seconds".into(), json!(seconds(ms)));
    }
    if !ended.is_empty() {
        row["session_before"] = Value::Object(ended);
    }
    let problem = |p: &anabolic_core::boot::Problem| json!({ "after_seconds": seconds(p.after_ms), "what": p.what });
    if !b.problems.is_empty() {
        row["problems_at_start"] = json!(b.problems.iter().map(problem).collect::<Vec<_>>());
    }
    row["session"] = json!({
        "lasted_seconds": b.session.lasted_ms.map(seconds),
        "sleeps": b.session.sleeps,
        "services_stopped_unexpectedly": b.session.crashed.iter().map(problem).collect::<Vec<_>>(),
    });
    if !b.slowed.is_empty() {
        row["slowest"] = json!(
            b.slowed
                .iter()
                .map(|s| json!({
                    "kind": s.kind.label(),
                    "name": s.name,
                    "took_seconds": seconds(s.took_ms),
                    "more_than_usual_seconds": seconds(s.over_ms),
                }))
                .collect::<Vec<_>>()
        );
    }
    row
}

fn service_row(s: &Service, process: Option<&str>) -> Value {
    json!({
        "name": &*s.name,
        "display_name": &*s.display,
        "state": s.state.label(),
        "pid": (s.pid != 0).then_some(s.pid),
        "process": process,
        "shares_its_process": s.shared,
        "startup": s.config.as_ref().map(|c| c.start.label()),
        "can_stop": s.accepts_stop,
        "can_pause": s.accepts_pause,
    })
}

#[tool_router(router = service_tools, vis = "pub(super)")]
impl AnabolicMcp {
    #[tool(
        description = LIST_SERVICES,
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn list_services(
        &self,
        Parameters(args): Parameters<ServiceListArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Some(refused) = self.refuse(McpKind::Read) {
            return refused;
        }
        let snap = self.snapshot().await;
        let names: HashMap<u32, &str> = snap.processes.iter().map(|p| (p.pid, &*p.name)).collect();
        let list = blocking(anabolic_core::services::query).await;
        let filter = args.filter.as_deref().unwrap_or("").to_lowercase();
        let state = args.state.as_deref().unwrap_or("all").to_lowercase();
        let limit = args.limit.unwrap_or(300).clamp(1, 1000) as usize;
        let rows: Vec<Value> = list
            .services
            .iter()
            .filter(|s| {
                filter.is_empty()
                    || s.name.to_lowercase().contains(&filter)
                    || s.display.to_lowercase().contains(&filter)
            })
            .filter(|s| match state.as_str() {
                "running" => s.pid != 0,
                "stopped" => s.pid == 0,
                _ => true,
            })
            .take(limit)
            .map(|s| service_row(s, names.get(&s.pid).copied()))
            .collect();
        ok(json!({ "services": rows, "error": list.error }))
    }

    #[tool(
        description = "One service in full: state, process, startup type (and whether a trigger \
                       starts it), its program and arguments, the account it runs as, its \
                       description, what it depends on and which services depend on it.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn get_service(
        &self,
        Parameters(ServiceName { name }): Parameters<ServiceName>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Some(refused) = self.refuse(McpKind::Read) {
            return refused;
        }
        let snap = self.snapshot().await;
        let list = blocking(anabolic_core::services::query).await;
        let Some(s) = list
            .services
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(&name))
        else {
            return fail(format!(
                "No service is named {name} (list_services finds names by display name too)."
            ));
        };
        let process = snap.processes.iter().find(|p| p.pid == s.pid && s.pid != 0);
        let dependents: Vec<&str> = list
            .services
            .iter()
            .filter(|d| {
                d.config.as_ref().is_some_and(|c| {
                    c.dependencies
                        .iter()
                        .any(|n| n.eq_ignore_ascii_case(&s.name))
                })
            })
            .map(|d| &*d.name)
            .collect();
        let mut row = service_row(s, process.map(|p| &*p.name));
        if let Some(c) = &s.config {
            row["started_by_trigger"] = json!(c.triggered);
            row["program"] = json!(c.binary);
            row["account"] = json!(c.account);
            row["description"] = json!(c.description);
            row["depends_on"] = json!(c.dependencies);
        }
        row["depended_on_by"] = json!(dependents);
        row["exit_code"] = json!(s.exit_code);
        if let Some(p) = process {
            row["process_cpu_percent"] = json!(super::json::pct(p.cpu));
            row["process_private_bytes"] = json!(p.private_bytes);
        }
        ok(row)
    }

    #[tool(
        description = LIST_STARTUP,
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn list_startup_items(&self) -> Result<CallToolResult, ErrorData> {
        if let Some(refused) = self.refuse(McpKind::Read) {
            return refused;
        }
        let snap = self.snapshot().await;
        let list = blocking(anabolic_core::startup::list).await;
        let items: Vec<Value> = list
            .items
            .iter()
            .map(|i| {
                let file = i
                    .program
                    .as_deref()
                    .and_then(|p| p.rsplit(['\\', '/']).next())
                    .map(str::to_lowercase);
                let running: Vec<_> = snap
                    .processes
                    .iter()
                    .filter(|p| file.as_deref() == Some(&*p.name.to_lowercase()))
                    .collect();
                let mut row = json!({
                    "name": i.name,
                    "where": i.source.label(),
                    "location": i.location,
                    "command": i.command,
                    "program": i.program,
                    "enabled": i.enabled,
                    "publisher": i.publisher,
                    "description": i.description,
                    "file_missing": i.missing,
                    "running_now": running.len(),
                    "cpu_percent_now": super::json::pct(running.iter().map(|p| p.cpu).sum()),
                    "private_bytes_now": running.iter().map(|p| p.private_bytes).sum::<u64>(),
                });
                row[PART_OF_SYSTEM] = json!(i.system);
                row
            })
            .collect();
        ok(json!({ "items": items, "errors": list.errors }))
    }

    #[tool(
        description = BOOTS,
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn get_boot_history(
        &self,
        Parameters(args): Parameters<BootArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Some(refused) = self.refuse(McpKind::Read) {
            return refused;
        }
        let limit = args.limit.unwrap_or(15).clamp(1, 60) as usize;
        let read = match blocking(anabolic_core::boot::read).await {
            Ok(read) => read,
            Err(e) => return fail(format!("The boots could not be read: {e}")),
        };
        let shown = &read.boots[..read.boots.len().min(limit)];
        let mut out = json!({
            "boots": shown.iter().map(boot_row).collect::<Vec<_>>(),
            "not_shut_down_cleanly_before": shown.iter().filter(|b| b.before.bad()).count(),
        });
        if let Some(note) = &read.note {
            out["note"] = json!(note);
        }
        ok(out)
    }

    #[tool(
        description = AUTORUNS,
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn list_autoruns(
        &self,
        Parameters(args): Parameters<AutorunArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Some(refused) = self.refuse(McpKind::Read) {
            return refused;
        }
        let read = blocking(anabolic_core::autoruns::read).await;
        let system = args.include_system.unwrap_or(false);
        let suspicious = args.suspicious_only.unwrap_or(false);
        let category = args.category.as_deref().map(str::to_lowercase);
        let limit = args.limit.unwrap_or(200).clamp(1, 1000) as usize;
        let mut kept: Vec<&anabolic_core::autoruns::Autorun> = read
            .entries
            .iter()
            .filter(|a| system || !a.system)
            .filter(|a| !suspicious || a.suspicious())
            .filter(|a| {
                category
                    .as_deref()
                    .is_none_or(|c| a.category.label().to_lowercase() == c)
            })
            .collect();
        kept.sort_by_key(|a| (!a.suspicious(), a.category));
        let rows: Vec<Value> = kept
            .iter()
            .take(limit)
            .map(|a| {
                let mut row = json!({
                    "name": a.name,
                    "kind": a.category.label(),
                    "signed_by": a.signer(),
                    "file": a.path,
                    "command": a.command,
                    "where": a.location,
                    "enabled": a.enabled,
                    "worth_a_look": a.suspicious(),
                });
                if let Some(d) = &a.description {
                    row["description"] = json!(d);
                }
                if let Some(n) = &a.note {
                    row["note"] = json!(n);
                }
                row
            })
            .collect();
        ok(json!({
            "entries": rows,
            "shown": rows.len(),
            "matching": kept.len(),
            "known": read.entries.len(),
            "errors": read.errors,
        }))
    }

    #[tool(
        description = CRASHES,
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn get_crashes(
        &self,
        Parameters(args): Parameters<CrashArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        if let Some(refused) = self.refuse(McpKind::Read) {
            return refused;
        }
        let limit = args.limit.unwrap_or(30).clamp(1, 200) as usize;
        let read = match blocking(anabolic_core::crashes::read).await {
            Ok(read) => read,
            Err(e) => return fail(format!("The crashes could not be read: {e}")),
        };
        let wanted = args
            .program
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(str::to_lowercase);
        let serious = args.serious_only.unwrap_or(false);
        let kept: Vec<&anabolic_core::crashes::Crash> = read
            .crashes
            .iter()
            .filter(|c| !serious || c.serious())
            .filter(|c| {
                wanted
                    .as_deref()
                    .is_none_or(|w| c.program.to_lowercase().contains(w))
            })
            .collect();
        let owned: Vec<anabolic_core::crashes::Crash> = kept.iter().map(|c| (*c).clone()).collect();
        let by_program: Vec<Value> = anabolic_core::crashes::groups(&owned)
            .iter()
            .take(20)
            .map(|g| {
                let mut row = json!({
                    "program": g.program,
                    "times": g.items.len(),
                    "went_away": g.serious,
                    "latest": anabolic_core::sysinfo::local_time(g.latest),
                });
                if let Some((module, n)) = &g.module {
                    row["most_often_in"] = json!({ "module": module, "times": n });
                }
                row
            })
            .collect();
        let mut out = json!({
            "crashes": kept.iter().take(limit).map(|c| crash_row(c)).collect::<Vec<_>>(),
            "total": kept.len(),
            "by_program": by_program,
        });
        if let Some(since) = read.since {
            out["records_reach_back_to"] = json!(anabolic_core::sysinfo::local_time(since));
        }
        if !read.notes.is_empty() {
            out["notes"] = json!(read.notes);
        }
        ok(out)
    }
}
