// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! Ctrl+K: type what you are looking for. Every page, view and tab is here
//! under its own name and under the names of the tools people know it as
//! (Autoruns, LatencyMon, PingPlotter, …), with a few actions, the programs
//! running and the services.

use std::sync::Arc;

use anabolic_core::model::{ProcKey, Snapshot};
use eframe::egui::{self, Id, Key, Modal, RichText, Sense};

use crate::network_page::NetTab;
use crate::perf::PerfView;
use crate::settings::Tab;
use crate::{theme, widgets};

/// Where a choice leads.
#[derive(Clone, Debug, PartialEq)]
pub enum Go {
    Page(Tab),
    Perf(PerfView),
    Network(NetTab),
    Startup(StartupShow),
    Crashes {
        changes: bool,
    },
    /// The game sessions kept, on the Stutters page.
    #[cfg(windows)]
    Sessions,
    Devices(DevicesShow),
    Process(ProcKey),
    Service(Arc<str>),
    RunTask,
    FindHandle,
    CopyReport,
    ReportProblem,
    Shortcuts,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartupShow {
    Programs,
    Everything,
    Boots,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DevicesShow {
    Every,
    Usb,
    #[cfg_attr(not(windows), allow(dead_code))]
    Interrupts,
    #[cfg_attr(not(windows), allow(dead_code))]
    Packages,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Place,
    Action,
    Program,
    Service,
}

impl Kind {
    fn label(self) -> &'static str {
        match self {
            Kind::Place => "Page",
            Kind::Action => "Action",
            Kind::Program => "Program",
            Kind::Service => "Service",
        }
    }
}

pub struct Entry {
    title: String,
    /// What it is, in a few words.
    what: String,
    /// The other names it goes by: the tools it stands in for, and the
    /// words people search with.
    words: String,
    kind: Kind,
    go: Go,
}

impl Entry {
    fn new(
        kind: Kind,
        title: impl Into<String>,
        what: impl Into<String>,
        words: &str,
        go: Go,
    ) -> Self {
        Entry {
            title: title.into(),
            what: what.into(),
            words: words.to_lowercase(),
            kind,
            go,
        }
    }
}

fn place(title: &str, what: &str, words: &str, go: Go) -> Entry {
    Entry::new(Kind::Place, title, what, words, go)
}

/// The pages, views and tabs, and the actions.
fn places(snap: &Snapshot) -> Vec<Entry> {
    use Go::*;
    let s = &snap.system;
    let mut out = vec![
        place(
            "Overview",
            "The machine at a glance",
            "home dashboard summary attention alerts",
            Page(Tab::Overview),
        ),
        place(
            "Processes",
            "Every process: its threads, modules, handles and memory",
            "task manager process explorer procexp tasks end kill suspend priority affinity vmmap",
            Page(Tab::Processes),
        ),
        place(
            "Performance › CPU",
            "Load per core, and who ran on each",
            "processor cores usage threads",
            Perf(PerfView::Cpu),
        ),
        place(
            "Performance › Processor info",
            "Its model, caches and clocks",
            "cpu-z cache clock frequency",
            Perf(PerfView::CpuInfo),
        ),
        place(
            "Performance › Memory",
            "The memory lists, what is in vmmem, and Give memory back",
            "ram rammap standby list purge clean empty working sets modified commit vmmem vmmemwsl wsl hyper-v virtual machines docker containers",
            Perf(PerfView::Memory),
        ),
        place(
            "Performance › Modules",
            "The memory modules: speed, timings, slots",
            "ram dimm ddr expo xmp spd cpu-z",
            Perf(PerfView::MemoryInfo),
        ),
        place(
            "Performance › Disk",
            "Disk activity, and the files each process reads and writes",
            "drive io busy 100%",
            Perf(PerfView::Disk),
        ),
    ];
    for d in &s.disks {
        let letters: Vec<&str> = d.volumes.iter().map(|v| v.letter.as_str()).collect();
        out.push(place(
            &if letters.is_empty() {
                format!("Performance › Disk {}", d.number)
            } else {
                format!("Performance › Disk {} ({})", d.number, letters.join(" "))
            },
            &format!("{}: speed test, health, partitions", d.model.trim()),
            "speed test benchmark crystaldiskmark health smart ssd nvme wear partitions",
            Perf(PerfView::PhysicalDisk(d.number)),
        ));
    }
    out.extend([
        place(
            "Performance › Network",
            "Each network adapter's traffic",
            "adapter ethernet nic bandwidth",
            Perf(PerfView::Network),
        ),
        place(
            "Performance › Process I/O",
            "Files, devices, pipes and network, per process",
            "io reads writes",
            Perf(PerfView::Io),
        ),
    ]);
    for (i, gpu) in s.gpus.iter().enumerate() {
        out.push(place(
            &format!("Performance › GPU {i}"),
            gpu.name.trim(),
            "graphics card video vram gpu-z nvidia amd intel video memory full would a game fit",
            Perf(PerfView::Gpu(i)),
        ));
    }
    out.extend([
        place(
            "Performance › Sensors",
            "Temperatures, fans and power",
            "temperature fans hwinfo hwmonitor heat power",
            Perf(PerfView::Sensors),
        ),
        place(
            "Performance › Displays",
            "Every monitor, on a map of the desktop",
            "monitors screens refresh rate hz resolution",
            Perf(PerfView::Displays),
        ),
        place(
            "Performance › Devices",
            "Every device and its driver, problems first",
            "device manager drivers problem code 43 hardware",
            Devices(DevicesShow::Every),
        ),
        place(
            "Performance › Devices › USB history",
            "Every USB device ever plugged in",
            "usbdeview usb devices plugged flash drive",
            Devices(DevicesShow::Usb),
        ),
    ]);
    #[cfg(windows)]
    out.extend([
        place(
            "Stutters › Sessions",
            "A game's play from start to end, each stutter with what it was spent on",
            "record session game recording capframex frame time log benchmark compare why did it stutter cause picture card share png energy watt hours",
            Go::Sessions,
        ),
        place(
            "Performance › Sleep",
            "Who keeps this PC awake, what may wake it and what woke it",
            "sleep awake insomnia will not sleep powercfg requests wake timers lastwake wake armed standby hibernate screen stays on wakes up at night",
            Perf(PerfView::Sleep),
        ),
        place(
            "Performance › Virtual machines",
            "What runs in WSL 2 and in Docker, and what it takes",
            "wsl wsl2 linux distribution ubuntu docker container containers compose vmmem vmmemwsl hyper-v virtual machine ext4.vhdx vhdx disk image size docker stats docker system df prune build cache images volumes linux processes ps top why is wsl still running",
            Perf(PerfView::Vms),
        ),
        place(
            "Performance › Devices › Interrupts",
            "How each device interrupts, MSI or line-based",
            "msi mode msi utility irq interrupt affinity line-based",
            Devices(DevicesShow::Interrupts),
        ),
        place(
            "Performance › Devices › Driver packages",
            "The driver packages Windows keeps, old ones removable",
            "driverstore explorer driver store old drivers oem inf cleanup",
            Devices(DevicesShow::Packages),
        ),
    ]);
    out.extend([
        place(
            "Performance › Checkup",
            "What costs speed without saying so",
            "expo xmp pcie lanes resizable bar game dvr hags power plan vbs hvci slow tweaks",
            Perf(PerfView::Checkup),
        ),
        place("History", "What happened at 14:32: the last 7 days", "past timeline record yesterday", Page(Tab::History)),
        place(
            "Rules",
            "Per program: priority, cores, limits, game mode",
            "process lasso priority affinity cpu limit memory limit upload limit netlimiter game mode standby list cleaner islc",
            Page(Tab::Rules),
        ),
        place("Services", "Every service: start, stop, startup type", "services.msc start stop restart", Page(Tab::Services)),
        place("Startup › Programs", "What starts when you sign in", "startup apps run keys task manager", Go::Startup(StartupShow::Programs)),
        place(
            "Startup › Everything",
            "Every place things start from by themselves",
            "autoruns scheduled tasks drivers services winlogon explorer extensions unsigned",
            Go::Startup(StartupShow::Everything),
        ),
        place(
            "Startup › Boots",
            "Each boot step by step, and how the session before ended",
            "boot time bootracer slow boot shutdown restart",
            Go::Startup(StartupShow::Boots),
        ),
        place(
            "Stutters",
            "Frame times, sound dropouts, DPC/ISR time per driver, the timer",
            "latencymon dpc isr frame time fps 1% lows presentmon timer resolution kernel dump windbg lag sound audio crackle crackling pops dropout glitch",
            Page(Tab::Stutters),
        ),
        place(
            "Crashes",
            "What crashed, hung or was reset, blue screens, hardware errors",
            "crash reports wer event viewer hang bluescreenview whocrashed bsod blue screen stop error minidump whea machine check corrected disk bad block",
            Go::Crashes { changes: false },
        ),
        place(
            "Crashes › What changed",
            "Updates, drivers and programs installed, day by day",
            "reliability monitor winupdatesview windows update installed uninstalled",
            Go::Crashes { changes: true },
        ),
        place("Network › Programs", "Traffic per program", "bandwidth traffic per program", Network(NetTab::Programs)),
        place("Network › Connections", "Every connection and its other end", "tcpview netstat close connection", Network(NetTab::Connections)),
        place("Network › Listening", "Open ports, and who can reach them", "open ports listening firewall", Network(NetTab::Listening)),
        place(
            "Network › Development ports",
            "Dev servers, databases and debuggers listening",
            "dev server vite node postgres port in use free a port",
            Network(NetTab::Development),
        ),
        place("Network › Destinations", "Where programs connect to", "remote addresses countries", Network(NetTab::Destinations)),
        place("Network › Data usage", "What each program sent and received", "networkusageview bandwidth usage monthly data", Network(NetTab::Usage)),
        place("Network › DNS", "Every name looked up, and who asked", "dns lookups queries domains", Network(NetTab::Lookups)),
        place(
            "Network › Quality",
            "Ping, jitter and lost replies, hop by hop",
            "ping pingplotter winmtr traceroute jitter packet loss latency lag",
            Network(NetTab::Quality),
        ),
        place(
            "Network › Hosts and DNS",
            "The fastest DNS server, the DNS cache, the hosts file",
            "dns benchmark grc namebench hosts file flush dns cache",
            Network(NetTab::DnsTools),
        ),
        place("Network › Wi-Fi", "The networks around and their channels", "inssider wifiinfoview wifi analyzer channel signal", Network(NetTab::Wifi)),
        place(
            "Activity",
            "Every file, key and connection a program touches",
            "process monitor procmon record trace file registry strace",
            Page(Tab::Activity),
        ),
        place(
            "Disk space",
            "What fills a drive, clean up, duplicates",
            "windirstat wiztree treesize spacesniffer clean up duplicates large files",
            Page(Tab::Space),
        ),
        place("MCP", "The server for Claude and other AI assistants", "claude ai assistant model context protocol", Page(Tab::Mcp)),
        place(
            "Settings",
            "Hotkey, sign-in, Explorer's menu, VirusTotal, updates",
            "options preferences virustotal api key explorer right-click menu hotkey start at sign in updates",
            Page(Tab::Settings),
        ),
        Entry::new(Kind::Action, "Run new task", "Ctrl+N", "run program open admin command", Go::RunTask),
        Entry::new(Kind::Action, "Find handle", "Ctrl+H: who has this file open", "who is using this file locked lockhunter handle", Go::FindHandle),
        Entry::new(Kind::Action, "Copy a report of this PC", "For a forum post: no names or serials", "speccy system info specs report clipboard", Go::CopyReport),
        Entry::new(
            Kind::Action,
            crate::feedback::REPORT,
            "The bug form on GitHub, with this version filled in",
            "bug issue feedback github something is wrong broken contact developer",
            Go::ReportProblem,
        ),
        Entry::new(Kind::Action, "Keyboard shortcuts", "F1: every shortcut and what the colours mean", "keys help colours colors", Go::Shortcuts),
    ]);
    out
}

/// The programs running, one entry each, leading to their oldest process
/// (a browser's first is the one that started the others).
fn programs(snap: &Snapshot) -> Vec<Entry> {
    let mut by_name: std::collections::BTreeMap<String, (Arc<str>, ProcKey, usize)> =
        Default::default();
    for p in &snap.processes {
        if p.exited_at != 0 || p.pid == 0 {
            continue;
        }
        let e = by_name
            .entry(p.name.to_lowercase())
            .or_insert((p.name.clone(), p.key, 0));
        e.2 += 1;
        if p.key.create_time < e.1.create_time {
            e.1 = p.key;
        }
    }
    by_name
        .into_values()
        .map(|(name, key, n)| {
            let what = if n > 1 {
                format!("{n} running")
            } else {
                format!("PID {}", key.pid)
            };
            Entry::new(Kind::Program, name.as_ref(), what, "", Go::Process(key))
        })
        .collect()
}

fn services(list: Option<&anabolic_core::services::ServiceList>) -> Vec<Entry> {
    list.map(|l| {
        l.services
            .iter()
            .map(|s| {
                Entry::new(
                    Kind::Service,
                    s.display.as_ref(),
                    s.name.as_ref(),
                    &s.name,
                    Go::Service(s.name.clone()),
                )
            })
            .collect()
    })
    .unwrap_or_default()
}

/// How well `entry` answers `query` (lowercase, split into words): None if
/// a word is not in it, lower is better.
fn score(entry: &Entry, words: &[&str]) -> Option<u32> {
    if words.is_empty() {
        return (entry.kind <= Kind::Action).then_some(0);
    }
    let title = entry.title.to_lowercase();
    let what = entry.what.to_lowercase();
    let mut total = 0;
    for w in words {
        total += if title.starts_with(w) {
            0
        } else if title
            .split(|c: char| !c.is_alphanumeric())
            .any(|t| t.starts_with(w))
        {
            1
        } else if entry.words.split(' ').any(|t| t.starts_with(w)) {
            2
        } else if title.contains(w) {
            // Inside a word: "ping" in SnippingTool.
            3
        } else if entry.words.contains(w) || what.contains(w) {
            4
        } else {
            return None;
        };
    }
    // Pages first, then actions, programs and services.
    Some(total * 4 + entry.kind as u32)
}

/// The matches in order, at most `max`.
fn find<'a>(entries: &'a [Entry], query: &str, max: usize) -> Vec<&'a Entry> {
    let query = query.to_lowercase();
    let words: Vec<&str> = query.split_whitespace().collect();
    let mut found: Vec<(u32, usize, &Entry)> = entries
        .iter()
        .enumerate()
        .filter_map(|(i, e)| score(e, &words).map(|s| (s, i, e)))
        .collect();
    found.sort_by_key(|&(s, i, _)| (s, i));
    found.into_iter().take(max).map(|(_, _, e)| e).collect()
}

pub struct Palette {
    query: String,
    chosen: usize,
    focus: bool,
    entries: Vec<Entry>,
}

/// What the palette came to this frame.
pub enum Outcome {
    Open,
    Closed,
    Go(Go),
}

const SHOWN: usize = 12;

impl Palette {
    pub fn new(
        query: &str,
        snap: &Snapshot,
        services_list: Option<&anabolic_core::services::ServiceList>,
    ) -> Self {
        let mut entries = places(snap);
        entries.extend(programs(snap));
        entries.extend(services(services_list));
        Palette {
            query: query.to_string(),
            chosen: 0,
            focus: true,
            entries,
        }
    }

    pub fn show(&mut self, ctx: &egui::Context) -> Outcome {
        let mut outcome = Outcome::Open;
        let (up, down, enter) = ctx.input_mut(|i| {
            (
                i.consume_key(egui::Modifiers::NONE, Key::ArrowUp),
                i.consume_key(egui::Modifiers::NONE, Key::ArrowDown),
                i.key_pressed(Key::Enter),
            )
        });
        let found = find(&self.entries, &self.query, SHOWN);
        if down && !found.is_empty() {
            self.chosen = (self.chosen + 1) % found.len();
        }
        if up && !found.is_empty() {
            self.chosen = (self.chosen + found.len() - 1) % found.len();
        }
        self.chosen = self.chosen.min(found.len().saturating_sub(1));
        let response = Modal::new(Id::new("palette")).show(ctx, |ui| {
            ui.set_width(560.0);
            let field = widgets::clearable(ui, &mut self.query, |t| {
                egui::TextEdit::singleline(t)
                    .hint_text("A page, a tool's name, a program or a service…")
                    .desired_width(536.0)
            });
            if std::mem::take(&mut self.focus) {
                field.request_focus();
            }
            if field.changed() {
                self.chosen = 0;
            }
            ui.add_space(6.0);
            if found.is_empty() {
                ui.label(RichText::new("Nothing by that name.").color(theme::TEXT_WEAK));
            }
            for (i, e) in found.iter().enumerate() {
                let chosen = i == self.chosen;
                let row = egui::Frame::new()
                    .fill(if chosen {
                        theme::SELECTION
                    } else {
                        egui::Color32::TRANSPARENT
                    })
                    .corner_radius(4.0)
                    .inner_margin(egui::Margin::symmetric(8, 4))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(&e.title).size(theme::BODY).color(theme::TEXT));
                            ui.label(
                                RichText::new(&e.what)
                                    .size(theme::META)
                                    .color(theme::TEXT_DIM),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.label(
                                        RichText::new(e.kind.label())
                                            .size(theme::CAPTION)
                                            .color(theme::TEXT_DIM),
                                    );
                                },
                            );
                        });
                    })
                    .response
                    .interact(Sense::click());
                if row.hovered() && ui.input(|i| i.pointer.delta() != egui::Vec2::ZERO) {
                    self.chosen = i;
                }
                if row.clicked() {
                    outcome = Outcome::Go(e.go.clone());
                }
            }
            ui.add_space(6.0);
            ui.label(
                RichText::new("↑ ↓ to choose, Enter to go, Esc to close")
                    .size(theme::CAPTION)
                    .color(theme::TEXT_DIM),
            );
        });
        if enter && let Some(e) = found.get(self.chosen) {
            outcome = Outcome::Go(e.go.clone());
        }
        if response.should_close() && matches!(outcome, Outcome::Open) {
            outcome = Outcome::Closed;
        }
        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn titles(entries: &[Entry], query: &str) -> Vec<String> {
        find(entries, query, 5)
            .iter()
            .map(|e| e.title.clone())
            .collect()
    }

    #[test]
    fn finds_pages_by_their_name_and_by_tools_they_stand_in_for() {
        let snap = Snapshot::empty(1, Arc::new(anabolic_core::history::History::new(4, 1, &[])));
        let mut entries = places(&snap);
        entries.push(Entry::new(
            Kind::Program,
            "chrome.exe",
            "31 running",
            "",
            Go::Process(ProcKey {
                pid: 8,
                create_time: 1,
            }),
        ));
        entries.push(Entry::new(
            Kind::Program,
            "SnippingTool.exe",
            "PID 12",
            "",
            Go::Process(ProcKey {
                pid: 12,
                create_time: 1,
            }),
        ));
        assert_eq!(titles(&entries, "autoruns")[0], "Startup › Everything");
        assert_eq!(titles(&entries, "latencymon")[0], "Stutters");
        #[cfg(windows)]
        assert_eq!(titles(&entries, "capframex")[0], "Stutters › Sessions");
        assert_eq!(titles(&entries, "wifi")[0], "Network › Wi-Fi");
        assert_eq!(
            titles(&entries, "what changed")[0],
            "Crashes › What changed"
        );
        assert_eq!(titles(&entries, "bsod")[0], "Crashes");
        assert_eq!(titles(&entries, "whea")[0], "Crashes");
        assert_eq!(titles(&entries, "audio crackle")[0], "Stutters");
        assert_eq!(titles(&entries, "vmmem")[0], "Performance › Memory");
        #[cfg(windows)]
        for words in ["powercfg", "awake", "wake timers", "will not sleep"] {
            assert_eq!(titles(&entries, words)[0], "Performance › Sleep", "{words}");
        }
        assert_eq!(titles(&entries, "wsl")[0], "Performance › Memory");
        assert_eq!(titles(&entries, "chrome")[0], "chrome.exe");
        // A word a page is known by comes before the inside of a name.
        assert_eq!(titles(&entries, "ping")[0], "Network › Quality");
        // A page's own name comes before a word it is known by.
        assert_eq!(titles(&entries, "memory")[0], "Performance › Memory");
        // Every word has to be there.
        assert!(titles(&entries, "wifi crashes").is_empty());
        // Nothing typed: the pages and actions, not every program.
        assert!(
            find(&entries, "", usize::MAX)
                .iter()
                .all(|e| e.kind <= Kind::Action)
        );
    }
}
