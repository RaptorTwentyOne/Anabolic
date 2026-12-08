// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! Windows kernel dumps, read without a debugger: a blue screen's small
//! memory dump (Minidump), the larger kernel and complete dumps
//! (MEMORY.DMP), and the dumps Windows keeps of a problem it recovered from
//! (LiveKernelReports). The header has the stop code, its parameters and
//! the moment. A small dump also has the drivers that were loaded and the
//! stack of the thread that stopped, and the driver to blame is found from
//! those the way a debugger's first look finds it: the driver a parameter
//! of the stop points into, or the first one on the stack that is not
//! Windows' own.

use std::io::Read;
use std::path::Path;

/// A 64-bit dump's header; a small dump's own header follows it.
const HEADER: usize = 0x2000;
/// The small dump's header, as far as it is read.
const TRIAGE: usize = 0x50;
/// A driver in a small dump's list: where its name is, then the loader's
/// entry for it.
const DRIVER: usize = 144;
/// A small dump's drivers and stack come in its first part; never more
/// than this is read.
const MOST: usize = 16 << 20;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KernelDump {
    /// The stop code (bug check), or the live event's code.
    pub code: u32,
    pub params: [u64; 4],
    /// When it was written, as a FILETIME.
    pub at: i64,
    /// Windows' build number then.
    pub build: u32,
    pub kind: DumpKind,
    /// The drivers that were loaded, by base address; a small dump's.
    pub drivers: Vec<DumpDriver>,
    /// The drivers the stopped thread's stack went through, the most
    /// recent first.
    pub stack: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DumpKind {
    /// A small memory dump (a triage dump): the header, the drivers and the
    /// stopped thread.
    #[default]
    Small,
    /// The kernel's memory.
    Kernel,
    /// All of the memory.
    Complete,
    /// Only the header.
    Header,
}

impl DumpKind {
    pub fn label(self) -> &'static str {
        match self {
            DumpKind::Small => "small memory dump",
            DumpKind::Kernel => "kernel memory dump",
            DumpKind::Complete => "complete memory dump",
            DumpKind::Header => "header only",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DumpDriver {
    pub name: String,
    pub base: u64,
    pub size: u32,
    /// The time stamped in its file when it was built, as Unix seconds.
    /// Windows' own files have a hash of themselves there instead.
    pub stamp: u32,
}

/// The driver to blame for a stop, and how it was found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Blame {
    pub driver: DumpDriver,
    pub how: How,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum How {
    /// A parameter of the stop (1 to 4) is an address in its code.
    Parameter(u8),
    /// It was on the stack of the thread that stopped, the first driver
    /// there that is not Windows' own.
    Stack,
}

impl How {
    pub fn words(self) -> String {
        match self {
            How::Parameter(n) => format!("parameter {n} of the stop is an address in its code"),
            How::Stack => "it was on the stack of the thread that stopped, the first driver there \
                           that is not part of Windows"
                .into(),
        }
    }
}

/// The stop code, without the bit some codes carry when they come with
/// parameters (0x1000007E is 0x7E).
pub fn plain_code(code: u32) -> u32 {
    if code & 0xF000_0000 == 0x1000_0000 {
        code & 0x0FFF_FFFF
    } else {
        code
    }
}

/// Which parameter of a stop is the address of the code that failed.
fn code_parameter(code: u32) -> Option<usize> {
    Some(match plain_code(code) {
        // IRQL_NOT_LESS_OR_EQUAL, DRIVER_IRQL_NOT_LESS_OR_EQUAL,
        // DRIVER_CORRUPTED_EXPOOL: the address that touched the memory.
        0x0A | 0xD1 | 0xC5 => 4,
        // PAGE_FAULT_IN_NONPAGED_AREA, DRIVER_PAGE_FAULT_IN_FREED_SPECIAL_POOL.
        0x50 | 0xD5 => 3,
        // KMODE_EXCEPTION_NOT_HANDLED, SYSTEM_SERVICE_EXCEPTION,
        // SYSTEM_THREAD_EXCEPTION_NOT_HANDLED, KERNEL_MODE_EXCEPTION_NOT_HANDLED:
        // where the exception was.
        0x1E | 0x3B | 0x7E | 0x8E => 2,
        // The display: VIDEO_TDR_FAILURE, VIDEO_TDR_TIMEOUT_DETECTED,
        // VIDEO_ENGINE_TIMEOUT_DETECTED, VIDEO_TDR_APPLICATION_BLOCKED: an
        // address in the display driver.
        0x116 | 0x117 | 0x141 | 0x142 => 2,
        _ => return None,
    })
}

/// A stop no driver is to blame for: the hardware reported an error.
pub fn hardware(code: u32) -> bool {
    matches!(plain_code(code), 0x124 | 0x9C | 0x12B)
}

impl KernelDump {
    /// The driver an address is in.
    pub fn driver_at(&self, address: u64) -> Option<&DumpDriver> {
        let i = self.drivers.partition_point(|d| d.base <= address);
        let d = self.drivers.get(i.checked_sub(1)?)?;
        (address < d.base + u64::from(d.size)).then_some(d)
    }

    fn named(&self, name: &str) -> Option<&DumpDriver> {
        self.drivers
            .iter()
            .find(|d| d.name.eq_ignore_ascii_case(name))
    }

    /// The driver to blame. `windows_own` says whether a driver (by its
    /// file name) is part of Windows: a driver of its own is blamed only
    /// when a parameter points into it and no other driver is on the stack.
    pub fn blame(&self, windows_own: &mut impl FnMut(&str) -> bool) -> Option<Blame> {
        if hardware(self.code) {
            return None;
        }
        let by_parameter = code_parameter(self.code).and_then(|n| {
            let d = self.driver_at(self.params[n - 1])?;
            Some(Blame {
                driver: d.clone(),
                how: How::Parameter(n as u8),
            })
        });
        if let Some(b) = &by_parameter
            && !windows_own(&b.driver.name)
        {
            return by_parameter;
        }
        let on_stack = self
            .stack
            .iter()
            .find(|name| !windows_own(name))
            .and_then(|name| self.named(name));
        match on_stack {
            Some(d) => Some(Blame {
                driver: d.clone(),
                how: How::Stack,
            }),
            None => by_parameter,
        }
    }
}

/// Reads a dump's header, and a small dump's drivers and stack.
pub fn read(path: &Path) -> Result<KernelDump, String> {
    let mut file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut bytes = Vec::with_capacity(HEADER + TRIAGE);
    (&mut file)
        .take((HEADER + TRIAGE) as u64)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    let need = small_part(&bytes).min(MOST);
    if need > bytes.len() {
        (&mut file)
            .take((need - bytes.len()) as u64)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
    }
    parse(&bytes)
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn u64_at(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

/// How far a small dump's drivers, names and stack reach.
fn small_part(b: &[u8]) -> usize {
    if kind(b) != Some(DumpKind::Small) {
        return 0;
    }
    let field = |i: usize| u32_at(b, HEADER + i * 4).unwrap_or(0) as usize;
    let (stack, stack_size) = (field(10), field(11));
    let (drivers, count) = (field(12), field(13));
    let (strings, strings_size) = (field(14), field(15));
    (stack + stack_size)
        .max(drivers + count * DRIVER)
        .max(strings + strings_size)
}

fn kind(b: &[u8]) -> Option<DumpKind> {
    Some(match u32_at(b, 0xF98)? {
        4 => DumpKind::Small,
        2 | 6 => DumpKind::Kernel,
        1 | 5 => DumpKind::Complete,
        _ => DumpKind::Header,
    })
}

/// A dump's first part, as far as `read` reads it.
pub fn parse(b: &[u8]) -> Result<KernelDump, String> {
    if b.get(0..4) != Some(b"PAGE") {
        return Err("not a Windows kernel dump".into());
    }
    if b.get(4..8) != Some(b"DU64") {
        return Err("a 32-bit kernel dump, which is not read".into());
    }
    let short = || "the dump is cut short".to_string();
    let mut dump = KernelDump {
        build: u32_at(b, 0x0C).ok_or_else(short)?,
        code: u32_at(b, 0x38).ok_or_else(short)?,
        kind: kind(b).ok_or_else(short)?,
        at: u64_at(b, 0xFA8).ok_or_else(short)? as i64,
        ..KernelDump::default()
    };
    for (i, p) in dump.params.iter_mut().enumerate() {
        *p = u64_at(b, 0x40 + i * 8).ok_or_else(short)?;
    }
    if dump.kind == DumpKind::Small {
        small(b, &mut dump);
    }
    Ok(dump)
}

/// A small dump's drivers and the drivers on its stack.
fn small(b: &[u8], dump: &mut KernelDump) {
    let field = |i: usize| u32_at(b, HEADER + i * 4).unwrap_or(0) as usize;
    let (drivers, count) = (field(12), field(13));
    // A string in the dump's pool: its length in characters, then UTF-16.
    let string = |at: usize| -> Option<String> {
        let len = u32_at(b, at)? as usize;
        let units: Vec<u16> = b
            .get(at + 4..at + 4 + len.min(260) * 2)?
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        Some(String::from_utf16_lossy(&units))
    };
    for i in 0..count.min(4096) {
        let at = drivers + i * DRIVER;
        let (Some(name_at), Some(base), Some(size), Some(stamp)) = (
            u32_at(b, at),
            u64_at(b, at + 8 + 48),
            u32_at(b, at + 8 + 64),
            u32_at(b, at + 8 + 128),
        ) else {
            break;
        };
        // Some dumps name a driver by its path (\SystemRoot\system32\…).
        let Some(name) = string(name_at as usize)
            .map(|n| n.rsplit('\\').next().unwrap_or_default().to_string())
            .filter(|n| !n.is_empty())
        else {
            continue;
        };
        if base != 0 {
            dump.drivers.push(DumpDriver {
                name,
                base,
                size,
                stamp,
            });
        }
    }
    dump.drivers.sort_by_key(|d| d.base);

    let (stack, size) = (field(10), field(11));
    let Some(words) = b.get(stack..stack + size) else {
        return;
    };
    for word in words.as_chunks::<8>().0 {
        if let Some(d) = dump.driver_at(u64::from_le_bytes(*word))
            && !dump.stack.iter().any(|n| n == &d.name)
        {
            let name = d.name.clone();
            dump.stack.push(name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small dump as Windows writes one, with these drivers (name, base,
    /// size, stamp) and these words on the stack.
    pub(crate) fn small_dump(
        code: u32,
        params: [u64; 4],
        drivers: &[(&str, u64, u32, u32)],
        stack: &[u64],
    ) -> Vec<u8> {
        let mut b = vec![0u8; 0x3000];
        b[0..8].copy_from_slice(b"PAGEDU64");
        b[0x0C..0x10].copy_from_slice(&26200u32.to_le_bytes());
        b[0x38..0x3C].copy_from_slice(&code.to_le_bytes());
        for (i, p) in params.iter().enumerate() {
            b[0x40 + i * 8..0x48 + i * 8].copy_from_slice(&p.to_le_bytes());
        }
        b[0xF98..0xF9C].copy_from_slice(&4u32.to_le_bytes());
        b[0xFA8..0xFB0].copy_from_slice(&134_401_458_637_346_590u64.to_le_bytes());
        let stack_at = b.len();
        for w in stack {
            b.extend_from_slice(&w.to_le_bytes());
        }
        let list_at = b.len();
        b.resize(list_at + drivers.len() * DRIVER, 0);
        let pool_at = b.len();
        for (i, (name, base, size, stamp)) in drivers.iter().enumerate() {
            let name_at = b.len() as u32;
            let units: Vec<u16> = name.encode_utf16().collect();
            b.extend_from_slice(&(units.len() as u32).to_le_bytes());
            for u in units {
                b.extend_from_slice(&u.to_le_bytes());
            }
            b.extend_from_slice(&[0, 0]);
            let e = list_at + i * DRIVER;
            b[e..e + 4].copy_from_slice(&name_at.to_le_bytes());
            b[e + 56..e + 64].copy_from_slice(&base.to_le_bytes());
            b[e + 72..e + 76].copy_from_slice(&size.to_le_bytes());
            b[e + 136..e + 140].copy_from_slice(&stamp.to_le_bytes());
        }
        let fields = [
            (10, stack_at),
            (11, stack.len() * 8),
            (12, list_at),
            (13, drivers.len()),
            (14, pool_at),
            (15, b.len() - pool_at),
        ];
        for (i, v) in fields {
            b[HEADER + i * 4..HEADER + i * 4 + 4].copy_from_slice(&(v as u32).to_le_bytes());
        }
        b
    }

    const NT: (&str, u64, u32, u32) = (
        r"\SystemRoot\system32\ntoskrnl.exe",
        0xFFFF_F800_0000_0000,
        0x0144_0000,
        1,
    );
    const DXG: (&str, u64, u32, u32) = ("dxgkrnl.sys", 0xFFFF_F800_1000_0000, 0x0050_0000, 2);
    const NV: (&str, u64, u32, u32) = (
        "nvlddmkm.sys",
        0xFFFF_F800_2000_0000,
        0x0700_0000,
        0x6AE1_06DD,
    );
    const NET: (&str, u64, u32, u32) = (
        "rtwlane.sys",
        0xFFFF_F800_3000_0000,
        0x0020_0000,
        0x6500_0000,
    );

    fn windows_own(name: &str) -> bool {
        ["ntoskrnl.exe", "dxgkrnl.sys", "hal.dll"].contains(&name)
    }

    #[test]
    fn reads_the_stop_and_the_drivers_of_a_small_dump() {
        let bytes = small_dump(
            0x141,
            [0xAA, NV.1 + 0x1234, 0, 0xBB],
            &[NT, DXG, NV],
            &[7, DXG.1 + 0x10, NT.1 + 0x20, NV.1 + 0x30, DXG.1 + 0x40],
        );
        let d = parse(&bytes).unwrap();
        assert_eq!(d.code, 0x141);
        assert_eq!(d.build, 26200);
        assert_eq!(d.kind, DumpKind::Small);
        assert_eq!(d.at, 134_401_458_637_346_590);
        assert_eq!(d.drivers.len(), 3);
        assert_eq!(d.stack, ["dxgkrnl.sys", "ntoskrnl.exe", "nvlddmkm.sys"]);
        let b = d.blame(&mut windows_own).unwrap();
        assert_eq!(b.driver.name, "nvlddmkm.sys");
        assert_eq!(b.driver.stamp, 0x6AE1_06DD);
        assert_eq!(b.how, How::Parameter(2));
        // Only as much as the small part needs is read.
        assert_eq!(small_part(&bytes), bytes.len());
    }

    #[test]
    fn blames_the_first_driver_on_the_stack_that_is_not_windows() {
        // DRIVER_IRQL_NOT_LESS_OR_EQUAL in ntoskrnl, with a network driver
        // further down the stack.
        let d = parse(&small_dump(
            0xD1,
            [0x10, 2, 0, NT.1 + 0x99],
            &[NT, DXG, NET],
            &[NT.1 + 1, DXG.1 + 2, NET.1 + 3],
        ))
        .unwrap();
        let b = d.blame(&mut windows_own).unwrap();
        assert_eq!((b.driver.name.as_str(), b.how), ("rtwlane.sys", How::Stack));

        // Nothing but Windows: the module the parameter points into.
        let d = parse(&small_dump(
            0x1000_007E,
            [0xC000_0005, NT.1 + 5, 0, 0],
            &[NT, DXG],
            &[NT.1 + 1],
        ))
        .unwrap();
        let b = d.blame(&mut windows_own).unwrap();
        assert_eq!(
            (b.driver.name.as_str(), b.how),
            ("ntoskrnl.exe", How::Parameter(2))
        );

        // A hardware error is no driver's.
        let d = parse(&small_dump(0x124, [0; 4], &[NT, NET], &[NET.1])).unwrap();
        assert_eq!(d.blame(&mut windows_own), None);
    }

    #[test]
    fn reads_only_the_header_of_a_big_dump() {
        let mut b = small_dump(0xEF, [1, 2, 3, 4], &[NT], &[NT.1]);
        b[0xF98..0xF9C].copy_from_slice(&6u32.to_le_bytes());
        let d = parse(&b).unwrap();
        assert_eq!(
            (d.kind, d.code, d.params),
            (DumpKind::Kernel, 0xEF, [1, 2, 3, 4])
        );
        assert!(d.drivers.is_empty() && d.stack.is_empty());
        assert_eq!(small_part(&b), 0);

        assert!(parse(b"MDMP").is_err());
        assert!(parse(&b[..0x100]).is_err());
        let mut old = b.clone();
        old[4..8].copy_from_slice(b"DUMP");
        assert!(parse(&old).unwrap_err().contains("32-bit"));
    }

    #[test]
    fn reads_the_dumps_on_this_machine() {
        // Whatever Windows kept here: none may fail to parse.
        let Some(root) = std::env::var_os("SystemRoot") else {
            return;
        };
        let root = Path::new(&root);
        for dir in [
            root.join("Minidump"),
            root.join(r"LiveKernelReports\WATCHDOG"),
        ] {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for e in entries.flatten().take(5) {
                let path = e.path();
                if e.metadata().is_ok_and(|m| m.len() < 64 << 20) {
                    let d = read(&path).unwrap_or_else(|err| panic!("{}: {err}", path.display()));
                    assert!(d.code != 0, "{}", path.display());
                }
            }
        }
    }
}
