// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! The checkup's Windows part: PCIe links and Resizable BAR from the
//! Configuration Manager (the devices' link properties and the memory
//! ranges given to them), virtualization-based security from the kernel,
//! and the rest from the registry and the power service, as the settings
//! pages keep them. Nothing is opened or changed.

use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_Child, CR_SUCCESS, ResType_Mem, ResType_MemLarge,
};
use windows::Win32::Devices::Properties::{
    DEVPKEY_Device_CompatibleIds, DEVPKEY_Device_DeviceDesc, DEVPKEY_Device_FriendlyName,
};
use windows::Win32::Foundation::{DEVPROPKEY, ERROR_SUCCESS};
use windows::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIfTable2, MIB_IF_TABLE2};
use windows::Win32::NetworkManagement::Ndis::{IfOperStatusUp, MediaConnectStateConnected};
use windows::Win32::System::Power::PowerReadACValueIndex;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
use windows::core::GUID;

use crate::checkup::{Area, Check, Fix, Link, Slot, Verdict, integrated, link};
use crate::devices::{list, node, number, resources, text};
use crate::reg;
use crate::util::from_wide;

// pciprop.h: the link's speed (1 = 2.5 GT/s … 5 = 32 GT/s) and lanes.
const PCI: GUID = GUID::from_u128(0x3ab22e31_8264_4b4e_9af5_a8d2d8e33e62);
const CURRENT_SPEED: DEVPROPKEY = DEVPROPKEY { fmtid: PCI, pid: 9 };
const CURRENT_WIDTH: DEVPROPKEY = DEVPROPKEY {
    fmtid: PCI,
    pid: 10,
};
const MAX_SPEED: DEVPROPKEY = DEVPROPKEY {
    fmtid: PCI,
    pid: 11,
};
const MAX_WIDTH: DEVPROPKEY = DEVPROPKEY {
    fmtid: PCI,
    pid: 12,
};

pub fn checks() -> Vec<Check> {
    let mut out = pci();
    out.extend(security());
    out.extend(gaming());
    out.extend(power());
    out.extend(storage());
    out.extend(ethernet());
    out.extend(mouse());
    out.extend(timer());
    let gpus = crate::gpu::adapters();
    out.extend(drawing(&gpus));
    out.extend(monitors(&gpus));
    // One reading of the crash records serves both.
    if let Ok(crashes) = crate::crashes::read() {
        out.extend(gpu_trouble(&crashes));
        out.extend(hardware_trouble(
            &crashes.crashes,
            crate::sysinfo::now_filetime(),
        ));
    }
    out
}

/// A machine with both the processor's own GPU and a graphics card: the
/// card's name, if so.
fn card_beside_integrated(gpus: &[crate::gpu::GpuBrief]) -> Option<&str> {
    if !gpus.iter().any(|g| g.integrated) {
        return None;
    }
    gpus.iter().find(|g| !g.integrated).map(|g| &*g.name)
}

/// Monitors plugged into the motherboard while a graphics card is in: a
/// game drawn on the card has each frame copied across to be shown.
fn monitors(gpus: &[crate::gpu::GpuBrief]) -> Option<Check> {
    let card = card_beside_integrated(gpus)?;
    let integrated = |name: &str| gpus.iter().any(|g| g.integrated && &*g.name == name);
    let displays = crate::displays::displays();
    if displays.is_empty() {
        return None;
    }
    let label = |d: &crate::displays::Display| {
        if d.name.is_empty() {
            d.device.trim_start_matches(r"\\.\").to_string()
        } else {
            d.name.clone()
        }
    };
    let on_board: Vec<&crate::displays::Display> =
        displays.iter().filter(|d| integrated(&d.gpu)).collect();
    let key = "monitor-gpu";
    let title = "Monitors and the graphics card";
    Some(match on_board.iter().find(|d| d.primary) {
        Some(main) => Check::new(
            key,
            Area::Displays,
            title,
            Verdict::Consider,
            format!(
                "{}, the main monitor, is plugged into the motherboard (the processor's GPU)",
                label(main)
            ),
            format!(
                "A game drawn on the {card} has every frame copied over to the processor's GPU to \
be shown: some frame rate and a little delay are lost, and the card's own display features (G-SYNC, \
FreeSync) do not apply."
            ),
        )
        .fix(Fix::Hand(
            "Move the monitor's cable from the motherboard's video output to one on the graphics \
card."
                .into(),
        )),
        None if !on_board.is_empty() => Check::new(
            key,
            Area::Displays,
            title,
            Verdict::Info,
            format!(
                "{} on the motherboard; the main monitor on the card",
                on_board.iter().map(|d| label(d)).collect::<Vec<_>>().join(", ")
            ),
            "Fine for a second screen. A game moved onto it has each frame copied over from the \
card.",
        ),
        None => Check::new(
            key,
            Area::Displays,
            title,
            Verdict::Good,
            format!("Every monitor is plugged into the {card}"),
            "",
        ),
    })
}

/// The display driver's resets and the GPU's errors over the last week, as
/// the Crashes page has them (a report Error Reporting logs again and again
/// counts once, a burst of errors once).
fn gpu_trouble(crashes: &crate::crashes::Crashes) -> Option<Check> {
    use crate::crashes::CrashKind;
    const DAYS: i64 = 7;
    let since = crate::sysinfo::now_filetime() - DAYS * 86_400 * 10_000_000;
    let recent = || crashes.crashes.iter().filter(|c| c.at >= since);
    // The display driver's own (Display 4101, no code) and a graphics
    // engine's timeouts; not the other drivers Windows recovered.
    let resets: Vec<i64> = recent()
        .filter(|c| {
            c.kind == CrashKind::DriverReset
                && c.code.is_none_or(|code| matches!(code, 0x117 | 0x141))
        })
        .map(|c| c.at)
        .collect();
    let errors: Vec<i64> = recent()
        .filter(|c| c.kind == CrashKind::GpuError)
        .map(|c| c.at)
        .collect();
    let key = "gpu-errors";
    let title = "Display driver resets and GPU errors";
    let Some(&last) = resets.iter().chain(&errors).max() else {
        return Some(Check::new(
            key,
            Area::Graphics,
            title,
            Verdict::Good,
            format!("None in the last {DAYS} days"),
            "",
        ));
    };
    let mut parts = Vec::new();
    match resets.len() {
        0 => {}
        1 => parts.push("1 driver reset".to_string()),
        n => parts.push(format!("{n} driver resets")),
    }
    match errors.len() {
        0 => {}
        1 => parts.push("GPU errors once".to_string()),
        2 => parts.push("GPU errors twice".to_string()),
        n => parts.push(format!("GPU errors {n} times")),
    }
    let when = crate::sysinfo::local_time(last)
        .map(|t| t.chars().take(16).collect::<String>())
        .unwrap_or_default();
    Some(
        Check::new(
            key,
            Area::Graphics,
            title,
            Verdict::Consider,
            format!(
                "{} in the last {DAYS} days, the last at {when}",
                parts.join(" and ")
            ),
            "The driver recovered each time, with a black screen for a moment or a game that \
closed. Many point at the driver, an overclock or undervolt, the card's power or its heat. The \
Crashes page lists them.",
        )
        .fix(Fix::Hand(
            "Reinstall the graphics driver cleanly (its maker's installer offers a clean \
install), and undo any overclock or undervolt to see whether they stop."
                .into(),
        )),
    )
}

/// How far back the hardware's errors count.
const HARDWARE_DAYS: i64 = 30;

/// A hardware error line with what it is about.
type HardwareLine<'a> = (&'a crate::crashes::Crash, crate::crashes::Hardware);

/// What the hardware reported over the last month, as the Crashes page has
/// it: the machine's own reports (processor, memory, PCI Express) and its
/// own drives'. A disk that is not the machine's (a USB one, a mounted
/// image, one not attached any more) does not count against it.
fn hardware_trouble(crashes: &[crate::crashes::Crash], now: i64) -> Vec<Check> {
    use crate::crashes::Part;
    let since = now - HARDWARE_DAYS * 86_400 * 10_000_000;
    let (drives, machine): (Vec<HardwareLine>, Vec<HardwareLine>) = crashes
        .iter()
        .filter(|c| c.at >= since)
        .filter_map(|c| Some((c, c.hardware?)))
        .partition(|(_, h)| matches!(h.part, Part::Disk | Part::FileSystem));
    vec![machine_errors(&machine), drive_errors(&drives)]
}

/// "Fast SSD 2TB (disk 1): drive reset ×2, bad block; Volume C:: file
/// system corrupt": each part with what it had and how many times.
fn tally(lines: &[HardwareLine]) -> String {
    const SHOWN: usize = 3;
    let mut parts: Vec<(&str, Vec<(String, u32)>)> = Vec::new();
    for (c, h) in lines {
        let at = match parts.iter().position(|(p, _)| *p == c.program) {
            Some(at) => at,
            None => {
                parts.push((&c.program, Vec::new()));
                parts.len() - 1
            }
        };
        let cause = h.cause();
        let causes = &mut parts[at].1;
        match causes.iter_mut().find(|(known, _)| *known == cause) {
            Some((_, n)) => *n += c.times(),
            None => causes.push((cause, c.times())),
        }
    }
    let mut out: Vec<String> = parts
        .iter()
        .take(SHOWN)
        .map(|(part, causes)| {
            let causes: Vec<String> = causes
                .iter()
                .map(|(cause, n)| {
                    // "Drive reset" inside a sentence; "PCI Express" stays.
                    let mut letters = cause.chars();
                    let first = letters.next().unwrap_or(' ');
                    let acronym = letters.next().is_some_and(char::is_uppercase);
                    let cause = if acronym {
                        cause.clone()
                    } else {
                        format!("{}{}", first.to_lowercase(), &cause[first.len_utf8()..])
                    };
                    match n {
                        1 => cause,
                        n => format!("{cause} ×{n}"),
                    }
                })
                .collect();
            format!("{part}: {}", causes.join(", "))
        })
        .collect();
    if parts.len() > SHOWN {
        out.push(format!("and {} more", parts.len() - SHOWN));
    }
    out.join("; ")
}

/// The minute a FILETIME falls in, in local time.
fn minute(at: i64) -> String {
    crate::sysinfo::local_time(at)
        .map(|t| t.chars().take(16).collect())
        .unwrap_or_default()
}

fn machine_errors(lines: &[HardwareLine]) -> Check {
    let key = "hardware-errors";
    let title = "Hardware errors (processor, memory, PCI Express)";
    let Some(last) = lines.iter().map(|(c, _)| c.at).max() else {
        return Check::new(
            key,
            Area::System,
            title,
            Verdict::Good,
            format!("None in the last {HARDWARE_DAYS} days"),
            "",
        );
    };
    let now = format!(
        "{} in the last {HARDWARE_DAYS} days, the last at {}",
        tally(lines),
        minute(last)
    );
    if lines.iter().any(|(_, h)| !h.corrected) {
        Check::new(
            key,
            Area::System,
            title,
            Verdict::Change,
            now,
            "An error the hardware cannot correct stops Windows: a blue screen or a sudden \
restart. An overclock, memory timings (XMP or EXPO), an undervolt or heat are the usual causes; a \
part that does it at default settings is faulty. The Crashes page lists each one.",
        )
        .fix(Fix::Firmware(
            "Load the default settings (no overclock or undervolt, the memory profile off) and \
see whether the errors stop; then bring the settings back one at a time."
                .into(),
        ))
    } else {
        Check::new(
            key,
            Area::System,
            title,
            Verdict::Consider,
            now,
            "Corrected, so nothing was lost; they still show a part working at the edge of what \
it holds: an overclock or undervolt, memory timings, a card or riser cable not seated well, or a \
link's power saving. The Crashes page lists each one with the device it came from.",
        )
        .fix(Fix::Hand(
            "For the processor or memory: undo any overclock, undervolt or memory profile and \
see whether they stop. For a PCI Express link: reseat the card or its riser cable; turning off \
link power saving (ASPM) is the other thing to try."
                .into(),
        ))
    }
}

fn drive_errors(lines: &[HardwareLine]) -> Check {
    let key = "disk-errors";
    let title = "Disk and file system errors";
    let (own, other): (Vec<HardwareLine>, Vec<HardwareLine>) = lines
        .iter()
        .copied()
        .partition(|(_, h)| h.own == Some(true));
    let Some(last) = own.iter().map(|(c, _)| c.at).max() else {
        let left_out: u32 = other.iter().map(|(c, _)| c.times()).sum();
        return Check::new(
            key,
            Area::Storage,
            title,
            Verdict::Good,
            format!("None on this PC's own drives in the last {HARDWARE_DAYS} days"),
            match left_out {
                0 => String::new(),
                n => format!(
                    "{n} on removable or virtual disks, or on disks not attached now, are left \
out: taking one away while it is in use logs errors. The Crashes page lists them."
                ),
            },
        );
    };
    let now = format!(
        "{} in the last {HARDWARE_DAYS} days, the last at {}",
        tally(&own),
        minute(last)
    );
    if own.iter().any(|(_, h)| !h.corrected) {
        Check::new(
            key,
            Area::Storage,
            title,
            Verdict::Change,
            now,
            "One of this PC's own drives failed to read or write, or its file system was found \
damaged. Copy what matters off it first. The Crashes page lists each one.",
        )
        .fix(Fix::Hand(
            "Back the drive up, then check it: its maker's tool reads its health, and chkdsk \
with /scan checks the file system while the volume stays in use."
                .into(),
        ))
    } else {
        Check::new(
            key,
            Area::Storage,
            title,
            Verdict::Consider,
            now,
            "The drive answered in the end, after a retry or a reset; whatever read or wrote \
there waited meanwhile, for seconds: a freeze in a game. Now and then is noise. When it keeps \
coming, look at the drive's firmware, its cable or slot, its heat, and for an NVMe drive its \
link's power saving. The Crashes page lists each one.",
        )
    }
}

/// How long `drawing` watches.
const DRAWING_WATCH: std::time::Duration = std::time::Duration::from_secs(4);
/// Frames a second that count as drawing all the time.
const DRAWING_FPS: f32 = 20.0;

/// Programs that keep drawing frames while another one is in front: an
/// animation, a video or a page nobody is looking at keeps the graphics
/// card busy, costs power and can take frames from a game. Watched for a
/// few seconds through the graphics runtimes' own events, as the Stutters
/// page does: no program is opened for it.
///
/// Where there is the processor's GPU and a graphics card, the same few
/// seconds tell which one each drawing program works on: a game left on the
/// processor's own runs a fraction as fast. That is read from the GPUs'
/// statistics, for which each process is opened to query only.
fn drawing(gpus: &[crate::gpu::GpuBrief]) -> Vec<Check> {
    use std::collections::HashMap;
    use std::sync::Arc;
    let mut out = Vec::new();
    let Ok(mut tracer) = crate::frames::FrameTracer::start_as("Anabolic-Drawing", true) else {
        return out;
    };
    let watching = card_beside_integrated(gpus).map(|_| {
        let mut scanner = crate::scan::ProcessScanner::new();
        let pids: Vec<u32> = match scanner.refresh() {
            Ok(()) => scanner
                .entries()
                .map(|e| e.pid())
                .filter(|&p| p > 4)
                .collect(),
            Err(_) => Vec::new(),
        };
        std::thread::spawn(move || crate::gpu::watch_processes(&pids, DRAWING_WATCH))
    });
    std::thread::sleep(DRAWING_WATCH);
    let mut scanner = crate::scan::ProcessScanner::new();
    if scanner.refresh().is_err() {
        return out;
    }
    // pid -> (parent, file name)
    let procs: HashMap<u32, (u32, String)> = scanner
        .entries()
        .map(|e| {
            let image = e.image();
            let name = image.rsplit('\\').next().unwrap_or(&image).to_string();
            (e.pid(), (e.sample().ppid, name))
        })
        .collect();
    let stats = tracer.take(|pid| procs.get(&pid).map(|(_, n)| Arc::from(n.as_str())));
    drop(tracer);
    let front = crate::foreground::front().map(|f| owner(&procs, f.pid));
    let mut seen: Vec<(String, f32)> = Vec::new();
    for p in &stats.processes {
        let name = &*p.name;
        if p.fps < DRAWING_FPS || name.eq_ignore_ascii_case("dwm.exe") {
            continue;
        }
        let app = owner(&procs, p.pid);
        if Some(app) == front || p.window.as_ref().is_some_and(|w| w.foreground) {
            continue;
        }
        let app_name = procs.get(&app).map_or(name, |(_, n)| n.as_str());
        let label = if app_name.eq_ignore_ascii_case(name) {
            name.to_string()
        } else {
            format!("{name} for {app_name}")
        };
        match seen.iter_mut().find(|(l, _)| *l == label) {
            Some(entry) => entry.1 = entry.1.max(p.fps),
            None => seen.push((label, p.fps)),
        }
    }
    seen.sort_by(|a, b| b.1.total_cmp(&a.1));
    if let Some(usage) = watching.and_then(|w| w.join().ok()) {
        out.extend(on_integrated(&stats, &procs, gpus, &usage));
    }
    out.push(if seen.is_empty() {
        Check::new(
            "drawing-in-background",
            Area::Graphics,
            "Drawing in the background",
            Verdict::Good,
            "Only the program in front draws all the time",
            "",
        )
    } else {
        let now = seen
            .iter()
            .enumerate()
            .map(|(i, (label, fps))| {
                if i == 0 {
                    format!("{label}, {fps:.0} frames a second")
                } else {
                    format!("{label}, {fps:.0}")
                }
            })
            .collect::<Vec<_>>()
            .join("; ");
        Check::new(
            "drawing-in-background",
            Area::Graphics,
            "Drawing in the background",
            Verdict::Consider,
            now,
            "Each kept drawing while another program was in front: an animation, a video or \
a page nobody is looking at. That keeps the graphics card and its power busy for nothing on \
screen, and a game in front can lose a few frames to it. A window minimized or closed usually \
stops drawing.",
        )
        .fix(Fix::Hand(
            "Minimize or close its window, or turn its animations off".into(),
        ))
    });
    out
}

/// Programs that drew their frames on the processor's own GPU while a
/// graphics card was there: from how much each drew on each GPU (`usage`,
/// pid -> (GPU, busiest drawing engine percent)).
fn on_integrated(
    stats: &crate::frames::FrameStats,
    procs: &std::collections::HashMap<u32, (u32, String)>,
    gpus: &[crate::gpu::GpuBrief],
    usage: &std::collections::HashMap<u32, Vec<(usize, f32)>>,
) -> Option<Check> {
    let card = card_beside_integrated(gpus)?;
    let me = std::process::id();
    let mut drew_any = false;
    // (program, its GPU, frames a second)
    let mut found: Vec<(String, String, f32)> = Vec::new();
    for p in &stats.processes {
        // The desktop's compositor draws on the GPU the monitors hang off.
        if p.fps < DRAWING_FPS || p.pid == me || p.name.eq_ignore_ascii_case("dwm.exe") {
            continue;
        }
        let Some(used) = usage.get(&p.pid) else {
            continue;
        };
        drew_any = true;
        let most = |integrated: bool| {
            used.iter()
                .filter(|(g, _)| gpus.get(*g).is_some_and(|g| g.integrated == integrated))
                .max_by(|a, b| a.1.total_cmp(&b.1))
                .copied()
        };
        let on_card = most(false).map_or(0.0, |(_, u)| u);
        if let Some((gpu, drew)) = most(true)
            && drew >= 1.0
            && drew > on_card
        {
            let app = owner(procs, p.pid);
            let name = procs.get(&app).map_or(&*p.name, |(_, n)| n.as_str());
            if !found.iter().any(|(n, _, _)| n.eq_ignore_ascii_case(name)) {
                found.push((name.to_string(), gpus[gpu].name.to_string(), p.fps));
            }
        }
    }
    let key = "drawing-gpu";
    let title = "Programs on the processor's GPU";
    if found.is_empty() {
        return drew_any.then(|| {
            Check::new(
                key,
                Area::Graphics,
                title,
                Verdict::Good,
                format!("The programs drawing work on the {card}"),
                "",
            )
        });
    }
    found.sort_by(|a, b| b.2.total_cmp(&a.2));
    let now = found
        .iter()
        .map(|(name, gpu, fps)| format!("{name} draws on {gpu}, {fps:.0} frames a second"))
        .collect::<Vec<_>>()
        .join("; ");
    let mut why = format!(
        "The processor's own GPU is a fraction as fast as the {card}, which sits by: a game there \
runs slowly. Windows picks the GPU for each program unless the program chooses itself."
    );
    let saving = power_saving_choices();
    if let Some((name, _, _)) = found
        .iter()
        .find(|(name, _, _)| saving.iter().any(|s| s.eq_ignore_ascii_case(name)))
    {
        why.push_str(&format!(
            " Windows' graphics settings give {name} the power-saving GPU."
        ));
    }
    Some(
        Check::new(key, Area::Graphics, title, Verdict::Consider, now, why).fix(Fix::open(
            "Graphics settings: High performance",
            "ms-settings:display-advancedgraphics",
        )),
    )
}

/// The programs Windows' graphics settings give the power-saving GPU, by
/// file name.
fn power_saving_choices() -> Vec<String> {
    let Some(key) = reg::open(
        HKEY_CURRENT_USER,
        r"Software\Microsoft\DirectX\UserGpuPreferences",
        false,
    ) else {
        return Vec::new();
    };
    reg::values(&key)
        .into_iter()
        .filter(|(_, v)| matches!(v, reg::Value::Text(t) if t.contains("GpuPreference=1;")))
        .filter_map(|(path, _)| Some(path.rsplit('\\').next()?.to_string()))
        .collect()
}

/// The program a drawing process belongs to: up through parents of the same
/// name (a browser's GPU process is the browser's child), and from WebView2,
/// which draws for another program, to that program.
fn owner(procs: &std::collections::HashMap<u32, (u32, String)>, pid: u32) -> u32 {
    let mut at = pid;
    for _ in 0..16 {
        let Some((parent, name)) = procs.get(&at) else {
            break;
        };
        let Some((_, parent_name)) = procs.get(parent) else {
            break;
        };
        if parent_name.eq_ignore_ascii_case(name) || name.eq_ignore_ascii_case("msedgewebview2.exe")
        {
            at = *parent;
        } else {
            break;
        }
    }
    at
}

/// The timer's resolution, and the program whose request set it.
fn timer() -> Option<Check> {
    use crate::timer::words;
    let t = crate::timer::read().ok()?;
    let mut now = words(t.current_ms);
    if t.raised()
        && let Some(first) = t.requests.first()
    {
        let others = t
            .requests
            .iter()
            .filter(|r| r.name != first.name)
            .map(|r| r.name.as_str())
            .collect::<std::collections::BTreeSet<_>>()
            .len();
        now.push_str(&format!("; {} asks for {}", first.name, words(first.ms)));
        if others > 0 {
            now.push_str(&format!(
                ", {others} other program{} for less",
                if others == 1 { "" } else { "s" }
            ));
        }
    } else if !t.raised() {
        now.push_str(", Windows' default");
    }
    Some(Check::new(
        "timer-resolution",
        Area::System,
        "Timer resolution",
        Verdict::Info,
        now,
        "How often Windows' clock interrupt fires. A finer timer lets programs sleep and pace \
frames on time; it also wakes the processor more often, which costs power and heat at idle. \
The Stutters page lists who asks for it.",
    ))
}

fn name_of(inst: u32) -> String {
    text(inst, &DEVPKEY_Device_FriendlyName)
        .or_else(|| text(inst, &DEVPKEY_Device_DeviceDesc))
        .unwrap_or_else(|| "Device".into())
}

/// The largest memory range a device was given: a graphics card's window
/// onto its own memory (its BAR), 256 MB without Resizable BAR and all of
/// it with.
fn largest_range(inst: u32) -> Option<u64> {
    // MEM_DES and MEM_LARGE_DES alike: count, type, base, end.
    [ResType_Mem, ResType_MemLarge]
        .into_iter()
        .flat_map(|kind| resources(inst, kind))
        .filter_map(|d| {
            let base = u64::from_le_bytes(d.get(8..16)?.try_into().ok()?);
            let end = u64::from_le_bytes(d.get(16..24)?.try_into().ok()?);
            (end > base).then(|| end - base + 1)
        })
        .max()
}

fn pcie_link(inst: u32) -> Link {
    Link {
        width: number(inst, &CURRENT_WIDTH).unwrap_or(0),
        max_width: number(inst, &MAX_WIDTH).unwrap_or(0),
        generation: number(inst, &CURRENT_SPEED).unwrap_or(0),
        max_generation: number(inst, &MAX_SPEED).unwrap_or(0),
    }
}

/// Graphics cards (class 03) and NVMe drives (class 01, 08): their links,
/// and a card's Resizable BAR.
fn pci() -> Vec<Check> {
    let mut out = Vec::new();
    let Ok(ids) = crate::devices::instance_ids(Some("PCI")) else {
        return out;
    };
    let (mut gpus, mut drives) = (0, 0);
    for id in ids {
        let Some(inst) = node(&id) else {
            continue;
        };
        let compatible = list(inst, &DEVPKEY_Device_CompatibleIds);
        let class = |c: &str| {
            compatible
                .iter()
                .any(|x| x.to_uppercase().contains(&format!("CC_{c}")))
        };
        if class("0300") || class("0302") {
            let name = name_of(inst);
            if integrated(&name) {
                continue;
            }
            out.extend(link(Slot::Graphics, gpus, &name, pcie_link(inst)));
            out.extend(rebar(gpus, &name, largest_range(inst)));
            gpus += 1;
        } else if class("010802") {
            // The controller is "Standard NVM Express Controller"; the drive
            // hangs off it under its own name.
            let mut child = 0u32;
            let name = if unsafe { CM_Get_Child(&mut child, inst, 0) } == CR_SUCCESS {
                name_of(child)
            } else {
                name_of(inst)
            };
            out.extend(link(Slot::Drive, drives, &name, pcie_link(inst)));
            drives += 1;
        }
    }
    out
}

fn size(bytes: u64) -> String {
    const GB: u64 = 1 << 30;
    if bytes >= GB {
        format!("{} GB", (bytes as f64 / GB as f64).round())
    } else {
        format!("{} MB", bytes >> 20)
    }
}

fn rebar(index: usize, name: &str, window: Option<u64>) -> Option<Check> {
    let window = window?;
    const GB: u64 = 1 << 30;
    let key = format!("rebar-{index}");
    let title = format!("{name}: Resizable BAR");
    Some(if window >= GB {
        Check::new(
            key,
            Area::Graphics,
            title,
            Verdict::Good,
            format!(
                "On: the processor sees {} of the card's memory at once",
                size(window)
            ),
            "",
        )
    } else {
        Check::new(
            key,
            Area::Graphics,
            title,
            Verdict::Consider,
            format!(
                "Off: the processor sees the card's memory through a {} window",
                size(window)
            ),
            "With Resizable BAR the processor can write to all of the card's memory at once. \
Some games gain a few percent and a few lose (NVIDIA's driver turns it on per game). It needs \
Above 4G decoding in the firmware, and Windows installed in UEFI mode.",
        )
        .fix(Fix::Firmware(
            "Turn on Above 4G Decoding and Re-Size BAR Support (under PCI or PCIe settings)."
                .into(),
        ))
    })
}

/// Virtualization-based security and memory integrity (HVCI), as running
/// now: SYSTEM_ISOLATED_USER_MODE_INFORMATION's first byte.
fn security() -> Option<Check> {
    let mut info = [0u8; 16];
    let mut returned = 0u32;
    let status = unsafe {
        crate::ntapi::NtQuerySystemInformation(
            crate::ntapi::SystemIsolatedUserModeInformation,
            info.as_mut_ptr().cast(),
            info.len() as u32,
            &mut returned,
        )
    };
    if !crate::ntapi::nt_success(status) {
        return None;
    }
    let vbs = info[0] & 1 != 0;
    let hvci = info[0] & 2 != 0;
    let (now, why) = if hvci {
        (
            "On (with virtualization-based security)",
            "It keeps malicious and vulnerable drivers out of the kernel by checking their code \
in an isolated part of memory. The checks cost a little: Microsoft's own advice for gaming PCs \
mentions turning it off while playing and back on afterwards. It is a security trade, not a \
fault.",
        )
    } else if vbs {
        (
            "Off; virtualization-based security is on",
            "Drivers' code is not checked in isolated memory: a vulnerable driver can be used to \
reach the kernel. Windows Security turns it on; an old driver can stop it.",
        )
    } else {
        (
            "Off",
            "Drivers' code is not checked in isolated memory: a vulnerable driver can be used to \
reach the kernel. Windows Security turns it on; an old driver can stop it.",
        )
    };
    Some(
        Check::new(
            "memory-integrity",
            Area::System,
            "Memory integrity",
            Verdict::Info,
            now,
            why,
        )
        .fix(Fix::open(
            "Core isolation",
            "windowsdefender://coreisolation",
        )),
    )
}

const GAME_DVR: &str = r"Software\Microsoft\Windows\CurrentVersion\GameDVR";

fn gaming() -> Vec<Check> {
    let mut out = Vec::new();
    let allowed = reg::number_at(
        HKEY_LOCAL_MACHINE,
        r"SOFTWARE\Policies\Microsoft\Windows\GameDVR",
        "AllowGameDVR",
    ) != Some(0);
    let capture = reg::number_at(HKEY_CURRENT_USER, GAME_DVR, "AppCaptureEnabled") != Some(0);
    let background =
        reg::number_at(HKEY_CURRENT_USER, GAME_DVR, "HistoricalCaptureEnabled") == Some(1);
    let captures = Fix::open("Captures settings", "ms-settings:gaming-gamedvr");
    out.push(if allowed && capture && background {
        Check::new(
            "background-recording",
            Area::Graphics,
            "Background recording",
            Verdict::Change,
            "On: the last minutes of every game are recorded",
            "Xbox Game Bar keeps recording so that it can save what just happened: the card's \
video encoder runs all the time, and some games lose a few frames per second.",
        )
        .fix(captures)
    } else {
        Check::new(
            "background-recording",
            Area::Graphics,
            "Background recording",
            Verdict::Good,
            "Off",
            "",
        )
    });

    let game_mode = reg::number_at(
        HKEY_CURRENT_USER,
        r"Software\Microsoft\GameBar",
        "AutoGameModeEnabled",
    ) != Some(0);
    out.push(if game_mode {
        Check::new(
            "game-mode",
            Area::Graphics,
            "Windows Game Mode",
            Verdict::Good,
            "On",
            "",
        )
    } else {
        Check::new(
            "game-mode",
            Area::Graphics,
            "Windows Game Mode",
            Verdict::Consider,
            "Off",
            "During play it keeps Windows Update from installing drivers and showing restart \
notices, and gives the game first claim on the processor.",
        )
        .fix(Fix::open("Game Mode", "ms-settings:gaming-gamemode"))
    });

    let graphics = Fix::open("Graphics settings", "ms-settings:display-advancedgraphics");
    match crate::gpu::gpu_scheduling() {
        Some((_, true)) => out.push(Check::new(
            "gpu-scheduling",
            Area::Graphics,
            "Hardware-accelerated GPU scheduling",
            Verdict::Good,
            "On",
            "The card schedules its own work. Frame generation (DLSS 3 and later) needs it.",
        )),
        Some((_, false)) => out.push(
            Check::new(
                "gpu-scheduling",
                Area::Graphics,
                "Hardware-accelerated GPU scheduling",
                Verdict::Consider,
                "Off",
                "Frame generation (DLSS 3 and later) needs it on; otherwise the difference is \
small either way. It takes a restart.",
            )
            .fix(graphics),
        ),
        None => {}
    }
    out
}

/// Windows 11's power mode on top of the plan.
const BEST_EFFICIENCY: GUID = GUID::from_u128(0x961cc777_2547_4f9d_8174_7d86181b8a7a);
const BEST_PERFORMANCE: GUID = GUID::from_u128(0xded574b5_45a0_4f42_8737_46345c09c238);
const NO_SUBGROUP: GUID = GUID::from_u128(0xfea3413e_7e05_4911_9a71_700331f1c294);
const PERSONALITY: GUID = GUID::from_u128(0x245d8541_3943_4422_b025_13a784f679b7);
const USB_SUBGROUP: GUID = GUID::from_u128(0x2a737441_1930_4402_8d77_b2bebba308a3);
const USB_SUSPEND: GUID = GUID::from_u128(0x48e6b7a6_50f5_4782_a5d4_53bb8f07e226);

#[link(name = "powrprof", kind = "raw-dylib")]
unsafe extern "system" {
    fn PowerGetEffectiveOverlayScheme(overlay: *mut GUID) -> u32;
}

fn power() -> Vec<Check> {
    let mut out = Vec::new();
    let settings = || Fix::open("Power settings", "ms-settings:powersleep");
    let Some(plan) = crate::power::active() else {
        return out;
    };
    let name = crate::power::name(&plan);
    let mut overlay = GUID::zeroed();
    let overlay = (unsafe { PowerGetEffectiveOverlayScheme(&mut overlay) } == 0).then_some(overlay);
    let mode = match overlay {
        Some(g) if g == BEST_EFFICIENCY => ", power mode Best power efficiency",
        Some(g) if g == BEST_PERFORMANCE => ", power mode Best performance",
        _ => "",
    };
    // A plan's kind, whatever its name and GUID: copies of Ultimate
    // Performance get a GUID of their own. 0 saver, 1 high, 2 balanced.
    let mut personality = 2u32;
    let _ = unsafe {
        PowerReadACValueIndex(
            None,
            Some(&plan),
            Some(&NO_SUBGROUP),
            Some(&PERSONALITY),
            &mut personality,
        )
    };
    out.push(if personality == 0 {
        Check::new(
            "power-plan",
            Area::Power,
            "Power plan",
            Verdict::Change,
            format!("{name}{mode}"),
            "The processor is held to low clocks to save energy.",
        )
        .fix(settings())
    } else if overlay == Some(BEST_EFFICIENCY) {
        Check::new(
            "power-plan",
            Area::Power,
            "Power plan",
            Verdict::Consider,
            format!("{name}{mode}"),
            "Windows favours saving energy over speed: the processor boosts later and less.",
        )
        .fix(settings())
    } else if personality == 1 {
        Check::new(
            "power-plan",
            Area::Power,
            "Power plan",
            Verdict::Info,
            format!("{name}{mode}"),
            "The cores never rest deeply: idle power and heat are higher. Recent processors \
boost as high under Balanced.",
        )
    } else {
        Check::new(
            "power-plan",
            Area::Power,
            "Power plan",
            Verdict::Good,
            format!("{name}{mode}"),
            "",
        )
    });

    let mut usb = 0u32;
    if unsafe {
        PowerReadACValueIndex(
            None,
            Some(&plan),
            Some(&USB_SUBGROUP),
            Some(&USB_SUSPEND),
            &mut usb,
        )
    } == ERROR_SUCCESS
    {
        out.push(Check::new(
            "usb-suspend",
            Area::Power,
            "USB selective suspend",
            Verdict::Info,
            if usb == 1 { "On" } else { "Off" },
            "Idle USB devices are put to sleep. A device that wakes slowly can drop out for a \
moment: a known cause of crackling USB audio and of a mouse that stalls on some hubs.",
        ));
    }

    let fast = reg::number_at(
        HKEY_LOCAL_MACHINE,
        r"SYSTEM\CurrentControlSet\Control\Session Manager\Power",
        "HiberbootEnabled",
    ) == Some(1)
        && reg::number_at(
            HKEY_LOCAL_MACHINE,
            r"SYSTEM\CurrentControlSet\Control\Power",
            "HibernateEnabled",
        ) != Some(0);
    out.push(
        Check::new(
            "fast-startup",
            Area::Power,
            "Fast startup",
            Verdict::Info,
            if fast { "On" } else { "Off" },
            if fast {
                "Shut down saves the kernel and drivers to disk and starts from them: a \
driver's trouble survives a shut down, and the uptime does not reset. Restart starts clean."
            } else {
                "Shut down ends everything; starting takes a little longer."
            },
        )
        .fix(Fix::Hand(
            "Control Panel > Power Options > Choose what the power buttons do".into(),
        )),
    );

    let pending = reg::open(
        HKEY_LOCAL_MACHINE,
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\Component Based Servicing\RebootPending",
        false,
    )
    .is_some()
        || reg::open(
            HKEY_LOCAL_MACHINE,
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\WindowsUpdate\Auto Update\RebootRequired",
            false,
        )
        .is_some();
    out.push(if pending {
        Check::new(
            "restart-pending",
            Area::System,
            "Restart",
            Verdict::Consider,
            "Updates wait for a restart",
            "Installed updates take effect at the next restart; until then some are half done, \
and Windows may restart by itself outside active hours.",
        )
        .fix(Fix::Hand("Restart when it suits you.".into()))
    } else {
        Check::new(
            "restart-pending",
            Area::System,
            "Restart",
            Verdict::Good,
            "No restart pending",
            "",
        )
    });
    out
}

fn storage() -> Option<Check> {
    let off = reg::number_at(
        HKEY_LOCAL_MACHINE,
        r"SYSTEM\CurrentControlSet\Control\FileSystem",
        "DisableDeleteNotification",
    ) == Some(1);
    Some(if off {
        Check::new(
            "trim",
            Area::Storage,
            "TRIM",
            Verdict::Change,
            "Off",
            "SSDs are not told which blocks are free: writing slows down over time and the \
drives wear faster.",
        )
        .fix(Fix::Hand(
            "In a terminal run as administrator: fsutil behavior set DisableDeleteNotify 0".into(),
        ))
    } else {
        Check::new("trim", Area::Storage, "TRIM", Verdict::Good, "On", "")
    })
}

/// The speeds a network adapter's driver offers ("1.0 Gbps Full Duplex",
/// "2.5 Gbps Full Duplex"), in bits per second.
pub(crate) fn offered_speed(text: &str) -> Option<u64> {
    let t = text.to_lowercase();
    let bytes = t.as_bytes();
    // "Gb" or "Mb", and the number just before it.
    (1..bytes.len()).find_map(|i| {
        let unit = match (bytes[i - 1], bytes[i]) {
            (b'g', b'b') => 1e9,
            (b'm', b'b') => 1e6,
            _ => return None,
        };
        let head = t[..i - 1].trim_end();
        let start = head
            .rfind(|c: char| !(c.is_ascii_digit() || c == '.'))
            .map_or(0, |at| at + 1);
        let n: f64 = head[start..].parse().ok()?;
        Some((n * unit) as u64)
    })
}

const NET_CLASS: &str =
    r"SYSTEM\CurrentControlSet\Control\Class\{4d36e972-e325-11ce-bfc1-08002be10318}";

/// The adapter's driver settings key, by its interface GUID.
fn adapter_key(guid: &GUID) -> Option<String> {
    let want = format!("{guid:?}").to_lowercase();
    let class = reg::open(HKEY_LOCAL_MACHINE, NET_CLASS, false)?;
    reg::subkeys(&class).into_iter().find_map(|sub| {
        let path = format!(r"{NET_CLASS}\{sub}");
        let id = reg::text_at(HKEY_LOCAL_MACHINE, &path, "NetCfgInstanceId")?;
        (id.trim_matches(['{', '}']).to_lowercase() == want).then_some(path)
    })
}

/// Wired adapters held far below what they can do: a gigabit port at 100
/// Mbps is a cable missing wires, nearly always.
fn ethernet() -> Vec<Check> {
    let mut out = Vec::new();
    let mut table: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
    if unsafe { GetIfTable2(&mut table) }.is_err() || table.is_null() {
        return out;
    }
    let rows = unsafe {
        std::slice::from_raw_parts((*table).Table.as_ptr(), (*table).NumEntries as usize)
    };
    for row in rows {
        let flags = row.InterfaceAndOperStatusFlags._bitfield;
        let hardware = flags & 1 != 0 && flags & 2 == 0;
        // IF_TYPE_ETHERNET_CSMACD
        if !hardware
            || row.Type != 6
            || row.OperStatus != IfOperStatusUp
            || row.MediaConnectState != MediaConnectStateConnected
        {
            continue;
        }
        let name = from_wide(&row.Description);
        let speed = row.ReceiveLinkSpeed.max(row.TransmitLinkSpeed);
        let Some(key) = adapter_key(&row.InterfaceGuid) else {
            continue;
        };
        let offered: Vec<(String, String)> = reg::open(
            HKEY_LOCAL_MACHINE,
            &format!(r"{key}\Ndi\Params\*SpeedDuplex\enum"),
            false,
        )
        .map(|k| {
            reg::values(&k)
                .into_iter()
                .map(|(n, v)| (n, v.text()))
                .collect()
        })
        .unwrap_or_default();
        let most = offered
            .iter()
            .filter_map(|(_, t)| offered_speed(t))
            .max()
            .unwrap_or(0);
        let set = reg::text_at(HKEY_LOCAL_MACHINE, &key, "*SpeedDuplex");
        let forced = set
            .as_deref()
            .filter(|s| *s != "0")
            .and_then(|s| offered.iter().find(|(n, _)| n == s))
            .map(|(_, t)| t.clone());
        let words = |bps: u64| {
            if bps >= 1_000_000_000 {
                format!("{} Gbps", bps as f64 / 1e9)
            } else {
                format!("{} Mbps", bps / 1_000_000)
            }
        };
        let key_name = format!("ethernet-{}", out.len());
        let title = format!("{name}: link");
        out.push(if speed <= 100_000_000 && most >= 1_000_000_000 {
            match forced {
                Some(t) => Check::new(
                    key_name,
                    Area::Network,
                    title,
                    Verdict::Change,
                    format!("{}; set by hand to {t}", words(speed)),
                    "The adapter is held to this speed by its own setting.",
                )
                .fix(Fix::Hand(
                    "Device Manager > the adapter > Advanced > Speed & Duplex: Auto Negotiation"
                        .into(),
                )),
                None => Check::new(
                    key_name,
                    Area::Network,
                    title,
                    Verdict::Change,
                    format!("{} on a {} adapter", words(speed), words(most)),
                    "A gigabit link needs all eight wires of the cable: a damaged cable or plug, \
an old four-wire cable or an old switch port holds it to 100 Mbps.",
                )
                .fix(Fix::Hand(
                    "Try another cable, or another port on the router or switch.".into(),
                )),
            }
        } else {
            Check::new(
                key_name,
                Area::Network,
                title,
                Verdict::Good,
                if most > speed {
                    format!("{} (the adapter does {})", words(speed), words(most))
                } else {
                    words(speed)
                },
                "",
            )
        });
    }
    unsafe { FreeMibTable(table.cast()) };
    out
}

fn mouse() -> Option<Check> {
    let on = reg::text_at(HKEY_CURRENT_USER, r"Control Panel\Mouse", "MouseSpeed")?.trim() != "0";
    Some(
        Check::new(
            "pointer-precision",
            Area::Input,
            "Enhance pointer precision",
            Verdict::Info,
            if on { "On" } else { "Off" },
            "With it on, the pointer goes farther when the mouse moves fast: handy on the \
desktop, but aim in games that use the pointer changes with speed, so many players turn it \
off.",
        )
        .fix(Fix::open("Mouse settings", "ms-settings:mousetouchpad")),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hardware_errors_count_when_they_are_the_machines_own() {
        use crate::crashes::{Crash, CrashKind, Fault, Hardware, Part};
        const DAY: i64 = 86_400 * 10_000_000;
        let now = 400 * DAY;
        let line = |program: &str, days_ago: i64, burst: u32, hardware: Hardware| Crash {
            at: now - days_ago * DAY,
            kind: CrashKind::Hardware,
            program: program.into(),
            hardware: Some(hardware),
            burst,
            ..Crash::default()
        };
        let disk = |fault, own, corrected| Hardware {
            part: Part::Disk,
            fault,
            own,
            corrected,
        };
        let whea = |part, fault, corrected| Hardware {
            part,
            fault,
            own: Some(true),
            corrected,
        };
        let checks = |crashes: &[Crash]| {
            let c = hardware_trouble(crashes, now);
            assert_eq!(
                (c[0].key.as_str(), c[1].key.as_str()),
                ("hardware-errors", "disk-errors")
            );
            (c[0].clone(), c[1].clone())
        };

        // Nothing at all.
        let (machine, drives) = checks(&[]);
        assert_eq!(
            (machine.verdict, drives.verdict),
            (Verdict::Good, Verdict::Good)
        );
        assert_eq!(machine.now, "None in the last 30 days");
        assert_eq!(
            drives.now,
            "None on this PC's own drives in the last 30 days"
        );
        assert_eq!(drives.why, "");

        // A mounted image taken away, by the hundred, and an own drive's
        // reset from two months ago: nothing against the machine.
        let (_, drives) = checks(&[
            line(
                "Disk 5 (not attached now)",
                3,
                375,
                disk(Fault::Paging, None, true),
            ),
            line(
                "Stick (disk 2)",
                4,
                0,
                disk(Fault::BadBlock, Some(false), false),
            ),
            line(
                "Fast SSD 2TB (disk 1)",
                60,
                2,
                disk(Fault::Reset, Some(true), true),
            ),
        ]);
        assert_eq!(drives.verdict, Verdict::Good);
        assert!(
            drives.why.starts_with("376 on removable or virtual disks"),
            "{}",
            drives.why
        );

        // Resets of an own drive: worth a look.
        let (_, drives) = checks(&[
            line(
                "Fast SSD 2TB (disk 1)",
                2,
                2,
                disk(Fault::Reset, Some(true), true),
            ),
            line(
                "Fast SSD 2TB (disk 1)",
                9,
                0,
                disk(Fault::Reset, Some(true), true),
            ),
            line(
                "Fast SSD 2TB (disk 1)",
                9,
                0,
                disk(Fault::Retried, Some(true), true),
            ),
        ]);
        assert_eq!(drives.verdict, Verdict::Consider);
        assert!(
            drives.now.starts_with(
                "Fast SSD 2TB (disk 1): drive reset ×3, operation done again in the last 30 \
                 days, the last at "
            ),
            "{}",
            drives.now
        );

        // A bad block on one: first of all.
        let (_, drives) = checks(&[
            line(
                "Fast SSD 2TB (disk 1)",
                2,
                0,
                disk(Fault::Reset, Some(true), true),
            ),
            line(
                "Old Disk (disk 0)",
                1,
                4,
                disk(Fault::BadBlock, Some(true), false),
            ),
        ]);
        assert_eq!(drives.verdict, Verdict::Change);
        assert!(
            drives.now.starts_with(
                "Fast SSD 2TB (disk 1): drive reset; Old Disk (disk 0): bad block ×4 in"
            ),
            "{}",
            drives.now
        );
        assert!(drives.fix.is_some());

        // The machine's own reports: corrected ones are worth a look, one
        // it could not correct comes first.
        let link = line(
            "PCI Express link to Graphics Card",
            1,
            40,
            whea(Part::PciExpress, Fault::Link, true),
        );
        let (machine, drives) = checks(std::slice::from_ref(&link));
        assert_eq!(
            (machine.verdict, drives.verdict),
            (Verdict::Consider, Verdict::Good)
        );
        assert!(
            machine.now.starts_with(
                "PCI Express link to Graphics Card: PCI Express link error, corrected ×40 in"
            ),
            "{}",
            machine.now
        );
        let (machine, _) = checks(&[
            link,
            line(
                "Processor",
                5,
                0,
                whea(Part::Processor, Fault::MachineCheck, false),
            ),
        ]);
        assert_eq!(machine.verdict, Verdict::Change);
        assert!(
            machine
                .now
                .contains("; Processor: machine check, not corrected in"),
            "{}",
            machine.now
        );
        assert!(matches!(machine.fix, Some(Fix::Firmware(_))));
    }

    #[test]
    fn finds_programs_drawing_on_the_processors_gpu() {
        use crate::frames::{FrameStats, PresentApi, ProcessFrames};
        use crate::gpu::GpuBrief;
        use std::collections::HashMap;
        let frames = |pid, name: &str, fps| ProcessFrames {
            pid,
            name: name.into(),
            api: PresentApi::Dxgi,
            fps,
            avg_ms: 1000.0 / fps,
            p99_ms: 0.0,
            low_fps: 0.0,
            max_ms: 0.0,
            stutters: 0,
            frame_times: std::sync::Arc::from(Vec::new()),
            window: None,
        };
        let stats = FrameStats {
            processes: vec![
                frames(10, "game.exe", 60.0),
                frames(11, "browser.exe", 60.0),
                frames(12, "dwm.exe", 144.0),
                frames(13, "slow.exe", 5.0),
            ],
            ..Default::default()
        };
        let procs: HashMap<u32, (u32, String)> = [10, 11, 12, 13]
            .map(|pid| (pid, (1, format!("p{pid}.exe"))))
            .into();
        let gpus = vec![
            GpuBrief {
                name: "NVIDIA GeForce RTX 5080".into(),
                integrated: false,
            },
            GpuBrief {
                name: "AMD Radeon(TM) Graphics".into(),
                integrated: true,
            },
        ];
        // The game draws on the integrated GPU; the browser on the card,
        // decoding a little on the other; dwm and the slow one do not count.
        let usage: HashMap<u32, Vec<(usize, f32)>> = [
            (10, vec![(1, 40.0)]),
            (11, vec![(0, 12.0), (1, 2.0)]),
            (12, vec![(1, 30.0)]),
            (13, vec![(1, 30.0)]),
        ]
        .into();
        let check = on_integrated(&stats, &procs, &gpus, &usage).unwrap();
        assert_eq!(check.verdict, Verdict::Consider);
        assert!(check.now.contains("p10.exe draws on AMD"), "{}", check.now);
        assert!(!check.now.contains("p11.exe"), "{}", check.now);
        assert!(!check.now.contains("p12.exe") && !check.now.contains("p13.exe"));

        let on_card: HashMap<u32, Vec<(usize, f32)>> = [(10, vec![(0, 40.0)])].into();
        let check = on_integrated(&stats, &procs, &gpus, &on_card).unwrap();
        assert_eq!(check.verdict, Verdict::Good);
        // One GPU kind only: nothing to tell.
        assert!(on_integrated(&stats, &procs, &gpus[..1], &usage).is_none());
    }

    #[test]
    fn reads_offered_speeds() {
        assert_eq!(offered_speed("1.0 Gbps Full Duplex"), Some(1_000_000_000));
        assert_eq!(offered_speed("2.5Gbps Full Duplex"), Some(2_500_000_000));
        assert_eq!(offered_speed("100 Mbps Half Duplex"), Some(100_000_000));
        assert_eq!(offered_speed("10 Gbps Full Duplex"), Some(10_000_000_000));
        assert_eq!(offered_speed("1 Gb Full"), Some(1_000_000_000));
        assert_eq!(offered_speed("Auto Negotiation"), None);
    }

    #[test]
    #[ignore = "reads this machine's settings; run by hand"]
    fn checks_this_machine() {
        let c = crate::checkup::read();
        for x in &c.checks {
            println!(
                "{:?} {:?} {} = {} | {:?}",
                x.verdict, x.area, x.title, x.now, x.fix
            );
        }
        println!("{} checks in {:?}", c.checks.len(), c.took);
    }
}
