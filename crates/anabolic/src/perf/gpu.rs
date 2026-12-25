// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! A GPU: its engines, who holds its memory and what had to be kept out of
//! it, its clocks and power, and what holds its clock back.

use anabolic_core::gpu::{AdapterGpuStats, ProcAdapter};
use anabolic_core::history::GpuHistory;
use anabolic_core::sensors::SensorKind;
use eframe::egui::Color32;

use super::*;

/// The programs holding a GPU's memory, the most first.
const PROGRAM_COLORS: [Color32; 5] = [
    theme::GPU,
    theme::NET_RX,
    theme::DRIVE_USED,
    theme::DISK_WRITE,
    theme::NET_TX,
];
/// Programs shown by name in the memory bar; the rest are added up.
const PROGRAMS: usize = 5;

/// This GPU's share of a process' use.
fn on_gpu<'a>(snap: &'a Snapshot, p: &ProcessInfo, index: usize) -> Option<&'a ProcAdapter> {
    snap.system
        .gpu_processes
        .get(&p.key)?
        .adapters
        .iter()
        .find(|a| a.gpu == index)
}

pub(super) fn gpu(ui: &mut Ui, snap: &Snapshot, index: usize, out: &mut Vec<UiCmd>) {
    let (Some(g), Some(gh)) = (snap.system.gpus.get(index), snap.history.gpus.get(index)) else {
        ui.label(RichText::new("No such GPU").color(theme::TEXT_WEAK));
        return;
    };
    title(ui, &format!("GPU {index}"), &g.name);
    big_graph(
        ui,
        Graph::new(Some(100.0)).series(&gh.usage, theme::GPU, true),
        170.0,
        &gh.usage,
        snap,
        |m| format!("{m:.0} %"),
    );
    caption(ui, "Busiest engine");
    ui.add_space(8.0);
    let items: Vec<Mini<'_>> = g
        .engines
        .iter()
        .zip(&gh.engines)
        .map(|(e, ring)| Mini {
            label: e.name.to_string(),
            ring,
            value: e.usage,
            caption: None,
        })
        .collect();
    mini_graphs(ui, &items, theme::GPU, None);
    ui.add_space(8.0);
    if g.dedicated_total > 0 || g.dedicated_used > 0 {
        memory(ui, snap, g, gh, index);
    }
    if !gh.clock.is_empty() && g.clock_max_mhz > 0 {
        caption(ui, "Clock");
        big_graph(
            ui,
            Graph::new(Some(g.clock_max_mhz as f32)).series(&gh.clock, theme::GPU, false),
            60.0,
            &gh.clock,
            snap,
            |v| format!("{v:.0} MHz"),
        );
    }
    if let Some(sensor) = g.temperature_sensor()
        && !gh.temperature.is_empty()
    {
        caption(ui, "Temperature");
        temperature_graph(ui, snap, &gh.temperature, sensor, theme::GPU, 80.0);
    }
    ui.add_space(10.0);
    rich_stats(ui, &numbers(g));
    if let Some(h) = g.held_back
        && h.limited()
    {
        ui.add_space(4.0);
        warning(
            ui,
            &format!(
                "Its clock is held back by its {}: it runs slower than it could.",
                h.words()
            ),
        );
    }
    if g.resets > 0 {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            warning(
                ui,
                &format!(
                    "Its driver stopped responding and was reset {} since Windows started.",
                    times(g.resets)
                ),
            );
            if widgets::link(ui, "Crashes")
                .on_hover_text("The driver resets and GPU errors the system recorded")
                .clicked()
            {
                out.push(UiCmd::ShowCrashes(String::new()));
            }
        });
    }
    top(
        ui,
        snap,
        "Top GPU (busiest engine, all GPUs)",
        |p| p.gpu as f64,
        |v| format!("{v:.1} %"),
        out,
    );
    top(
        ui,
        snap,
        "Top video memory (this GPU)",
        |p| on_gpu(snap, p, index).map_or(0.0, |a| a.dedicated as f64),
        |v| fmt::bytes(v as u64),
        out,
    );
}

fn caption(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).small().color(theme::TEXT_WEAK));
}

fn warning(ui: &mut Ui, text: &str) {
    ui.horizontal_wrapped(|ui| {
        ui.label(widgets::icon(theme::icon::WARNING, 12.0).color(theme::ELEVATED_TEXT));
        ui.label(RichText::new(text).color(theme::ELEVATED_TEXT));
    });
}

fn times(n: u32) -> String {
    match n {
        1 => "once".into(),
        2 => "twice".into(),
        n => format!("{n} times"),
    }
}

/// Its own memory over time, who holds it now, and what programs had to
/// keep in system memory instead.
fn memory(ui: &mut Ui, snap: &Snapshot, g: &AdapterGpuStats, gh: &GpuHistory, index: usize) {
    caption(
        ui,
        if g.integrated {
            "Memory set aside for it (system memory)"
        } else {
            "Video memory"
        },
    );
    big_graph(
        ui,
        Graph::new(Some(g.dedicated_total.max(1) as f32)).series(
            &gh.dedicated,
            theme::MEMORY,
            true,
        ),
        80.0,
        &gh.dedicated,
        snap,
        |v| fmt::bytes(v as u64),
    );
    ui.add_space(6.0);

    // Who holds it, by program (a browser's processes together).
    let holders = anabolic_core::vram::holders(snap, index);
    let programs: Vec<(Arc<str>, u64)> =
        holders.iter().map(|h| (h.name.clone(), h.bytes)).collect();
    let held: u64 = programs.iter().map(|p| p.1).sum();
    let others: u64 = programs.iter().skip(PROGRAMS).map(|p| p.1).sum();
    // The rest of what is in use: the driver's own, and what no process'
    // statistics count.
    let system = g.dedicated_used.saturating_sub(held);
    let free = g.dedicated_total.saturating_sub(g.dedicated_used.max(held));
    let mut parts: Vec<(u64, Color32, String)> = programs
        .iter()
        .take(PROGRAMS)
        .zip(PROGRAM_COLORS)
        .map(|((name, bytes), color)| (*bytes, color, name.to_string()))
        .collect();
    if others > 0 {
        parts.push((
            others,
            theme::GPU.gamma_multiply(0.45),
            "Other programs".into(),
        ));
    }
    if system > 0 {
        parts.push((
            system,
            theme::MEMORY_STANDBY,
            "Not counted to a program".into(),
        ));
    }
    if free > 0 {
        parts.push((free, theme::BORDER_STRONG, "Free".into()));
    }
    caption(ui, "Who holds it");
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::hover());
    let total: u64 = parts.iter().map(|p| p.0).sum::<u64>().max(1);
    let mut x = rect.left();
    let mut hovered = None;
    for (i, (bytes, color, _)) in parts.iter().enumerate() {
        let w = rect.width() * *bytes as f32 / total as f32;
        let part = Rect::from_min_size(egui::pos2(x, rect.top()), vec2(w, rect.height()));
        ui.painter().rect_filled(part, 0.0, *color);
        if response.hover_pos().is_some_and(|p| part.contains(p)) {
            hovered = Some(i);
        }
        x += w;
    }
    if let Some(i) = hovered {
        let (bytes, _, label) = &parts[i];
        response.on_hover_text(format!("{label}: {}", fmt::bytes(*bytes)));
    }
    ui.horizontal_wrapped(|ui| {
        for (bytes, color, label) in &parts {
            let (r, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
            ui.painter().rect_filled(r, 2.0, *color);
            ui.label(
                RichText::new(format!("{label} {}", fmt::bytes(*bytes)))
                    .small()
                    .color(theme::TEXT_WEAK),
            );
            ui.add_space(8.0);
        }
    });

    if !g.integrated && g.dedicated_total > 0 {
        ui.add_space(6.0);
        would_fit(ui, snap, g, &holders, index);
    }

    if g.spilled > 0 {
        let who = anabolic_core::vram::short(snap, index)
            .iter()
            .take(3)
            .map(|h| format!("{} {}", h.name, fmt::bytes(h.bytes)))
            .collect::<Vec<_>>()
            .join(", ");
        ui.add_space(4.0);
        warning(
            ui,
            &format!(
                "Its memory is full: {} that programs wanted in it is kept in system memory \
                 instead ({who}). The card reads it across PCIe, many times slower, and games \
                 stutter. Closing another program that holds video memory, or lower texture \
                 settings, makes room.",
                fmt::bytes(g.spilled)
            ),
        );
    }
    ui.add_space(8.0);

    caption(ui, "Shared memory (system memory it uses)");
    let mut graph = Graph::new(None).series(&gh.shared, theme::COMMIT, true);
    let spilled_lately = gh.spilled.max() > 0.0;
    if spilled_lately {
        graph = graph.series(&gh.spilled, theme::BAD, false);
    }
    big_graph(ui, graph, 60.0, &gh.shared, snap, |v| fmt::bytes(v as u64));
    if spilled_lately {
        legend(
            ui,
            &[
                (theme::COMMIT, "Shared"),
                (theme::BAD, "Kept out of its own memory"),
            ],
        );
    }
    ui.add_space(8.0);
}

/// Whether a program that needs so much video memory would still fit, and
/// what to close when it would not: asked before a game is started.
fn would_fit(
    ui: &mut Ui,
    snap: &Snapshot,
    g: &AdapterGpuStats,
    holders: &[anabolic_core::vram::Holding],
    index: usize,
) {
    use anabolic_core::vram::Fit;
    const GB: f64 = (1u64 << 30) as f64;
    let id = egui::Id::new(("would-fit", index));
    let mut needs: f64 = ui.data(|d| d.get_temp(id)).unwrap_or(8.0);
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new("Would a game fit that needs").color(theme::TEXT_WEAK));
        ui.add(
            egui::DragValue::new(&mut needs)
                .range(0.5..=64.0)
                .speed(0.05)
                .max_decimals(1)
                .suffix(" GB"),
        )
        .on_hover_text(
            "How much video memory it asks for: its requirements say, and many games show it \
             on their graphics settings screen. Drag, or click to type.",
        );
        ui.label(RichText::new("of video memory?").color(theme::TEXT_WEAK));
        let free = g.dedicated_total.saturating_sub(g.dedicated_used);
        let fit = anabolic_core::vram::fit(
            g.dedicated_total,
            g.dedicated_used,
            holders,
            (needs * GB) as u64,
            snap.own_pid,
        );
        let (color, text) = match fit {
            Fit::Fits => (theme::GOOD, format!("Yes: {} is free.", fmt::bytes(free))),
            Fit::AfterClosing(close) => (
                theme::ELEVATED_TEXT,
                format!(
                    "Not in the {} that is free. Closing {} makes room.",
                    fmt::bytes(free),
                    list(
                        &close
                            .iter()
                            .map(|h| format!("{} ({})", h.name, fmt::bytes(h.bytes)))
                            .collect::<Vec<_>>()
                    )
                ),
            ),
            Fit::Never { at_most } => (
                theme::BAD,
                format!(
                    "No: with every program closed {} would be free, of the card's {}.",
                    fmt::bytes(at_most),
                    fmt::bytes(g.dedicated_total)
                ),
            ),
        };
        ui.label(RichText::new(text).color(color));
    });
    ui.data_mut(|d| d.insert_temp(id, needs));
}

/// "a", "a and b", "a, b and c".
fn list(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [most @ .., last] => format!("{} and {last}", most.join(", ")),
    }
}

/// The numbers under the graphs.
fn numbers(g: &AdapterGpuStats) -> Vec<(&str, RichText)> {
    let mut items = vec![
        ("Utilization", RichText::new(format!("{:.1} %", g.usage))),
        (
            if g.integrated {
                "Set-aside memory"
            } else {
                "Dedicated memory"
            },
            RichText::new(format!(
                "{} / {}",
                fmt::bytes(g.dedicated_used),
                fmt::bytes(g.dedicated_total)
            )),
        ),
        (
            "Shared memory",
            RichText::new(format!(
                "{} / {}",
                fmt::bytes(g.shared_used),
                fmt::bytes(g.shared_total)
            )),
        ),
    ];
    if g.spilled > 0 {
        items.push((
            "Kept out of it",
            RichText::new(fmt::bytes(g.spilled)).color(theme::BAD),
        ));
    }
    if g.clock_mhz > 0 {
        items.push(("Clock", RichText::new(clock(g.clock_mhz, g.clock_max_mhz))));
    }
    if g.memory_clock_mhz > 0 {
        items.push((
            "Memory clock",
            RichText::new(clock(g.memory_clock_mhz, g.memory_clock_max_mhz)),
        ));
    }
    let watts = g.power_w();
    match (watts, g.power_limit_w, g.power_pct) {
        (Some(w), Some(limit), _) => {
            items.push(("Power", RichText::new(format!("{w:.0} W of {limit:.0} W"))));
        }
        (Some(w), None, Some(pct)) => {
            items.push((
                "Power",
                RichText::new(format!("{w:.0} W, {pct:.0} % of its limit")),
            ));
        }
        (None, _, Some(pct)) => {
            items.push(("Power", RichText::new(format!("{pct:.0} % of its limit"))));
        }
        _ => {}
    }
    if let Some(p) = g.pstate {
        items.push(("Performance state", RichText::new(format!("P{p}"))));
    }
    if let Some(h) = g.held_back {
        let text = RichText::new(h.words());
        items.push((
            "Clock held back by",
            if h.limited() {
                text.color(theme::ELEVATED_TEXT)
            } else {
                text
            },
        ));
    }
    if let Some(load) = g.memory_load {
        items.push((
            "Memory controller",
            RichText::new(format!("{load:.0} % busy")),
        ));
    }
    if let (Some(rx), Some(tx)) = (g.pcie_rx_rate, g.pcie_tx_rate) {
        items.push(("PCIe to the card", RichText::new(fmt::rate_always(rx))));
        items.push(("PCIe from the card", RichText::new(fmt::rate_always(tx))));
    }
    items.push((
        "Driver resets",
        RichText::new(if g.resets == 0 {
            "none since start".to_string()
        } else {
            format!("{} since start", g.resets)
        }),
    ));
    // What its driver reports besides: temperatures, fan. The power draw is
    // above, with its limit.
    items.extend(
        g.sensors
            .iter()
            .filter(|s| s.kind != SensorKind::Power || watts.is_none())
            .map(|s| (&*s.label, reading_text(s))),
    );
    items
}

/// A clock now, with its most when that is above it.
fn clock(now: u32, most: u32) -> String {
    if most > now {
        format!(
            "{} of {} MHz",
            fmt::count(now as u64),
            fmt::count(most as u64)
        )
    } else {
        format!("{} MHz", fmt::count(now as u64))
    }
}
