// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! Hardware error records in Windows' System log, as lines for the Crashes
//! list: what the processor, memory and PCI Express links report through
//! WHEA, what the disk driver and the storage adapters log (a bad block, an
//! operation that failed or was done again, a drive that was reset), and a
//! file system found corrupt.
//!
//! For a disk or a volume it is said what it is now: one of the machine's
//! own drives, a USB one, a virtual one, or one that is not attached any
//! more. A mounted image that is pulled away logs the same events as a
//! drive that is dying, by the hundred; only the second is worth a
//! warning.

use std::collections::HashMap;

use crate::crashes::{Crash, CrashKind, Fault, Hardware, Part};
use crate::devices::PciPlace;
use crate::evtlog::Event;

/// The System log's hardware error events, to put inside a query's
/// `*[System[...]]`. WHEA's informational events (it logs one at every
/// start) are left out by their level.
pub(crate) const SELECT: &str = "\
    (Provider[@Name='Microsoft-Windows-WHEA-Logger'] and (Level=1 or Level=2 or Level=3)) or \
    (Provider[@Name='disk'] and \
    (EventID=7 or EventID=11 or EventID=51 or EventID=153 or EventID=154)) or \
    (Provider[@Name='Ntfs'] and EventID=55) or \
    (EventID=129 and (Provider[@Name='stornvme'] or Provider[@Name='storahci'] or \
    Provider[@Name='nvme'] or Provider[@Name='secnvme'] or Provider[@Name='iaStorAC'] or \
    Provider[@Name='iaStorAVC'] or Provider[@Name='iaStorVD'] or Provider[@Name='amdsata'] or \
    Provider[@Name='storvsc']))";

/// The storage drivers whose event 129 is "reset to device".
const ADAPTERS: [&str; 9] = [
    "stornvme",
    "storahci",
    "nvme",
    "secnvme",
    "iaStorAC",
    "iaStorAVC",
    "iaStorVD",
    "amdsata",
    "storvsc",
];

/// What is asked of the machine as it is now, to say what an event was
/// about.
pub(crate) trait Machine {
    /// When Windows started, as a FILETIME: the kernel's names for disks
    /// and volumes are given out anew from then.
    fn started(&self) -> i64;
    /// The kernel's name for the disk of this number, if one is attached:
    /// "\Device\Harddisk1\DR1".
    fn disk_device(&mut self, number: u32) -> Option<String>;
    /// The model and the bus of the disk of this number, if one is
    /// attached; either empty when its driver does not say.
    fn disk_kind(&mut self, number: u32) -> Option<(String, &'static str)>;
    /// The disks behind a storage adapter ("\Device\RaidPort3").
    fn behind(&mut self, adapter: &str) -> Vec<u32>;
    /// The volume a drive letter ("C:") names: its name in the kernel and
    /// the disk it is on.
    fn volume(&mut self, letter: &str) -> Option<(String, Option<u32>)>;
    /// The PCI device at a place on its bus, and what is behind it.
    fn pci_at(&mut self, bus: u32, device: u32, function: u32) -> Option<PciPlace>;
}

/// The machine as it is now, each thing asked once: a log holds hundreds
/// of events about the same few.
pub(crate) struct Now {
    started: i64,
    devices: HashMap<u32, Option<String>>,
    kinds: HashMap<u32, Option<(String, &'static str)>>,
    behind: HashMap<String, Vec<u32>>,
    volumes: HashMap<String, Option<(String, Option<u32>)>>,
    pci: HashMap<(u32, u32, u32), Option<PciPlace>>,
}

impl Now {
    pub(crate) fn new() -> Self {
        let up = (crate::sysinfo::uptime().as_nanos() / 100) as i64;
        Self {
            started: crate::sysinfo::now_filetime() - up,
            devices: HashMap::new(),
            kinds: HashMap::new(),
            behind: HashMap::new(),
            volumes: HashMap::new(),
            pci: HashMap::new(),
        }
    }
}

impl Machine for Now {
    fn started(&self) -> i64 {
        self.started
    }

    fn disk_device(&mut self, number: u32) -> Option<String> {
        self.devices
            .entry(number)
            .or_insert_with(|| crate::disk::device_of(number))
            .clone()
    }

    fn disk_kind(&mut self, number: u32) -> Option<(String, &'static str)> {
        self.kinds
            .entry(number)
            .or_insert_with(|| crate::disk::kind_of(number))
            .clone()
    }

    fn behind(&mut self, adapter: &str) -> Vec<u32> {
        self.behind
            .entry(adapter.to_string())
            .or_insert_with(|| crate::disk::behind(adapter))
            .clone()
    }

    fn volume(&mut self, letter: &str) -> Option<(String, Option<u32>)> {
        self.volumes
            .entry(letter.to_string())
            .or_insert_with(|| crate::disk::volume_now(letter))
            .clone()
    }

    fn pci_at(&mut self, bus: u32, device: u32, function: u32) -> Option<PciPlace> {
        self.pci
            .entry((bus, device, function))
            .or_insert_with(|| crate::devices::pci_at(bus, device, function))
            .clone()
    }
}

/// Added to an event from before Windows last started that was matched to
/// what has its number or its letter now.
const BEFORE: &str = " (Logged before Windows last started. Numbers and letters are given out \
                      anew at each start, mostly the same way.)";

/// Whether a disk on this bus is part of the machine. A bus the driver
/// does not name is left open: many virtual disks do not say.
fn own(bus: &str) -> Option<bool> {
    match bus {
        "" => None,
        "USB" | "Virtual" | "iSCSI" | "SD" | "MMC" | "1394" | "Fibre Channel" => Some(false),
        _ => Some(true),
    }
}

/// A disk or a volume as it is said: what to call it, a sentence or two
/// about it, and whether it is the machine's own.
struct Named {
    name: String,
    about: String,
    own: Option<bool>,
}

/// The disk that has this number now.
fn disk(number: u32, machine: &mut dyn Machine) -> Named {
    let Some((model, bus)) = machine.disk_kind(number) else {
        return gone(number);
    };
    let own = own(bus);
    let what = match (bus, own) {
        ("Virtual", _) => {
            " It is a virtual disk (a mounted image or VHD), not a drive of this PC.".to_string()
        }
        ("USB", _) => " It is a USB disk, not a drive built into this PC: a cable or a port \
                       that loses contact logs this too."
            .to_string(),
        ("", _) => String::new(),
        (_, Some(false)) => format!(" It is not a drive built into this PC ({bus})."),
        _ => format!(" It is one of this PC's own drives ({bus})."),
    };
    if model.is_empty() {
        return Named {
            name: format!("Disk {number}"),
            about: format!("Disk {number} is attached now.{what}"),
            own,
        };
    }
    Named {
        name: format!("{model} (disk {number})"),
        about: format!("Disk {number} is {model} now.{what}"),
        own,
    }
}

/// A disk whose number has gone back to Windows.
fn gone(number: u32) -> Named {
    Named {
        name: format!("Disk {number} (not attached now)"),
        about: format!(
            "The disk that had the number {number} then is not attached now: it was a removable \
             or virtual disk, or a drive that has been taken out since."
        ),
        own: None,
    }
}

/// The n of "\Device\Harddisk5\DR79".
fn disk_number(device: &str) -> Option<u32> {
    let rest = &device[device.find("Harddisk")? + "Harddisk".len()..];
    let digits = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    rest[..digits].parse().ok()
}

/// The line for one event of [`SELECT`]; None for any other.
pub(crate) fn crash(e: &Event, machine: &mut dyn Machine) -> Option<Crash> {
    // An event without a level is taken by its id: these are the errors.
    let failed = match e.level {
        1 | 2 => true,
        0 => matches!(e.id, 1 | 7 | 11 | 18 | 20 | 46 | 55 | 154),
        _ => false,
    };
    let first = e.data.first().map(|(_, v)| v.trim()).unwrap_or("");
    let before = if e.at < machine.started() { BEFORE } else { "" };
    let (program, module, detail, hardware) = match (e.provider.as_str(), e.id) {
        ("Microsoft-Windows-WHEA-Logger", id) => whea(e, id, failed, machine),
        ("disk", id @ (7 | 11 | 51 | 153 | 154)) => {
            let (fault, what) = match id {
                7 => (
                    Fault::BadBlock,
                    "A place on the disk could not be read (a bad block).",
                ),
                11 => (
                    Fault::Controller,
                    "Its driver found a controller error: the drive, its cable or its port.",
                ),
                51 => (
                    Fault::Paging,
                    "An error while memory pages were read from it or written to it; Windows \
                     tries such an operation again.",
                ),
                153 => (
                    Fault::Retried,
                    "An operation was done again after it failed or took too long.",
                ),
                _ => (Fault::Failed, "An operation failed with a hardware error."),
            };
            // The number alone does not say which disk: it goes to the
            // next one attached once its disk is gone. The whole name does.
            let named = match disk_number(first) {
                Some(n) => {
                    let same = machine
                        .disk_device(n)
                        .is_some_and(|now| now.eq_ignore_ascii_case(first));
                    if same {
                        let mut named = disk(n, machine);
                        named.about.push_str(before);
                        named
                    } else {
                        gone(n)
                    }
                }
                None => Named {
                    name: "A disk".to_string(),
                    about: String::new(),
                    own: None,
                },
            };
            (
                named.name,
                "disk".to_string(),
                format!("{what} {}", named.about).trim().to_string(),
                Hardware {
                    part: Part::Disk,
                    fault,
                    own: named.own,
                    corrected: !failed,
                },
            )
        }
        ("Ntfs", 55) => ntfs(e, before, machine),
        (adapter, 129) if ADAPTERS.contains(&adapter) => {
            let behind = machine.behind(first);
            let port = first.rsplit('\\').next().unwrap_or(first);
            let mut detail = format!(
                "Windows got no answer from the drive in time and reset it (event 129 of \
                 {adapter}); whatever was reading or writing there waited meanwhile, for \
                 seconds."
            );
            let (name, own) = match behind.as_slice() {
                [n] => {
                    let named = disk(*n, machine);
                    detail.push_str(&format!(" {}{before}", named.about));
                    (named.name, named.own)
                }
                [] => (format!("Storage adapter {port} ({adapter})"), None),
                several => {
                    let all: Vec<Named> = several.iter().map(|&n| disk(n, machine)).collect();
                    let names: Vec<&str> = all.iter().map(|d| d.name.as_str()).collect();
                    detail.push_str(&format!(
                        " Behind that adapter now: {}.{before}",
                        names.join(", ")
                    ));
                    let own = all.iter().filter_map(|d| d.own).reduce(|a, b| a || b);
                    (format!("Storage adapter {port} ({adapter})"), own)
                }
            };
            (
                name,
                adapter.to_string(),
                detail,
                Hardware {
                    part: Part::Disk,
                    fault: Fault::Reset,
                    own,
                    corrected: true,
                },
            )
        }
        _ => return None,
    };
    Some(Crash {
        at: e.at,
        kind: CrashKind::Hardware,
        program,
        module: Some(module),
        code: Some(e.id),
        detail: Some(detail),
        hardware: Some(hardware),
        ..Crash::default()
    })
}

/// A volume whose file system was found corrupt.
fn ntfs(e: &Event, before: &str, machine: &mut dyn Machine) -> (String, String, String, Hardware) {
    let letter = e.get("DriveName").unwrap_or("").trim();
    let device = e.get("DeviceName").unwrap_or("").trim();
    let lettered =
        letter.len() == 2 && letter.ends_with(':') && letter.as_bytes()[0].is_ascii_alphabetic();
    let mut name = if lettered {
        format!("Volume {letter}")
    } else {
        match device.rsplit('\\').next().filter(|d| !d.is_empty()) {
            Some(device) => format!("Volume {device}"),
            None => "A volume".to_string(),
        }
    };
    // What was found, without the file numbers that follow it.
    let found = e
        .get("Description")
        .and_then(|d| d.split(".  ").next())
        .map(|d| d.trim().trim_end_matches('.'))
        .filter(|d| !d.is_empty());
    let mut detail = match found {
        Some(found) => format!("Its file system was found corrupt: {found}."),
        None => "Its file system was found corrupt.".to_string(),
    };
    if let Some(outcome) = e.get("Outcome").map(str::trim).filter(|o| !o.is_empty()) {
        detail.push_str(&format!(" What Windows did: {outcome}."));
    }
    // The letter names the volume of then when its name in the kernel is
    // the same. From before the last start the names cannot be compared
    // (they are given out anew); the letter is what stays.
    let now = lettered.then(|| machine.volume(letter)).flatten();
    let there = now.filter(|(named, _)| named.eq_ignore_ascii_case(device) || !before.is_empty());
    let own = match there {
        Some((_, Some(n))) => {
            let on = disk(n, machine);
            detail.push_str(&format!(" It is on disk {n}. {}{before}", on.about));
            on.own
        }
        Some((_, None)) => None,
        None => {
            name.push_str(" (not attached now)");
            detail.push_str(
                " That volume is not attached now: it was on a removable or virtual disk, or on \
                 a drive taken out since.",
            );
            None
        }
    };
    (
        name,
        "Ntfs".to_string(),
        detail,
        Hardware {
            part: Part::FileSystem,
            fault: Fault::Corrupt,
            own,
            corrected: false,
        },
    )
}

/// A record of the Windows Hardware Error Architecture. The event's id
/// says what reported it: 17 a PCI Express port, 18 to 20 the processor's
/// machine check, 46 and 47 memory.
fn whea(
    e: &Event,
    id: u32,
    failed: bool,
    machine: &mut dyn Machine,
) -> (String, String, String, Hardware) {
    let part = match id {
        17 => Part::PciExpress,
        18..=20 => Part::Processor,
        46 | 47 => Part::Memory,
        _ => Part::Other,
    };
    let corrected = matches!(id, 17 | 19 | 47) || !failed;
    let outcome = if corrected {
        "and corrected it"
    } else {
        "it could not correct"
    };
    let (program, mut detail) = match part {
        Part::Processor => {
            let mut detail = format!("The processor reported an error {outcome} (a machine check");
            if let Some(bank) = e.num("MCABank") {
                detail.push_str(&format!(", bank {bank}"));
            }
            if let Some(apic) = e.num("ApicId") {
                detail.push_str(&format!(", on the processor with APIC id {apic}"));
            }
            detail.push_str(").");
            ("Processor".to_string(), detail)
        }
        Part::Memory => (
            "Memory".to_string(),
            format!("Memory reported an error {outcome}."),
        ),
        Part::PciExpress => pci_express(e, outcome, machine),
        _ => (
            "Hardware".to_string(),
            format!("The hardware reported an error {outcome}."),
        ),
    };
    detail.push_str(&format!(" Event {id} of WHEA-Logger."));
    (
        program,
        "WHEA-Logger".to_string(),
        detail,
        Hardware {
            part,
            fault: match part {
                Part::Processor => Fault::MachineCheck,
                Part::Memory => Fault::Memory,
                Part::PciExpress => Fault::Link,
                _ => Fault::Other,
            },
            own: Some(true),
            corrected,
        },
    )
}

/// An error on a PCI Express link: the port that reported it, and the card
/// or drive at the other end as far as the devices now say.
fn pci_express(e: &Event, outcome: &str, machine: &mut dyn Machine) -> (String, String) {
    let place = |bus: &str, device: &str, function: &str| {
        Some((
            e.num(bus)? as u32,
            e.num(device)? as u32,
            e.num(function)? as u32,
        ))
    };
    let at = place("Bus", "Device", "Function");
    let port = at.and_then(|(b, d, f)| machine.pci_at(b, d, f));
    // The device the error came from, when the port could tell.
    let source = place("SecondaryBus", "SecondaryDevice", "SecondaryFunction")
        .filter(|&p| p != (0, 0, 0) && Some(p) != at)
        .and_then(|(b, d, f)| machine.pci_at(b, d, f))
        .map(|p| p.name);
    // "PCI\VEN_1022&DEV_1483&SUBSYS_…": the port as the event names it.
    let ids = e
        .get("PrimaryDeviceName")
        .map(str::trim)
        .filter(|p| !p.is_empty());
    let mut detail = format!("A PCI Express link reported an error {outcome}");
    match (&port, ids) {
        (Some(port), _) => detail.push_str(&format!(". It was reported by {}", port.name)),
        (None, Some(ids)) => detail.push_str(&format!(". It was reported by the port {ids}")),
        (None, None) => {}
    }
    if let Some((bus, device, function)) = at {
        detail.push_str(&format!(
            " (bus {bus}, device {device}, function {function})"
        ));
    }
    detail.push('.');
    // Ports share a name ("PCI Express Root Port"): its place tells one
    // from another.
    let place = at
        .map(|(bus, device, function)| format!(" at {bus}:{device}:{function}"))
        .unwrap_or_default();
    let behind = port.as_ref().map(|p| p.behind.as_slice()).unwrap_or(&[]);
    if !behind.is_empty() && source.is_none() {
        const SHOWN: usize = 6;
        let mut names = behind
            .iter()
            .take(SHOWN)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        if behind.len() > SHOWN {
            names.push_str(&format!(" and {} more", behind.len() - SHOWN));
        }
        if port.as_ref().is_some_and(|p| p.switch) {
            detail.push_str(&format!(
                " Behind that port now, through a switch: {names}."
            ));
        } else {
            detail.push_str(&format!(" At the other end of its link now: {names}."));
        }
    }
    // One card is a function or two (a graphics card and its sound); more
    // than that behind a port is not one thing to name.
    let one_card = port
        .as_ref()
        .filter(|p| !p.switch && (1..=2).contains(&p.behind.len()));
    let program = if let Some(source) = &source {
        detail.push_str(&format!(" It came from {source}."));
        format!("PCI Express link to {source}")
    } else if let Some(port) = one_card {
        format!("PCI Express link to {}", port.behind[0])
    } else if let Some(port) = &port {
        format!("{}{place}", port.name)
    } else if let Some(ids) = ids {
        let mut parts = ids.split('&');
        match (parts.next(), parts.next()) {
            (Some(vendor), Some(device)) => format!("PCI Express port {vendor}&{device}{place}"),
            _ => format!("PCI Express port {ids}{place}"),
        }
    } else {
        format!("PCI Express port{place}")
    };
    (program, detail)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::evtlog::parse;

    const STARTED: &str = "2026-12-01T00:00:00Z";
    /// After the start.
    const AT: &str = "2026-12-14T18:23:13.7923048Z";
    /// Before it.
    const EARLIER: &str = "2026-11-09T10:00:00Z";

    /// Disk 1 is an NVMe drive behind RaidPort3 with C: on it, disk 2 a
    /// USB stick, disk 5 an image mounted a moment ago, disk 6 another
    /// with K: on it; the graphics card is behind the port at 0:1:1, and a
    /// switch with two devices below it behind the one at 0:2:1.
    struct Fake;

    impl Machine for Fake {
        fn started(&self) -> i64 {
            crate::boot::filetime_of_iso(STARTED).unwrap()
        }

        fn disk_device(&mut self, number: u32) -> Option<String> {
            Some(
                match number {
                    1 => r"\Device\Harddisk1\DR1",
                    2 => r"\Device\Harddisk2\DR4",
                    5 => r"\Device\Harddisk5\DR93",
                    6 => r"\Device\Harddisk6\DR94",
                    _ => return None,
                }
                .to_string(),
            )
        }

        fn disk_kind(&mut self, number: u32) -> Option<(String, &'static str)> {
            match number {
                1 => Some(("Fast SSD 2TB".into(), "NVMe")),
                2 => Some(("Stick".into(), "USB")),
                5 | 6 => Some(("Msft Virtual Disk".into(), "Virtual")),
                _ => None,
            }
        }

        fn behind(&mut self, adapter: &str) -> Vec<u32> {
            if adapter == r"\Device\RaidPort3" {
                vec![1]
            } else {
                Vec::new()
            }
        }

        fn volume(&mut self, letter: &str) -> Option<(String, Option<u32>)> {
            match letter {
                "C:" => Some((r"\Device\HarddiskVolume3".into(), Some(1))),
                "K:" => Some((r"\Device\HarddiskVolume230".into(), Some(6))),
                _ => None,
            }
        }

        fn pci_at(&mut self, bus: u32, device: u32, function: u32) -> Option<PciPlace> {
            match (bus, device, function) {
                (0, 1, 1) => Some(PciPlace {
                    name: "PCI Express Root Port".into(),
                    behind: vec!["Graphics Card 5080".into(), "Its Audio".into()],
                    switch: false,
                }),
                (0, 2, 1) => Some(PciPlace {
                    name: "PCI Express Root Port".into(),
                    behind: vec!["USB Controller".into(), "Network Card".into()],
                    switch: true,
                }),
                (4, 0, 0) => Some(PciPlace {
                    name: "Network Card".into(),
                    ..PciPlace::default()
                }),
                _ => None,
            }
        }
    }

    fn event_at(provider: &str, id: u32, level: u8, at: &str, data: &str) -> Event {
        parse(&format!(
            "<Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'><System>\
             <Provider Name='{provider}'/><EventID Qualifiers='32772'>{id}</EventID>\
             <Version>0</Version><Level>{level}</Level><Task>0</Task>\
             <TimeCreated SystemTime='{at}'/><Channel>System</Channel>\
             <Computer>PC</Computer></System><EventData>{data}</EventData></Event>"
        ))
        .expect("an event")
    }

    fn event(provider: &str, id: u32, level: u8, data: &str) -> Event {
        event_at(provider, id, level, AT, data)
    }

    #[test]
    fn the_level_of_an_event_is_read() {
        assert_eq!(event("disk", 51, 3, "").level, 3);
        let none = parse(
            "<Event><System><Provider Name='disk'/><EventID>7</EventID>\
             <TimeCreated SystemTime='2026-12-14T18:23:13Z'/></System></Event>",
        )
        .unwrap();
        assert_eq!(none.level, 0);
        // Without a level a bad block is still an error.
        let c = crash(&none, &mut Fake).unwrap();
        assert!(!c.hardware.unwrap().corrected);
    }

    #[test]
    fn a_disk_that_is_gone_is_told_from_one_of_the_machines_own() {
        // As logged by the hundred when a mounted image is taken away:
        // nothing has the number now.
        let gone = crash(
            &event("disk", 51, 3, r"<Data>\Device\Harddisk7\DR79</Data>"),
            &mut Fake,
        )
        .unwrap();
        assert_eq!(gone.kind, CrashKind::Hardware);
        assert_eq!(gone.program, "Disk 7 (not attached now)");
        assert_eq!(
            (gone.module.as_deref(), gone.code),
            (Some("disk"), Some(51))
        );
        let h = gone.hardware.unwrap();
        assert_eq!((h.part, h.own, h.corrected), (Part::Disk, None, true));
        assert_eq!(crate::crashes::cause(&gone).unwrap(), "Error while paging");
        assert!(!gone.serious());
        assert!(
            gone.detail
                .unwrap()
                .contains("The disk that had the number 7 then is not attached now")
        );

        // Another image has the number now: it is still not that disk.
        let reused = crash(
            &event("disk", 51, 3, r"<Data>\Device\Harddisk5\DR79</Data>"),
            &mut Fake,
        )
        .unwrap();
        assert_eq!(reused.program, "Disk 5 (not attached now)");
        assert_eq!(reused.hardware.unwrap().own, None);

        // A bad block on the system's own drive is another matter.
        let own = crash(
            &event("disk", 7, 2, r"<Data>\Device\Harddisk1\DR1</Data>"),
            &mut Fake,
        )
        .unwrap();
        assert_eq!(own.program, "Fast SSD 2TB (disk 1)");
        let h = own.hardware.unwrap();
        assert_eq!((h.own, h.corrected), (Some(true), false));
        assert_eq!(h.cause(), "Bad block");
        assert!(own.serious());
        assert_eq!(
            own.detail.as_deref(),
            Some(
                "A place on the disk could not be read (a bad block). Disk 1 is Fast SSD 2TB \
                 now. It is one of this PC's own drives (NVMe)."
            )
        );

        // The same on a USB stick is not the machine's.
        let usb = crash(
            &event("disk", 7, 2, r"<Data>\Device\Harddisk2\DR4</Data>"),
            &mut Fake,
        )
        .unwrap();
        assert_eq!(usb.hardware.unwrap().own, Some(false));
        assert!(!usb.serious());

        // One still attached, logged before the last start, says so.
        let earlier = crash(
            &event_at(
                "disk",
                153,
                3,
                EARLIER,
                r"<Data>\Device\Harddisk1\DR1</Data>",
            ),
            &mut Fake,
        )
        .unwrap();
        assert_eq!(earlier.program, "Fast SSD 2TB (disk 1)");
        assert!(earlier.detail.unwrap().ends_with(BEFORE));
    }

    fn corrupt(letter: &str, volume: u32) -> String {
        format!(
            "<Data Name='DriveName'>{letter}</Data>\
             <Data Name='DeviceName'>\\Device\\HarddiskVolume{volume}</Data>\
             <Data Name='Description'>A corruption was found in a file system index \
             structure.  The file reference number is 0x5000000000005.  The name of the \
             file is \"&lt;unable to determine file name&gt;\".\n</Data>\
             <Data Name='Outcome'>Read Only Volume</Data>"
        )
    }

    #[test]
    fn a_corrupt_file_system_says_where_its_volume_is() {
        // A volume that was on a disk no longer attached.
        let gone = crash(&event("Ntfs", 55, 2, &corrupt("J:", 224)), &mut Fake).unwrap();
        assert_eq!(gone.program, "Volume J: (not attached now)");
        assert_eq!(gone.hardware.unwrap().own, None);
        assert_eq!(
            gone.detail.as_deref(),
            Some(
                "Its file system was found corrupt: A corruption was found in a file system \
                 index structure. What Windows did: Read Only Volume. That volume is not \
                 attached now: it was on a removable or virtual disk, or on a drive taken out \
                 since."
            )
        );
        // One on a mounted image.
        let image = crash(&event("Ntfs", 55, 2, &corrupt("K:", 230)), &mut Fake).unwrap();
        assert_eq!(image.program, "Volume K:");
        assert_eq!(image.hardware.unwrap().own, Some(false));
        assert!(
            image
                .detail
                .unwrap()
                .contains("It is on disk 6. Disk 6 is Msft Virtual Disk now. It is a virtual disk")
        );
        // The letter names another volume now: the one of then is gone.
        let other = crash(&event("Ntfs", 55, 2, &corrupt("K:", 224)), &mut Fake).unwrap();
        assert_eq!(other.program, "Volume K: (not attached now)");
        // The system's own volume.
        let own = crash(&event("Ntfs", 55, 2, &corrupt("C:", 3)), &mut Fake).unwrap();
        assert!(own.serious());
        assert_eq!(own.hardware.unwrap().part, Part::FileSystem);
        assert_eq!(own.hardware.unwrap().cause(), "File system corrupt");
        // From before the last start the kernel's names do not compare:
        // the letter is what stays.
        let earlier = crash(
            &event_at("Ntfs", 55, 2, EARLIER, &corrupt("C:", 5)),
            &mut Fake,
        )
        .unwrap();
        assert_eq!(earlier.program, "Volume C:");
        assert!(earlier.serious());
        assert!(earlier.detail.unwrap().ends_with(BEFORE));
        // A volume without a letter goes by its device.
        let unnamed = crash(&event("Ntfs", 55, 2, &corrupt("??", 9)), &mut Fake).unwrap();
        assert_eq!(unnamed.program, "Volume HarddiskVolume9 (not attached now)");
    }

    #[test]
    fn a_reset_names_the_drive_behind_the_adapter() {
        let reset = crash(
            &event("stornvme", 129, 3, r"<Data>\Device\RaidPort3</Data>"),
            &mut Fake,
        )
        .unwrap();
        assert_eq!(reset.program, "Fast SSD 2TB (disk 1)");
        assert_eq!(
            (reset.module.as_deref(), reset.code),
            (Some("stornvme"), Some(129))
        );
        let h = reset.hardware.unwrap();
        assert_eq!((h.part, h.own, h.corrected), (Part::Disk, Some(true), true));
        assert_eq!(h.cause(), "Drive reset");
        // Recovered: a warning, not a loss.
        assert!(!reset.serious());
        // An adapter nothing is behind now.
        let empty = crash(
            &event("storahci", 129, 3, r"<Data>\Device\RaidPort9</Data>"),
            &mut Fake,
        )
        .unwrap();
        assert_eq!(empty.program, "Storage adapter RaidPort9 (storahci)");
        assert_eq!(empty.hardware.unwrap().own, None);
        // Event 129 of anything else is not a reset.
        assert!(
            crash(
                &event("Microsoft-Windows-Time-Service", 129, 3, ""),
                &mut Fake
            )
            .is_none()
        );
    }

    #[test]
    fn whea_records_are_told_by_what_reported_them() {
        let corrected = crash(
            &event(
                "Microsoft-Windows-WHEA-Logger",
                19,
                3,
                "<Data Name='ErrorSource'>1</Data><Data Name='ApicId'>4</Data>\
                 <Data Name='MCABank'>0x5</Data>",
            ),
            &mut Fake,
        )
        .unwrap();
        assert_eq!(corrected.program, "Processor");
        let h = corrected.hardware.unwrap();
        assert_eq!(
            (h.part, h.own, h.corrected),
            (Part::Processor, Some(true), true)
        );
        assert_eq!(
            corrected.detail.as_deref(),
            Some(
                "The processor reported an error and corrected it (a machine check, bank 5, on \
                 the processor with APIC id 4). Event 19 of WHEA-Logger."
            )
        );
        assert_eq!(h.cause(), "Machine check, corrected");
        assert!(!corrected.serious());

        let fatal = crash(
            &event("Microsoft-Windows-WHEA-Logger", 18, 2, ""),
            &mut Fake,
        )
        .unwrap();
        assert!(fatal.serious());
        assert_eq!(
            fatal.hardware.unwrap().cause(),
            "Machine check, not corrected"
        );
        assert!(
            fatal
                .detail
                .unwrap()
                .contains("it could not correct (a machine check)")
        );

        let memory = crash(
            &event("Microsoft-Windows-WHEA-Logger", 47, 3, ""),
            &mut Fake,
        )
        .unwrap();
        assert_eq!(memory.program, "Memory");
        assert!(memory.hardware.unwrap().corrected);

        // One nothing is known of goes by its level.
        let unknown = crash(&event("Microsoft-Windows-WHEA-Logger", 1, 2, ""), &mut Fake).unwrap();
        assert_eq!(unknown.program, "Hardware");
        assert!(unknown.serious());
    }

    #[test]
    fn a_pci_express_error_names_what_is_at_the_other_end() {
        let link = |bus: u32, device: u32, function: u32, more: &str| {
            crash(
                &event(
                    "Microsoft-Windows-WHEA-Logger",
                    17,
                    3,
                    &format!(
                        "<Data Name='Bus'>0x{bus:x}</Data><Data Name='Device'>0x{device:x}</Data>\
                         <Data Name='Function'>0x{function:x}</Data>\
                         <Data Name='PrimaryDeviceName'>PCI\\VEN_1022&amp;DEV_1483&amp;SUBSYS_88081043</Data>\
                         {more}"
                    ),
                ),
                &mut Fake,
            )
            .unwrap()
        };
        // A card straight on the port.
        let card = link(0, 1, 1, "");
        assert_eq!(card.program, "PCI Express link to Graphics Card 5080");
        assert_eq!(card.hardware.unwrap().part, Part::PciExpress);
        assert!(!card.serious());
        assert_eq!(
            card.detail.as_deref(),
            Some(
                "A PCI Express link reported an error and corrected it. It was reported by PCI \
                 Express Root Port (bus 0, device 1, function 1). At the other end of its link \
                 now: Graphics Card 5080, Its Audio. Event 17 of WHEA-Logger."
            )
        );
        // A switch below the port: it cannot be told which.
        let switch = link(0, 2, 1, "");
        assert_eq!(switch.program, "PCI Express Root Port at 0:2:1");
        assert!(
            switch
                .detail
                .unwrap()
                .contains("Behind that port now, through a switch: USB Controller, Network Card.")
        );
        // The port named the device the error came from.
        let named = link(
            0,
            2,
            1,
            "<Data Name='SecondaryBus'>0x4</Data><Data Name='SecondaryDevice'>0x0</Data>\
             <Data Name='SecondaryFunction'>0x0</Data>",
        );
        assert_eq!(named.program, "PCI Express link to Network Card");
        assert!(named.detail.unwrap().contains("It came from Network Card."));
        // A port that is not there now goes by its ids.
        let unknown = link(9, 9, 0, "");
        assert_eq!(
            unknown.program,
            r"PCI Express port PCI\VEN_1022&DEV_1483 at 9:9:0"
        );
        assert!(
            unknown
                .detail
                .unwrap()
                .contains("(bus 9, device 9, function 0).")
        );
    }

    /// The machine the tests run on answers without failing: its first
    /// disk has a name in the kernel, the system's drive letter names a
    /// volume, and what is not there is not found.
    #[test]
    fn the_machine_here_is_described() {
        let mut now = Now::new();
        assert!(now.started() < crate::sysinfo::now_filetime());
        let first = (0..8).find(|&n| now.disk_device(n).is_some());
        let first = first.expect("a disk");
        let device = now.disk_device(first).unwrap();
        assert_eq!(disk_number(&device), Some(first), "{device}");
        let (model, bus) = now.disk_kind(first).expect("its kind");
        println!("disk {first}: {device}, {model:?} on {bus:?}");
        for port in 0..8 {
            let behind = now.behind(&format!(r"\Device\RaidPort{port}"));
            if !behind.is_empty() {
                println!("RaidPort{port}: disks {behind:?}");
            }
        }
        assert!(now.behind(r"\Device\NoSuchPort").is_empty());
        let system = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        let (volume, on) = now.volume(&system).expect("the system's volume");
        println!("{system} is {volume} on disk {on:?}");
        assert!(volume.starts_with(r"\Device\"), "{volume}");
        assert_eq!(now.volume("1:"), None);
        // The ports of the first bus with something behind them.
        for device in 0..32 {
            for function in 0..8 {
                if let Some(place) = now.pci_at(0, device, function)
                    && !place.behind.is_empty()
                {
                    println!(
                        "0:{device}:{function} {}: {:?}{}",
                        place.name,
                        place.behind,
                        if place.switch {
                            " (through a switch)"
                        } else {
                            ""
                        }
                    );
                }
            }
        }
        assert_eq!(now.pci_at(250, 31, 7), None);
    }
}
