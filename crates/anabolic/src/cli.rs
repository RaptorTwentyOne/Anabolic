// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! The terminal commands: `anabolic ps`, `anabolic kill 1234`, `anabolic
//! mcp` and the rest (on Windows through anabolic-cli.exe, see build.rs).
//!
//! Each command reads or acts through one of the MCP server's tools, called
//! in this process as a client would call it: a command and its tool answer
//! alike and refuse alike (Windows' critical processes, Anabolic itself, a
//! game or an anti-cheat program without --force). `--json` prints the
//! tool's answer as it is, for scripts.

mod render;

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use rmcp::ServiceExt;
use rmcp::model::CallToolRequestParams;
use serde_json::{Map, Value, json};

use crate::headless::{self, Headless};
use crate::mcp::{AGREE_END, AGREE_START, AnabolicMcp};
use crate::settings::{McpKind, McpSettings};
use render::View;

/// The program's name as typed in a terminal.
#[cfg(windows)]
const PROGRAM: &str = "anabolic-cli";
#[cfg(not(windows))]
const PROGRAM: &str = "anabolic";

/// Whether `word` (the first argument) names a terminal command rather than
/// starting the window.
pub fn is_command(word: &str) -> bool {
    COMMANDS.iter().any(|c| c.name == word)
        || matches!(word, "help" | "--help" | "-h" | "version" | "--version")
}

/// Runs the command `args` names (the program's own name left out); the
/// exit code: 0 done, 1 refused or failed, 2 not understood.
pub fn main(args: Vec<String>) -> u8 {
    let Some((name, rest)) = args.split_first() else {
        print!("{}", help());
        return 0;
    };
    match name.as_str() {
        "help" | "--help" | "-h" => {
            match rest
                .first()
                .and_then(|n| COMMANDS.iter().find(|c| c.name == n))
            {
                Some(command) => print!("{}", command.help()),
                None => print!("{}", help()),
            }
            return 0;
        }
        "version" | "--version" => {
            println!("Anabolic {}", env!("CARGO_PKG_VERSION"));
            return 0;
        }
        _ => {}
    }
    let Some(command) = COMMANDS.iter().find(|c| c.name == name) else {
        eprintln!("{PROGRAM}: there is no command \"{name}\". `{PROGRAM} help` lists them.");
        return 2;
    };
    let args = match Args::parse(rest) {
        Ok(args) => args,
        Err(e) => return usage(command, &e),
    };
    if args.flag("--help") {
        print!("{}", command.help());
        return 0;
    }
    let plan = match (command.plan)(&args) {
        Ok(plan) => plan,
        Err(e) => return usage(command, &e),
    };
    match plan {
        Plan::Serve => serve(&args),
        Plan::Tools => list_tools(&args),
        Plan::Call {
            tool,
            arguments,
            view,
        } => call(&tool, arguments, &view, &args),
    }
}

fn usage(command: &Command, problem: &str) -> u8 {
    eprintln!("{PROGRAM} {}: {problem}\n", command.name);
    eprint!("{}", command.help());
    2
}

/// What a command comes to.
enum Plan {
    /// Call `tool` with `arguments` and show its answer as `view`.
    Call {
        tool: String,
        arguments: Map<String, Value>,
        view: View,
    },
    /// List the tools.
    Tools,
    /// Serve MCP until stopped.
    Serve,
}

struct Command {
    name: &'static str,
    /// The arguments, after the name.
    usage: &'static str,
    about: &'static str,
    /// Options and remarks under the usage line.
    details: &'static str,
    group: Group,
    plan: fn(&Args) -> Result<Plan, String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Group {
    Look,
    Act,
    Other,
}

impl Command {
    fn help(&self) -> String {
        let mut text = format!(
            "{}\n\nUsage: {PROGRAM} {} {}\n",
            self.about, self.name, self.usage
        );
        if !self.details.is_empty() {
            text.push('\n');
            text.push_str(self.details);
            text.push('\n');
        }
        text.push_str("\n  --json    print the answer as JSON, as the tool gives it\n");
        text
    }
}

fn help() -> String {
    let mut text = format!(
        "Anabolic {}: what the machine is doing, from a terminal.\n\nUsage: {PROGRAM} <command> \
         [arguments] [--json]\n",
        env!("CARGO_PKG_VERSION")
    );
    for (group, title) in [
        (Group::Look, "Look"),
        (Group::Act, "Act"),
        (Group::Other, "MCP and the rest"),
    ] {
        text.push_str(&format!("\n{title}:\n"));
        for c in COMMANDS.iter().filter(|c| c.group == group) {
            let line = format!("{} {}", c.name, c.usage);
            text.push_str(&format!("  {line:<34} {}\n", c.about));
        }
    }
    text.push_str(&format!(
        "\n`{PROGRAM} help <command>` says more about one. Commands run with the rights of the \
         terminal: from one\nthat is not elevated, other users' processes show less and acting on \
         them is refused.\n"
    ));
    #[cfg(windows)]
    text.push_str("The window program is anabolic.exe, beside this one.\n");
    text
}

/// The boots' columns; the system's part is named for what it ends at.
const BOOT_COLUMNS: &[&str] = if cfg!(windows) {
    &[
        "started",
        "kind",
        "firmware_seconds=Firmware s",
        "to_sign_in_seconds=To sign-in s",
        "shutdown_before=Before it",
    ]
} else {
    &[
        "started",
        "kind",
        "firmware_seconds=Firmware s",
        "to_desktop_seconds=To desktop s",
        "shutdown_before=Before it",
    ]
};

const COMMANDS: &[Command] = &[
    Command {
        name: "overview",
        usage: "[--top N]",
        about: "The machine at a glance",
        details: "  --top N   how many of the busiest processes per resource (default 5)",
        group: Group::Look,
        plan: |a| {
            let mut args = Map::new();
            a.number("--top", "top", &mut args)?;
            Ok(tool("get_system_overview", args, View::Auto))
        },
    },
    Command {
        name: "ps",
        usage: "[FILTER] [--sort KEY] [--limit N] [--all]",
        about: "Processes, the busiest first",
        details: "  FILTER       part of the name, path, command line or user, or a PID\n  \
                  --sort KEY   cpu (the default), memory, private, disk, network, gpu, vram, \
                  handles, threads, name or pid\n  --limit N    how many (default 40)\n  --all        \
                  also those that exited a moment ago",
        group: Group::Look,
        plan: |a| {
            let mut args = Map::new();
            a.word(0, "filter", &mut args);
            a.text("--sort", "sort", &mut args);
            a.number("--limit", "limit", &mut args)?;
            if a.flag("--all") {
                args.insert("include_exited".into(), json!(true));
            }
            Ok(tool(
                "list_processes",
                args,
                View::Table {
                    list: "processes",
                    columns: &[
                        "pid",
                        "name",
                        "cpu_percent",
                        "private_bytes=Memory",
                        "disk_read_bps=Disk read",
                        "disk_write_bps=Disk write",
                        "net_receive_bps=Received",
                        "net_send_bps=Sent",
                        "gpu_percent=GPU %",
                        "user",
                    ],
                },
            ))
        },
    },
    Command {
        name: "tree",
        usage: "[PID] [--depth N]",
        about: "Who started what",
        details: "  PID        the process at the top (default: the whole machine)\n  --depth N  \
                  levels below it (default 6)",
        group: Group::Look,
        plan: |a| {
            let mut args = Map::new();
            a.pid_word(0, "pid", &mut args)?;
            a.number("--depth", "depth", &mut args)?;
            Ok(tool(
                "get_process_tree",
                args,
                View::Tree {
                    list: "tree",
                    columns: &["pid", "name", "cpu_percent", "private_bytes"],
                },
            ))
        },
    },
    Command {
        name: "show",
        usage: "PID",
        about: "One process in full",
        details: "",
        group: Group::Look,
        plan: |a| Ok(tool("get_process", a.pid_only()?, View::Auto)),
    },
    Command {
        name: "why",
        usage: "PID",
        about: "Why a process will not end",
        details: "",
        group: Group::Look,
        plan: |a| Ok(tool("why_process_will_not_end", a.pid_only()?, View::Auto)),
    },
    Command {
        name: "space",
        usage: "[PATH] [--depth N] [--top N] [--files | --types] [--rescan]",
        about: "What fills a drive or folder",
        details: "  PATH       the drive or folder (default: the system drive on Windows, your home \
                  folder on Linux)\n  --depth N  folder levels to show (1 to 4, default 2)\n  \
                  --top N    the largest entries of each folder (default 8)\n  --files    the \
                  largest files instead\n  --types    the file types taking the most room \
                  instead\n  --rescan   read it again (a scan is kept for ten minutes)\n\nAn NTFS \
                  drive is read from its master file table in seconds from an elevated terminal; \
                  otherwise folder by folder.",
        group: Group::Look,
        plan: |a| {
            let mut args = Map::new();
            a.word(0, "path", &mut args);
            a.number("--depth", "depth", &mut args)?;
            a.number("--top", "top", &mut args)?;
            if a.flag("--rescan") {
                args.insert("rescan".into(), json!(true));
            }
            let view = if a.flag("--files") {
                args.insert("largest".into(), json!(40));
                View::Table {
                    list: "largest_files",
                    columns: &["size_bytes=Size", "modified", "name", "path"],
                }
            } else if a.flag("--types") {
                args.insert("types".into(), json!(30));
                View::Table {
                    list: "types",
                    columns: &[
                        "extension",
                        "size_bytes=Size",
                        "share_percent=Share %",
                        "files",
                    ],
                }
            } else {
                View::Tree {
                    list: "tree",
                    columns: &["size_bytes", "share_percent", "name"],
                }
            };
            Ok(tool("get_disk_usage", args, view))
        },
    },
    Command {
        name: "services",
        usage: "[FILTER] [--state STATE] [--limit N]",
        about: "Services",
        details: "  FILTER         part of the name, display name or description\n  --state \
                  STATE  running, stopped or failed\n  --limit N      how many (default 50)",
        group: Group::Look,
        plan: |a| {
            let mut args = Map::new();
            a.word(0, "filter", &mut args);
            a.text("--state", "state", &mut args);
            a.number("--limit", "limit", &mut args)?;
            Ok(tool(
                "list_services",
                args,
                View::Table {
                    list: "services",
                    columns: &["name", "state", "startup", "pid", "display_name"],
                },
            ))
        },
    },
    Command {
        name: "service",
        usage: "NAME | ACTION NAME | startup NAME TYPE",
        about: "One service, or start, stop... it",
        details: "  NAME                   one service in full\n  ACTION NAME            start, \
                  stop, restart, pause or continue it\n      --dependents       stop (and start \
                  again) the services that depend on it too\n  startup NAME TYPE      start it \
                  automatic, delayed, manual or disabled",
        group: Group::Act,
        plan: |a| {
            let words = &a.words;
            match words.as_slice() {
                [name] => Ok(tool(
                    "get_service",
                    obj(json!({ "name": name })),
                    View::Auto,
                )),
                [action, name]
                    if matches!(
                        action.as_str(),
                        "start" | "stop" | "restart" | "pause" | "continue"
                    ) =>
                {
                    Ok(tool(
                        "control_service",
                        obj(json!({
                            "name": name,
                            "action": action,
                            "with_dependents": a.flag("--dependents"),
                        })),
                        View::Auto,
                    ))
                }
                [startup, name, kind] if startup == "startup" => {
                    let startup = match kind.as_str() {
                        "automatic" | "auto" => "automatic",
                        "delayed" | "automatic_delayed" => "automatic_delayed",
                        "manual" => "manual",
                        "disabled" => "disabled",
                        other => {
                            return Err(format!(
                                "\"{other}\" is not a start type: automatic, delayed, manual or \
                                 disabled"
                            ));
                        }
                    };
                    Ok(tool(
                        "set_service_startup",
                        obj(json!({ "name": name, "startup": startup })),
                        View::Auto,
                    ))
                }
                [] => Err("which service?".into()),
                _ => Err("one service name, or an action and a name".into()),
            }
        },
    },
    Command {
        name: "ping",
        usage: "[ADDRESS] [--seconds N] [--route]",
        about: "The connection's quality: router, DNS, internet and an address",
        details: "  ADDRESS      also ping this IPv4 address (a game's server)
  --seconds N  how long (5 to 60, default 10)
  --route      trace the route to it, hop by hop",
        group: Group::Look,
        plan: |a| {
            let mut args = Map::new();
            a.word(0, "address", &mut args);
            a.number("--seconds", "seconds", &mut args)?;
            let route = a.flag("--route");
            if route {
                args.insert("route".into(), Value::Bool(true));
            }
            const COLUMNS: &[&str] = &[
                "kind",
                "what",
                "avg_ms=Average",
                "jitter_ms=Jitter",
                "lost_pct=Lost",
            ];
            Ok(tool(
                "check_connection",
                args,
                if route {
                    View::Tables {
                        list: "targets",
                        columns: COLUMNS,
                        then: "route",
                        then_columns: &[
                            "hop",
                            "address",
                            "avg_ms=Average",
                            "jitter_ms=Jitter",
                            "lost_pct=Lost",
                        ],
                    }
                } else {
                    View::Table {
                        list: "targets",
                        columns: COLUMNS,
                    }
                },
            ))
        },
    },
    Command {
        name: "usage",
        usage: "[--days N] [--limit N]",
        about: "What each program sent and received over the last weeks",
        details: "  --days N   how many days back (1 to 60, default 30)\n  --limit N  how many programs (default 30)",
        group: Group::Look,
        plan: |a| {
            let mut args = Map::new();
            a.number("--days", "days", &mut args)?;
            a.number("--limit", "limit", &mut args)?;
            Ok(tool(
                "get_data_usage",
                args,
                View::Table {
                    list: "programs",
                    columns: &[
                        "program",
                        "received_bytes=Received",
                        "sent_bytes=Sent",
                        "path",
                    ],
                },
            ))
        },
    },
    Command {
        name: "wifi",
        usage: "",
        about: "The Wi-Fi networks around, their channels and signal",
        details: "",
        group: Group::Look,
        plan: |_| {
            Ok(tool(
                "get_wifi",
                Map::new(),
                View::Table {
                    list: "access_points",
                    columns: &[
                        "network",
                        "band",
                        "channel",
                        "signal_dbm=Signal (dBm)",
                        "security",
                    ],
                },
            ))
        },
    },
    Command {
        name: "dns",
        usage: "",
        about: "Which DNS server answers fastest from here",
        details: "",
        group: Group::Look,
        plan: |_| {
            Ok(tool(
                "benchmark_dns",
                Map::new(),
                View::Table {
                    list: "servers",
                    columns: &[
                        "server",
                        "address",
                        "cached_ms=From its cache",
                        "looked_up_ms=Looked up",
                        "lost",
                        "in_use=In use",
                    ],
                },
            ))
        },
    },
    Command {
        name: "hosts",
        usage: "",
        about: "The hosts file's lines",
        details: "",
        group: Group::Look,
        plan: |_| {
            Ok(tool(
                "get_hosts_file",
                Map::new(),
                View::Table {
                    list: "entries",
                    columns: &["address", "names", "in_use=In use"],
                },
            ))
        },
    },
    Command {
        name: "ports",
        usage: "",
        about: "Ports open to others, and who listens",
        details: "",
        group: Group::Look,
        plan: |_| {
            Ok(tool(
                "list_listening_ports",
                Map::new(),
                View::Table {
                    list: "ports",
                    columns: &[
                        "port",
                        "protocol",
                        "address",
                        "reachable_from=Reachable from",
                        "pid",
                        "process",
                    ],
                },
            ))
        },
    },
    Command {
        name: "connections",
        usage: "[FILTER] [--pid PID] [--limit N]",
        about: "Network connections",
        details: "  FILTER     part of a program's name or an address\n  --pid PID  only this \
                  process'",
        group: Group::Look,
        plan: |a| {
            let mut args = Map::new();
            a.word(0, "filter", &mut args);
            a.number("--pid", "pid", &mut args)?;
            a.number("--limit", "limit", &mut args)?;
            Ok(tool(
                "list_connections",
                args,
                View::Table {
                    list: "connections",
                    columns: &[
                        "pid",
                        "process",
                        "protocol",
                        "local_port=Local port",
                        "remote",
                        "remote_port=Port",
                        "state",
                        "remote_name=Name",
                    ],
                },
            ))
        },
    },
    Command {
        name: "startup",
        usage: "",
        about: "Programs that start with the system or at sign-in",
        details: "",
        group: Group::Look,
        plan: |_| {
            Ok(tool(
                "list_startup_items",
                Map::new(),
                View::Table {
                    list: "items",
                    columns: &["name", "enabled=On", "where", "publisher", "command"],
                },
            ))
        },
    },
    Command {
        name: "boots",
        usage: "[--limit N]",
        about: "How long the last boots took, and how the shutdown before each went",
        details: "  --limit N  how many, newest first (default 15)",
        group: Group::Look,
        plan: |a| {
            let mut args = Map::new();
            a.number("--limit", "limit", &mut args)?;
            Ok(tool(
                "get_boot_history",
                args,
                View::Table {
                    list: "boots",
                    columns: BOOT_COLUMNS,
                },
            ))
        },
    },
    Command {
        name: "autoruns",
        usage: "[--all] [--look]",
        about: "Everything that starts by itself, with who signed it",
        details: "  --all   Windows' own entries too\n  --look  only those worth a look: not signed, missing, off the default",
        group: Group::Look,
        plan: |a| {
            let mut args = Map::new();
            if a.flag("--all") {
                args.insert("include_system".into(), Value::Bool(true));
            }
            if a.flag("--look") {
                args.insert("suspicious_only".into(), Value::Bool(true));
            }
            Ok(tool(
                "list_autoruns",
                args,
                View::Table {
                    list: "entries",
                    columns: &["name", "kind", "signed_by=Signed by", "file", "note"],
                },
            ))
        },
    },
    Command {
        name: "program",
        usage: "NAME [--days N]",
        about: "One program over the last days: its processor time, memory, GPU memory and bytes moved",
        details: "  NAME      its file name: chrome.exe
  --days N  how many recorded days (default 7)",
        group: Group::Look,
        plan: |a| {
            let mut args = Map::new();
            a.word(0, "name", &mut args);
            a.number("--days", "days", &mut args)?;
            Ok(tool(
                "get_program_history",
                args,
                View::Table {
                    list: "days",
                    columns: &[
                        "date",
                        "cpu_core_seconds=CPU s",
                        "private_max_bytes=Memory at most",
                        "gpu_memory_max_bytes=GPU memory at most",
                        "disk_and_io_bytes=Disk and I/O",
                        "network_bytes=Network",
                        "minutes_recorded=Minutes",
                    ],
                },
            ))
        },
    },
    Command {
        name: "memmap",
        usage: "PID [--top N] [--force]",
        about: "A process' memory by kind, and its largest allocations",
        details: "  --top N  how many of its largest allocations (default 20)\n  --force  go ahead after it said what opening the process means",
        group: Group::Look,
        plan: |a| {
            let mut args = Map::new();
            a.pid_word(0, "pid", &mut args)?;
            a.number("--top", "top", &mut args)?;
            if a.flag("--force") {
                args.insert("force".into(), Value::Bool(true));
            }
            Ok(tool(
                "get_memory_map",
                args,
                View::Table {
                    list: "largest",
                    columns: &[
                        "address",
                        "kind",
                        "committed_bytes=Committed",
                        "in_ram_bytes=In RAM",
                        "protection",
                        "what",
                    ],
                },
            ))
        },
    },
    Command {
        name: "devices",
        usage: "[FILTER] [--problems] [--all] [--usb]",
        about: "The devices and their drivers, the ones with a problem first",
        details: "  FILTER      only those whose name, kind, maker or driver contains it
  --problems  only the ones with a problem or no driver
  --all       also hidden system devices and those not connected
  --usb       every USB device this PC has known, the last connected first",
        group: Group::Look,
        plan: |a| {
            let mut args = Map::new();
            a.word(0, "filter", &mut args);
            if a.flag("--problems") {
                args.insert("problems_only".into(), Value::Bool(true));
            }
            if a.flag("--all") {
                args.insert("include_not_connected".into(), Value::Bool(true));
                args.insert("include_hidden".into(), Value::Bool(true));
            }
            let usb = a.flag("--usb");
            if usb {
                args.insert("usb_history".into(), Value::Bool(true));
            }
            Ok(tool(
                "get_devices",
                args,
                View::Table {
                    list: "devices",
                    columns: if usb {
                        &[
                            "name",
                            "state",
                            "last_connected=Last connected",
                            "first_installed=First connected",
                        ]
                    } else {
                        &["name", "kind", "state", "driver.version=Driver", "maker"]
                    },
                },
            ))
        },
    },
    Command {
        name: "checkup",
        usage: "[--all]",
        about: "What costs speed: memory below its rating, a card on half its lanes, …",
        details: "  --all  also what is as it should be",
        group: Group::Look,
        plan: |a| {
            let mut args = Map::new();
            if a.flag("--all") {
                args.insert("include_good".into(), Value::Bool(true));
            }
            Ok(tool(
                "get_checkup",
                args,
                View::Table {
                    list: "checks",
                    columns: &["verdict", "title", "now", "how_to_change=How to change"],
                },
            ))
        },
    },
    Command {
        name: "report",
        usage: "",
        about: "A report of this PC to paste into a forum post, without names or serials",
        details: "",
        group: Group::Look,
        plan: |_| {
            Ok(tool(
                "get_pc_report",
                Map::new(),
                View::Text { key: "report" },
            ))
        },
    },
    Command {
        name: "vms",
        usage: "[--all] [--processes] [--limit N] [--space]",
        about: "Virtual machines: whose vmmem is, WSL's distributions, Docker's containers",
        details: "  --all        also Hyper-V's virtual machines that are off\n  --processes  also the processes in WSL's running distributions, most memory first\n  --limit N    how many of them (default 30)\n  --space      also what Docker keeps on its disk and how much of it nothing uses\n               (as docker system df counts; the engine takes some seconds)\n\nWindows shows a virtual machine as a process called vmmem and does not say whose it is;\none of Hyper-V's shows no memory there at all. This names each with what it holds; WSL's\ndistributions with what keeps each running and the file that is its disk; what Linux says\nof its memory; and Docker's containers with memory, processor share, network, disk and\nports. Nothing is run in a machine, a distribution or a container. Hyper-V's names need an\nelevated terminal.",
        group: Group::Look,
        plan: |a| {
            let mut args = Map::new();
            for (flag, key) in [
                ("--all", "all"),
                ("--processes", "processes"),
                ("--space", "space"),
            ] {
                if a.flag(flag) {
                    args.insert(key.into(), Value::Bool(true));
                }
            }
            a.number("--limit", "limit", &mut args)?;
            Ok(tool("get_virtual_machines", args, View::Auto))
        },
    },
    Command {
        name: "awake",
        usage: "",
        about: "What keeps this PC awake, what may wake it and what woke it",
        details: "Who asks Windows to stay awake or to keep the screen on, each with its reason (what\n`powercfg /requests` prints), the programs with sound running on a sound device that holds\nit, what the power plan does without input, the timers set to wake it, the devices allowed\nto, and the last wakes with what caused each. Nothing is changed. Who asks and the wake\ntimers need an elevated terminal.",
        group: Group::Look,
        plan: |_| Ok(tool("get_sleep", Map::new(), View::Auto)),
    },
    Command {
        name: "timer",
        usage: "",
        about: "The system timer's resolution, and who asked for a finer one",
        details: "",
        group: Group::Look,
        plan: |_| {
            Ok(tool(
                "get_timer_resolution",
                Map::new(),
                View::Table {
                    list: "requests",
                    columns: &["asks_for_ms=Asks for", "program", "pid"],
                },
            ))
        },
    },
    Command {
        name: "interrupts",
        usage: "",
        about: "How each device interrupts the processor: MSI or line-based",
        details: "",
        group: Group::Look,
        plan: |_| {
            Ok(tool(
                "list_interrupts",
                Map::new(),
                View::Table {
                    list: "devices",
                    columns: &[
                        "device",
                        "kind",
                        "now",
                        "next_start=Next start",
                        "processors",
                    ],
                },
            ))
        },
    },
    Command {
        name: "changes",
        usage: "[--days N]",
        about: "What changed: updates, drivers, programs, services, day by day",
        details: "  --days N  how many days back (default 14)",
        group: Group::Look,
        plan: |a| {
            let mut args = Map::new();
            a.number("--days", "days", &mut args)?;
            Ok(tool(
                "get_changes",
                args,
                View::Table {
                    list: "changes",
                    columns: &["when", "kind", "what", "times=Times", "detail"],
                },
            ))
        },
    },
    Command {
        name: "crashes",
        usage: "[--program NAME] [--limit N] [--serious]",
        about: "What crashed, hung or was reset, hardware errors, and why",
        details: "  --program NAME  only this program's (part of its name)\n  --limit N       how many, newest first (default 30)\n  --serious       only what went away: no stalls or leak warnings\n\nOn Windows the list has the hardware's error records too: the processor's, memory's and\nPCI Express links', a disk's bad blocks and resets, file systems found corrupt. Use\n--json to see which part each was and whether it is this PC's own.",
        group: Group::Look,
        plan: |a| {
            let mut args = Map::new();
            a.number("--limit", "limit", &mut args)?;
            a.text("--program", "program", &mut args);
            if a.flag("--serious") {
                args.insert("serious_only".into(), Value::Bool(true));
            }
            Ok(tool(
                "get_crashes",
                args,
                View::Table {
                    list: "crashes",
                    columns: &["when", "program", "what", "cause", "times=Times", "module"],
                },
            ))
        },
    },
    Command {
        name: "profile",
        usage: "PID [--seconds N]",
        about: "Where a process spends its processor time",
        details: "  --seconds N  how long to sample (1 to 30, default 5)\n\nWindows only, from an \
                  elevated terminal: the system's own profiler samples it; the process is not \
                  opened.",
        group: Group::Look,
        plan: |a| {
            let mut args = a.pid_only()?;
            a.number("--seconds", "seconds", &mut args)?;
            Ok(tool(
                "profile_process",
                args,
                View::Table {
                    list: "functions",
                    columns: &[
                        "own_percent=Own %",
                        "with_calls_percent=With calls %",
                        "module",
                        "function",
                    ],
                },
            ))
        },
    },
    Command {
        name: "session",
        usage: "[PID | NAME] [--seconds N]",
        about: "Record a game session: its frames, and what each stutter was spent on",
        details: "  PID | NAME   the program to record (default: the one in front that draws)\n  \
                  --seconds N  how long (5 to 3600, default 30)\n\nWindows only. From an \
                  elevated terminal the processors are sampled too, and each stutter says what \
                  ran meanwhile; nothing is opened. The session is kept: `sessions` lists them.",
        group: Group::Look,
        plan: |a| {
            let mut args = Map::new();
            match a.words.first() {
                Some(word) => match word.parse::<u32>() {
                    Ok(pid) => args.insert("pid".into(), json!(pid)),
                    Err(_) => args.insert("name".into(), json!(word)),
                },
                None => None,
            };
            a.number("--seconds", "seconds", &mut args)?;
            Ok(tool("record_session", args, View::Text { key: "report" }))
        },
    },
    Command {
        name: "sessions",
        usage: "[ID] [--program NAME] [--limit N]",
        about: "The game sessions kept, or one of them in full",
        details: "  ID              one session's report (the id from the list)\n  --program \
                  NAME  only this program's\n  --limit N       how many (default 20)",
        group: Group::Look,
        plan: |a| {
            let mut args = Map::new();
            if !a.words.is_empty() {
                a.word(0, "id", &mut args);
                return Ok(tool("get_sessions", args, View::Text { key: "report" }));
            }
            a.text("--program", "program", &mut args);
            a.number("--limit", "limit", &mut args)?;
            Ok(tool(
                "get_sessions",
                args,
                View::Table {
                    list: "sessions",
                    columns: &[
                        "id",
                        "began",
                        "played_seconds=Played s",
                        "fps",
                        "low_1_percent_fps=1 % low",
                        "stutters",
                        "most_stutters=Most stutters",
                    ],
                },
            ))
        },
    },
    Command {
        name: "stutters",
        usage: "[--seconds N]",
        about: "Frame rates, stutters, driver timing and sound dropouts as they happen",
        details: "  --seconds N  how long to watch first (default 5, at most 60)\n\nThe programs \
                  drawing frames with their pace, the latest stutters, the drivers that held a \
                  processor longest, and the sound that dropped out as Windows' audio engine saw \
                  it. Needs an elevated terminal; nothing is opened. A sound dropout is known \
                  about three seconds after it ends: watch longer to catch one.",
        group: Group::Look,
        plan: |a| {
            let mut args = Map::new();
            a.number("--seconds", "watch_seconds", &mut args)?;
            Ok(tool("get_stutters", args, View::Auto))
        },
    },
    Command {
        name: "kill",
        usage: "PID [--tree] [--force]",
        about: "End a process",
        details: "  --tree   with every process it started, and theirs\n  --force  also a game \
                  or an anti-cheat program, after it said what can happen",
        group: Group::Act,
        plan: |a| {
            let mut args = a.pid_only()?;
            args.insert("tree".into(), json!(a.flag("--tree")));
            Ok(tool("end_process", args, View::Auto))
        },
    },
    Command {
        name: "suspend",
        usage: "PID [--force]",
        about: "Pause a process",
        details: "",
        group: Group::Act,
        plan: |a| Ok(tool("suspend_process", a.pid_only()?, View::Auto)),
    },
    Command {
        name: "resume",
        usage: "PID [--force]",
        about: "Let a paused process go on",
        details: "",
        group: Group::Act,
        plan: |a| Ok(tool("resume_process", a.pid_only()?, View::Auto)),
    },
    Command {
        name: "priority",
        usage: "PID LEVEL [--force]",
        about: "Set a process' priority",
        details: "  LEVEL  idle, below_normal, normal, above_normal, high or realtime",
        group: Group::Act,
        plan: |a| {
            let mut args = Map::new();
            a.pid_word(0, "pid", &mut args)?;
            let Some(level) = a.words.get(1) else {
                return Err("which priority?".into());
            };
            args.insert("priority".into(), json!(level));
            Ok(tool("set_priority", args, View::Auto))
        },
    },
    Command {
        name: "mcp",
        usage: "[--http [--port N] [--key KEY]] [--allow KINDS]",
        about: "Serve MCP to an AI assistant, without the window",
        details: "  Without --http it speaks over standard input and output: the client starts \
                  this\n  command itself (\"command\": \"<this program>\", \"args\": \
                  [\"mcp\"]).\n  --http      listen on 127.0.0.1 instead, until Ctrl+C\n  --port N    \
                  the port (default: the MCP page's, 47123)\n  --key KEY   the access key \
                  requests must carry (default: the MCP page's)\n  --allow     what clients may \
                  do: read, trace, inspect, dump, record, end, control,\n              services, \
                  network, startup, or all (default: what the MCP page allows)",
        group: Group::Other,
        plan: |_| Ok(Plan::Serve),
    },
    Command {
        name: "tools",
        usage: "",
        about: "Every tool the MCP server has",
        details: "",
        group: Group::Other,
        plan: |_| Ok(Plan::Tools),
    },
    Command {
        name: "call",
        usage: "TOOL [NAME=VALUE ...]",
        about: "Call one tool, as an MCP client would",
        details: "  NAME=VALUE  an argument: numbers, true and false, and [1,2] are JSON; the \
                  rest is text\n  For example: call get_cpu trace_seconds=3",
        group: Group::Other,
        plan: |a| {
            let Some((name, rest)) = a.words.split_first() else {
                return Err("which tool? `tools` lists them".into());
            };
            let mut args = Map::new();
            for pair in rest {
                let Some((key, value)) = pair.split_once('=') else {
                    return Err(format!("\"{pair}\" is not NAME=VALUE"));
                };
                let value = serde_json::from_str(value).unwrap_or_else(|_| json!(value));
                args.insert(key.into(), value);
            }
            Ok(tool(name, args, View::Json))
        },
    },
];

fn tool(name: &str, arguments: Map<String, Value>, view: View) -> Plan {
    Plan::Call {
        tool: name.into(),
        arguments,
        view,
    }
}

fn obj(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

/// A command's arguments: words, --flags and --options with a value.
struct Args {
    words: Vec<String>,
    flags: HashSet<String>,
    values: HashMap<String, String>,
}

/// The options that take a value.
const VALUED: &[&str] = &[
    "--sort",
    "--limit",
    "--state",
    "--pid",
    "--depth",
    "--top",
    "--port",
    "--allow",
    "--key",
    "--seconds",
    "--program",
    "--days",
];
/// The options that stand alone.
const FLAGS: &[&str] = &[
    "--json",
    "--force",
    "--tree",
    "--all",
    "--dependents",
    "--http",
    "--files",
    "--types",
    "--rescan",
    "--serious",
    "--problems",
    "--look",
    "--route",
    "--usb",
    "--processes",
    "--space",
    "--help",
];

impl Args {
    fn parse(args: &[String]) -> Result<Args, String> {
        let mut parsed = Args {
            words: Vec::new(),
            flags: HashSet::new(),
            values: HashMap::new(),
        };
        let mut rest = args.iter();
        while let Some(arg) = rest.next() {
            if let Some((name, value)) = arg.split_once('=').filter(|(n, _)| n.starts_with("--")) {
                if !VALUED.contains(&name) {
                    return Err(format!("{name} takes no value"));
                }
                parsed.values.insert(name.into(), value.into());
            } else if VALUED.contains(&arg.as_str()) {
                let Some(value) = rest.next() else {
                    return Err(format!("{arg} needs a value"));
                };
                parsed.values.insert(arg.clone(), value.clone());
            } else if FLAGS.contains(&arg.as_str()) || arg == "-h" {
                parsed.flags.insert(if arg == "-h" {
                    "--help".into()
                } else {
                    arg.clone()
                });
            } else if arg.starts_with("--") {
                return Err(format!("there is no option {arg}"));
            } else {
                parsed.words.push(arg.clone());
            }
        }
        Ok(parsed)
    }

    fn flag(&self, name: &str) -> bool {
        self.flags.contains(name)
    }

    fn word(&self, i: usize, key: &str, into: &mut Map<String, Value>) {
        if let Some(word) = self.words.get(i) {
            into.insert(key.into(), json!(word));
        }
    }

    fn text(&self, option: &str, key: &str, into: &mut Map<String, Value>) {
        if let Some(value) = self.values.get(option) {
            into.insert(key.into(), json!(value));
        }
    }

    fn number(&self, option: &str, key: &str, into: &mut Map<String, Value>) -> Result<(), String> {
        if let Some(value) = self.values.get(option) {
            let n: u32 = value
                .parse()
                .map_err(|_| format!("{option} takes a number, not \"{value}\""))?;
            into.insert(key.into(), json!(n));
        }
        Ok(())
    }

    fn pid_word(&self, i: usize, key: &str, into: &mut Map<String, Value>) -> Result<(), String> {
        if let Some(word) = self.words.get(i) {
            let pid: u32 = word
                .parse()
                .map_err(|_| format!("\"{word}\" is not a process ID"))?;
            into.insert(key.into(), json!(pid));
        }
        Ok(())
    }

    /// `{"pid": N}` from the first word, which must be there.
    fn pid_only(&self) -> Result<Map<String, Value>, String> {
        let mut args = Map::new();
        self.pid_word(0, "pid", &mut args)?;
        if args.is_empty() {
            return Err("which process? Give its PID".into());
        }
        Ok(args)
    }
}

/// What tools may do when the user runs a command: anything, since the
/// user is the one acting. The refusals that protect the system stay.
fn everything() -> McpSettings {
    McpSettings {
        allowed: McpKind::ALL.to_vec(),
        ..Default::default()
    }
}

/// The client half of an in-process MCP session, and what to stop after.
struct Session {
    client: rmcp::service::RunningService<rmcp::RoleClient, ()>,
    _server: rmcp::service::RunningService<rmcp::RoleServer, AnabolicMcp>,
    runtime: tokio::runtime::Runtime,
    _anabolic: Headless,
}

impl Session {
    fn open() -> Result<Session, String> {
        let _ = anabolic_core::hardening::harden_process();
        // Half a second between reads: the first answer with rates (which
        // need two reads) comes sooner than with the window's second.
        let anabolic = Headless::start(everything(), Duration::from_millis(500), false);
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        let shared = anabolic.shared.clone();
        let (client, server) = runtime.block_on(async move {
            let (server_end, client_end) = tokio::io::duplex(1 << 20);
            let server = tokio::spawn(AnabolicMcp::new(shared).serve(server_end));
            let client = ().serve(client_end).await.map_err(|e| e.to_string())?;
            let server = server
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| e.to_string())?;
            Ok::<_, String>((client, server))
        })?;
        Ok(Session {
            client,
            _server: server,
            runtime,
            _anabolic: anabolic,
        })
    }

    /// The tool's answer, or what it said instead.
    fn call(&self, tool: &str, arguments: Map<String, Value>) -> Result<Value, String> {
        let params = CallToolRequestParams::new(tool.to_string()).with_arguments(arguments);
        let result = self
            .runtime
            .block_on(self.client.call_tool(params))
            .map_err(|e| e.to_string())?;
        let text = result
            .content
            .iter()
            .filter_map(|c| c.as_text().map(|t| t.text.clone()))
            .collect::<Vec<_>>()
            .join(" ");
        if result.is_error == Some(true) {
            return Err(text);
        }
        Ok(result
            .structured_content
            .or_else(|| serde_json::from_str(&text).ok())
            .unwrap_or(Value::String(text)))
    }
}

fn call(tool: &str, mut arguments: Map<String, Value>, view: &View, args: &Args) -> u8 {
    if args.flag("--force") {
        arguments.insert("force".into(), json!(true));
    }
    let session = match Session::open() {
        Ok(session) => session,
        Err(e) => {
            eprintln!("{PROGRAM}: could not start: {e}");
            return 1;
        }
    };
    let answer = session.call(tool, arguments);
    let code = match answer {
        Ok(value) => {
            if args.flag("--json") || matches!(view, View::Json) {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&value).unwrap_or_default()
                );
            } else {
                print!("{}", render::render(&value, view));
            }
            0
        }
        Err(text) => {
            eprintln!("{}", refusal(&text, matches!(view, View::Json)));
            1
        }
    };
    // Threads that read the system need not be waited for.
    drop(session);
    code
}

/// A tool's refusal in a terminal's words: one that waits for agreement
/// says how to give it.
fn refusal(text: &str, raw: bool) -> String {
    let Some(rest) = text.strip_prefix(AGREE_START) else {
        if raw {
            return text.to_string();
        }
        // Messages written for a model name its tools; a terminal has
        // commands for the same.
        let mut text = text.to_string();
        for (tool, command) in [
            ("list_processes", "ps"),
            ("get_process_tree", "tree"),
            ("get_process", "show"),
            ("list_services", "services"),
            ("get_service", "service NAME"),
            ("list_listening_ports", "ports"),
            ("list_connections", "connections"),
            ("list_startup_items", "startup"),
            ("get_boot_history", "boots"),
            ("get_crashes", "crashes"),
            ("get_devices", "devices"),
            ("get_system_overview", "overview"),
        ] {
            text = text.replace(tool, &format!("`{PROGRAM} {command}`"));
        }
        return text;
    };
    let risks = rest.split(AGREE_END).next().unwrap_or(rest).trim();
    if raw {
        format!("{risks}\nCall it again with force=true to go ahead.")
    } else {
        format!("{risks}\nRun it again with --force to go ahead.")
    }
}

fn list_tools(args: &Args) -> u8 {
    let session = match Session::open() {
        Ok(session) => session,
        Err(e) => {
            eprintln!("{PROGRAM}: could not start: {e}");
            return 1;
        }
    };
    let tools = match session.runtime.block_on(session.client.list_all_tools()) {
        Ok(tools) => tools,
        Err(e) => {
            eprintln!("{PROGRAM}: {e}");
            return 1;
        }
    };
    if args.flag("--json") {
        println!(
            "{}",
            serde_json::to_string_pretty(&tools).unwrap_or_default()
        );
        return 0;
    }
    let width = tools.iter().map(|t| t.name.len()).max().unwrap_or(0);
    for t in &tools {
        let description = t.description.as_deref().unwrap_or("");
        // The first sentence: the rest is for the model.
        let first = description
            .split_once(". ")
            .map_or(description, |(first, _)| first)
            .trim_end_matches('.');
        println!("{:<width$}  {first}", t.name);
    }
    println!(
        "\n`{PROGRAM} call TOOL NAME=VALUE ...` calls one; `{PROGRAM} tools --json` shows their \
         arguments."
    );
    0
}

/// `mcp`: serves until the client goes (standard input and output) or
/// Ctrl+C (HTTP).
fn serve(args: &Args) -> u8 {
    let saved = headless::saved_mcp_settings();
    let mut settings = McpSettings {
        allowed: saved.allowed.clone(),
        ..Default::default()
    };
    if let Some(list) = args.values.get("--allow") {
        settings.allowed = McpKind::parse_list(list);
        if settings.allowed.is_empty() {
            eprintln!("{PROGRAM} mcp: \"{list}\" names nothing clients could do.");
            return 2;
        }
    }
    let http = args.flag("--http");
    if http {
        settings.token = args
            .values
            .get("--key")
            .cloned()
            .unwrap_or(saved.token.clone());
        if settings.token.is_empty() {
            eprintln!(
                "{PROGRAM} mcp: over HTTP every request needs an access key. Give one with --key, \
                 or turn the server on once on Anabolic's MCP page, which makes one."
            );
            return 2;
        }
    }
    let port = match args.values.get("--port") {
        Some(port) => match port.parse::<u16>() {
            Ok(port) => port,
            Err(_) => {
                eprintln!("{PROGRAM} mcp: --port takes a port number, not \"{port}\"");
                return 2;
            }
        },
        None => saved.port,
    };
    let _ = anabolic_core::hardening::harden_process();
    let anabolic = Headless::start(settings, Duration::from_secs(1), true);
    let result = if http {
        serve_http(&anabolic, port)
    } else {
        crate::mcp::serve_stdio(anabolic.shared.clone(), async {
            let _ = tokio::signal::ctrl_c().await;
        })
    };
    drop(anabolic);
    match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("{PROGRAM} mcp: {e}");
            1
        }
    }
}

fn serve_http(anabolic: &Headless, port: u16) -> Result<(), String> {
    let server = crate::mcp::McpServer::start(anabolic.shared.clone(), port).map_err(|e| {
        format!("{e}. Anabolic's window may be serving there: give another --port.")
    })?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    runtime.block_on(async {
        let _ = tokio::signal::ctrl_c().await;
    });
    drop(server);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Result<Args, String> {
        Args::parse(&list.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn options_flags_and_words_come_apart() {
        let a = args(&["chrome", "--sort", "memory", "--limit=5", "--json"]).unwrap();
        assert_eq!(a.words, ["chrome"]);
        assert_eq!(a.values["--sort"], "memory");
        assert_eq!(a.values["--limit"], "5");
        assert!(a.flag("--json"));
        assert!(args(&["--sort"]).is_err());
        assert!(args(&["--nope"]).is_err());
        assert!(args(&["--json=yes"]).is_err());
    }

    /// An option a command's usage names and the reading of the line does
    /// not know ends that command with "there is no option".
    #[test]
    fn every_option_a_usage_names_is_known() {
        for command in COMMANDS {
            for word in command
                .usage
                .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
                .filter(|word| word.starts_with("--"))
            {
                assert!(
                    FLAGS.contains(&word) || VALUED.contains(&word),
                    "{} names {word}",
                    command.name
                );
            }
        }
    }

    #[test]
    fn each_command_comes_to_its_tool() {
        let plan = |name: &str, list: &[&str]| {
            let command = COMMANDS.iter().find(|c| c.name == name).unwrap();
            match (command.plan)(&args(list).unwrap()) {
                Ok(Plan::Call {
                    tool, arguments, ..
                }) => Ok((tool, Value::Object(arguments))),
                Ok(_) => Err("not a call".to_string()),
                Err(e) => Err(e),
            }
        };
        assert_eq!(
            plan("ps", &["code", "--sort", "memory", "--limit", "3"]).unwrap(),
            (
                "list_processes".into(),
                json!({"filter": "code", "sort": "memory", "limit": 3})
            )
        );
        assert_eq!(
            plan("kill", &["42", "--tree"]).unwrap(),
            ("end_process".into(), json!({"pid": 42, "tree": true}))
        );
        assert!(plan("kill", &["chrome"]).is_err());
        assert!(plan("kill", &[]).is_err());
        assert_eq!(
            plan("service", &["stop", "Spooler", "--dependents"]).unwrap(),
            (
                "control_service".into(),
                json!({"name": "Spooler", "action": "stop", "with_dependents": true})
            )
        );
        assert_eq!(
            plan("service", &["startup", "Spooler", "delayed"]).unwrap(),
            (
                "set_service_startup".into(),
                json!({"name": "Spooler", "startup": "automatic_delayed"})
            )
        );
        assert_eq!(
            plan("service", &["Spooler"]).unwrap(),
            ("get_service".into(), json!({"name": "Spooler"}))
        );
        assert_eq!(
            plan(
                "call",
                &["get_cpu", "trace_seconds=3", "name=x", "cpus=[1,2]"]
            )
            .unwrap(),
            (
                "get_cpu".into(),
                json!({"trace_seconds": 3, "name": "x", "cpus": [1, 2]})
            )
        );
    }

    #[test]
    fn a_refusal_that_waits_for_agreement_says_to_add_force() {
        let text =
            format!("{AGREE_START}It is a game with an anti-cheat program.{AGREE_END} and ask...");
        assert_eq!(
            refusal(&text, false),
            "It is a game with an anti-cheat program.\nRun it again with --force to go ahead."
        );
        assert_eq!(refusal("No such process.", false), "No such process.");
    }

    #[test]
    fn every_command_is_one_and_has_help() {
        for c in COMMANDS {
            assert!(is_command(c.name), "{}", c.name);
            assert!(c.help().contains(c.name));
        }
        assert!(!is_command("--tray"));
        assert!(!is_command("--new"));
    }
}
