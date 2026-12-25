// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! Where another thread of this process is: its call stack, for the stall
//! recorder to say what the UI thread was doing while a frame was overdue.
//!
//! The thread is stopped only for as long as it takes to copy its registers
//! and the used part of its stack. Nothing is allocated and no lock is taken
//! meanwhile: the thread may be holding the heap's lock, or the loader's,
//! and whoever waited for one would wait for good. It runs again before the
//! copy is walked.
//!
//! The walk follows the x64 unwind data of the modules in memory (what
//! Windows' own unwinder reads), over the copy. Addresses are named from
//! the modules' export tables, also in memory: no file is opened and the
//! loader is not asked, so this works while the UI thread is stuck in
//! either. A program's own code has no exports: its frames are offsets
//! into the program's file, for its symbols to name later.

use core::ffi::c_void;

use windows::Win32::Foundation::{CloseHandle, DUPLICATE_HANDLE_OPTIONS, DuplicateHandle, HANDLE};
use windows::Win32::System::Diagnostics::Debug::{ReadProcessMemory, RtlPcToFileHeader};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, GetCurrentThreadStackLimits, ResumeThread, SuspendThread,
    THREAD_GET_CONTEXT, THREAD_QUERY_LIMITED_INFORMATION, THREAD_SUSPEND_RESUME,
};

/// Frames kept of one stack.
const MAX_FRAMES: usize = 96;
/// An export this far before an address is some other, unnamed function.
const NEAR: u64 = 0x1000;

/// A thread of this process that another may look at.
pub struct Watched {
    handle: HANDLE,
    /// Its stack: the lowest address it may reach and the one past its top.
    low: usize,
    high: usize,
}

// SAFETY: a handle is a number, good on any thread of the process.
unsafe impl Send for Watched {}
unsafe impl Sync for Watched {}

impl Watched {
    /// The calling thread.
    pub fn this_thread() -> Option<Self> {
        let mut handle = HANDLE::default();
        let (mut low, mut high) = (0usize, 0usize);
        unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                GetCurrentThread(),
                GetCurrentProcess(),
                &mut handle,
                (THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_LIMITED_INFORMATION).0,
                false,
                DUPLICATE_HANDLE_OPTIONS(0),
            )
            .ok()?;
            GetCurrentThreadStackLimits(&mut low, &mut high);
        }
        (low < high).then_some(Self { handle, low, high })
    }
}

impl Drop for Watched {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.handle) };
    }
}

/// Takes a thread's stack, as often as asked.
pub struct Sampler {
    thread: Watched,
    /// Room for the whole stack, made before the thread is ever stopped.
    copy: Vec<u8>,
    names: Names,
}

impl Sampler {
    pub fn new(thread: Watched) -> Self {
        let room = (thread.high - thread.low).min(8 << 20);
        Self {
            thread,
            copy: vec![0; room],
            names: Names::new(),
        }
    }

    /// The thread's stack now, innermost frame first, as addresses. Empty
    /// when it could not be taken.
    pub fn sample(&mut self) -> Vec<u64> {
        #[cfg(target_arch = "x86_64")]
        {
            let Some((regs, len)) = self.stop_and_copy() else {
                return Vec::new();
            };
            let memory = Memory {
                stack_at: regs.rsp,
                stack: &self.copy[..len],
            };
            unwind::walk(regs, &memory)
        }
        #[cfg(not(target_arch = "x86_64"))]
        Vec::new()
    }

    /// The registers and how much of the stack was copied. Between the stop
    /// and the resume this neither allocates nor takes a lock.
    #[cfg(target_arch = "x86_64")]
    fn stop_and_copy(&mut self) -> Option<(unwind::Regs, usize)> {
        use windows::Win32::System::Diagnostics::Debug::{
            CONTEXT, CONTEXT_CONTROL_AMD64, CONTEXT_INTEGER_AMD64, GetThreadContext,
        };
        let mut context = CONTEXT {
            ContextFlags: CONTEXT_CONTROL_AMD64 | CONTEXT_INTEGER_AMD64,
            ..Default::default()
        };
        let mut len = 0usize;
        let read = unsafe {
            if SuspendThread(self.thread.handle) == u32::MAX {
                return None;
            }
            // Returns once the thread has really stopped.
            let read = GetThreadContext(self.thread.handle, &mut context).is_ok();
            let rsp = context.Rsp as usize;
            if read && rsp >= self.thread.low && rsp < self.thread.high {
                len = (self.thread.high - rsp).min(self.copy.len());
                core::ptr::copy_nonoverlapping(rsp as *const u8, self.copy.as_mut_ptr(), len);
            }
            ResumeThread(self.thread.handle);
            read
        };
        if !read || len == 0 {
            return None;
        }
        let c = &context;
        Some((
            unwind::Regs {
                rip: c.Rip,
                rsp: c.Rsp,
                gpr: [
                    c.Rax, c.Rcx, c.Rdx, c.Rbx, c.Rsp, c.Rbp, c.Rsi, c.Rdi, c.R8, c.R9, c.R10,
                    c.R11, c.R12, c.R13, c.R14, c.R15,
                ],
            },
            len,
        ))
    }

    /// The addresses of a stack in words: "user32.dll!GetMessageW+0x2a",
    /// or "anabolic.exe+0x1c2d40" where the module names nothing near.
    pub fn describe(&mut self, stack: &[u64]) -> Vec<String> {
        // Read anew for each stack: a module may have gone since the last,
        // and another come to where it was.
        self.names.modules.clear();
        stack
            .iter()
            .enumerate()
            // A return address is the instruction after the call: the call
            // itself is in the function to name, even when it ends it.
            .map(|(i, &a)| {
                self.names
                    .name(if i == 0 { a } else { a.saturating_sub(1) })
            })
            .collect()
    }
}

/// This process's memory, read through the system so that an address no
/// longer mapped (a module unloaded since) is an error and not a fault.
fn read_own(address: u64, into: &mut [u8]) -> bool {
    unsafe {
        ReadProcessMemory(
            GetCurrentProcess(),
            address as *const c_void,
            into.as_mut_ptr().cast(),
            into.len(),
            None,
        )
    }
    .is_ok()
}

/// The copied stack where an address is in it, this process's memory
/// elsewhere.
struct Memory<'a> {
    stack_at: u64,
    stack: &'a [u8],
}

impl Memory<'_> {
    fn bytes(&self, address: u64, into: &mut [u8]) -> bool {
        if let Some(offset) = address.checked_sub(self.stack_at)
            && let Some(end) = (offset as usize).checked_add(into.len())
            && end <= self.stack.len()
        {
            into.copy_from_slice(&self.stack[offset as usize..end]);
            return true;
        }
        // The live stack has moved on since the copy: never read it.
        let past = self.stack_at + self.stack.len() as u64;
        if address >= self.stack_at.saturating_sub(1 << 20) && address < past {
            return false;
        }
        read_own(address, into)
    }

    fn u64(&self, address: u64) -> Option<u64> {
        let mut b = [0u8; 8];
        self.bytes(address, &mut b).then(|| u64::from_le_bytes(b))
    }

    fn in_stack(&self, address: u64) -> bool {
        address >= self.stack_at && address <= self.stack_at + self.stack.len() as u64
    }
}

#[cfg(target_arch = "x86_64")]
mod unwind {
    //! The x64 unwind: for the function an address is in, its unwind codes
    //! say what its prolog did to the stack and the registers it saved;
    //! undoing them gives the caller's. A function about to return (in its
    //! epilog) has undone part already: the rest is read from its code.

    use windows::Win32::System::Diagnostics::Debug::RtlLookupFunctionEntry;

    use super::{MAX_FRAMES, Memory};

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Regs {
        pub rip: u64,
        pub rsp: u64,
        /// RAX, RCX, RDX, RBX, RSP, RBP, RSI, RDI, R8..R15: the numbering of
        /// the unwind codes.
        pub gpr: [u64; 16],
    }

    const PUSH_NONVOL: u8 = 0;
    const ALLOC_LARGE: u8 = 1;
    const ALLOC_SMALL: u8 = 2;
    const SET_FPREG: u8 = 3;
    const SAVE_NONVOL: u8 = 4;
    const SAVE_NONVOL_FAR: u8 = 5;
    const SPARE: u8 = 7;
    const SAVE_XMM128: u8 = 8;
    const SAVE_XMM128_FAR: u8 = 9;
    const PUSH_MACHFRAME: u8 = 10;
    const CHAINED: u8 = 4;

    /// How many 2-byte slots an unwind code takes. An epilog code (version
    /// 2) is one slot: they come one after another, each read by itself.
    fn slots(op: u8, info: u8) -> usize {
        match op {
            ALLOC_LARGE if info == 0 => 2,
            ALLOC_LARGE => 3,
            SAVE_NONVOL | SAVE_XMM128 => 2,
            SAVE_NONVOL_FAR | SAVE_XMM128_FAR | SPARE => 3,
            _ => 1,
        }
    }

    /// What one unwind info did: the caller is reached, more codes follow
    /// in a chained info, or the frame was an interrupt's (its return
    /// address and stack came with it).
    #[derive(Debug, PartialEq, Eq)]
    pub enum After {
        Done,
        Chained,
        MachineFrame,
    }

    /// Undoes what a function's prolog did, from its unwind info (the four
    /// header bytes and the codes). `within` is how far into the function
    /// the thread is, None past the prolog or for a chained info.
    pub fn undo(info: &[u8], within: Option<u32>, r: &mut Regs, memory: &Memory) -> Option<After> {
        let &[head, prolog, count, frame] = info.get(..4)? else {
            return None;
        };
        if !matches!(head & 7, 1 | 2) {
            return None;
        }
        let count = usize::from(count);
        let codes = info.get(4..4 + count * 2)?;
        let code = |i: usize| (codes[2 * i], codes[2 * i + 1] & 0xF, codes[2 * i + 1] >> 4);
        let u16_at = |i: usize| u64::from(u16::from_le_bytes([codes[2 * i], codes[2 * i + 1]]));
        let u32_at = |i: usize| u16_at(i) | (u16_at(i + 1) << 16);
        // In the prolog only what has run so far is undone.
        let within = within.filter(|&w| w < u32::from(prolog));
        let ran = |offset: u8| within.is_none_or(|w| w >= u32::from(offset));

        // The frame's base: the frame register once the prolog has set it.
        let frame_register = usize::from(frame & 0xF);
        let mut base = r.rsp;
        if frame_register != 0 {
            let mut set = within.is_none();
            let mut i = 0;
            while !set && i < count {
                let (offset, op, info) = code(i);
                set = op == SET_FPREG && ran(offset);
                i += slots(op, info);
            }
            if set {
                base = r.gpr[frame_register].wrapping_sub(u64::from(frame >> 4) * 16);
            }
        }

        let mut i = 0;
        while i < count {
            let (offset, op, info) = code(i);
            let size = slots(op, info);
            if i + size > count {
                return None;
            }
            if ran(offset) {
                let reg = usize::from(info);
                match op {
                    PUSH_NONVOL => {
                        r.gpr[reg] = memory.u64(r.rsp)?;
                        r.rsp = r.rsp.wrapping_add(8);
                    }
                    ALLOC_LARGE if info == 0 => r.rsp = r.rsp.wrapping_add(u16_at(i + 1) * 8),
                    ALLOC_LARGE => r.rsp = r.rsp.wrapping_add(u32_at(i + 1)),
                    ALLOC_SMALL => r.rsp = r.rsp.wrapping_add(u64::from(info) * 8 + 8),
                    SET_FPREG => r.rsp = base,
                    SAVE_NONVOL => r.gpr[reg] = memory.u64(base.wrapping_add(u16_at(i + 1) * 8))?,
                    SAVE_NONVOL_FAR => r.gpr[reg] = memory.u64(base.wrapping_add(u32_at(i + 1)))?,
                    PUSH_MACHFRAME => {
                        // An error code first, when the interrupt pushed one.
                        let at = r.rsp.wrapping_add(u64::from(info) * 8);
                        r.rip = memory.u64(at)?;
                        r.rsp = memory.u64(at.wrapping_add(24))?;
                        return Some(After::MachineFrame);
                    }
                    _ => {}
                }
            }
            i += size;
        }
        Some(if (head >> 3) & CHAINED != 0 {
            After::Chained
        } else {
            After::Done
        })
    }

    /// A step of an epilog.
    #[derive(Debug, PartialEq, Eq)]
    pub enum Leave {
        /// `add rsp, n`
        Add(i64),
        /// `lea rsp, [register + n]`
        Lea(usize, i64),
        Pop(usize),
        /// `ret`, and what it takes off the stack beside the address.
        Ret(u64),
    }

    /// What is left of a function's epilog at `code`, if that is where it
    /// is: the calling convention allows only one `add rsp` or `lea rsp`
    /// from the frame register, then pops, then the return. (An epilog
    /// that ends in a jump to another function is not told apart.)
    pub fn epilog(code: &[u8]) -> Option<Vec<Leave>> {
        let mut out = Vec::new();
        let mut at = 0;
        let i32_at = |at: usize| {
            Some(i64::from(i32::from_le_bytes(
                code.get(at..at + 4)?.try_into().ok()?,
            )))
        };
        let rex = *code.first()?;
        if rex & 0xF8 == 0x48 {
            match (*code.get(1)?, *code.get(2)?) {
                (0x83, 0xC4) if rex == 0x48 => {
                    out.push(Leave::Add(i64::from(*code.get(3)? as i8)));
                    at = 4;
                }
                (0x81, 0xC4) if rex == 0x48 => {
                    out.push(Leave::Add(i32_at(3)?));
                    at = 7;
                }
                // To RSP, from a register alone: no index, no RIP.
                (0x8D, modrm) if rex & 6 == 0 && (modrm >> 3) & 7 == 4 && modrm & 7 != 4 => {
                    let from = usize::from(modrm & 7) + usize::from(rex & 1) * 8;
                    match modrm >> 6 {
                        0 if modrm & 7 != 5 => {
                            out.push(Leave::Lea(from, 0));
                            at = 3;
                        }
                        1 => {
                            out.push(Leave::Lea(from, i64::from(*code.get(3)? as i8)));
                            at = 4;
                        }
                        2 => {
                            out.push(Leave::Lea(from, i32_at(3)?));
                            at = 7;
                        }
                        _ => return None,
                    }
                }
                _ => {}
            }
        }
        loop {
            let mut high = 0;
            let mut byte = *code.get(at)?;
            if byte & 0xF0 == 0x40 {
                high = usize::from(byte & 1) * 8;
                at += 1;
                byte = *code.get(at)?;
            }
            match byte {
                0x58..=0x5F => out.push(Leave::Pop(usize::from(byte - 0x58) + high)),
                0xC3 => out.push(Leave::Ret(0)),
                0xC2 => out.push(Leave::Ret(u64::from(u16::from_le_bytes([
                    *code.get(at + 1)?,
                    *code.get(at + 2)?,
                ])))),
                0xF3 if code.get(at + 1) == Some(&0xC3) => out.push(Leave::Ret(0)),
                _ => return None,
            }
            if matches!(out.last(), Some(Leave::Ret(_))) {
                return Some(out);
            }
            at += 1;
        }
    }

    fn leave(steps: &[Leave], r: &mut Regs, memory: &Memory) -> Option<()> {
        for step in steps {
            match *step {
                Leave::Add(n) => r.rsp = r.rsp.wrapping_add(n as u64),
                Leave::Lea(from, n) => r.rsp = r.gpr[from].wrapping_add(n as u64),
                Leave::Pop(reg) => {
                    r.gpr[reg] = memory.u64(r.rsp)?;
                    r.rsp = r.rsp.wrapping_add(8);
                }
                Leave::Ret(extra) => {
                    r.rip = memory.u64(r.rsp)?;
                    r.rsp = r.rsp.wrapping_add(8 + extra);
                }
            }
        }
        Some(())
    }

    /// A function table entry: where the function begins and ends and
    /// where its unwind info is, from the image's base.
    fn entry(memory: &Memory, at: u64) -> Option<(u32, u32, u32)> {
        let mut b = [0u8; 12];
        memory.bytes(at, &mut b).then(|| {
            let u = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
            (u(0), u(4), u(8))
        })
    }

    /// From a frame to its caller's.
    fn step(r: &mut Regs, memory: &Memory) -> Option<()> {
        let mut image = 0u64;
        let found = unsafe { RtlLookupFunctionEntry(r.rip, &mut image, None) };
        if found.is_null() {
            // A leaf: it has touched nothing, its caller's address is on top.
            r.rip = memory.u64(r.rsp)?;
            r.rsp = r.rsp.wrapping_add(8);
            return Some(());
        }
        let (begin, _end, mut unwind) = entry(memory, found as u64)?;
        let within = u32::try_from(r.rip.checked_sub(image)?)
            .ok()?
            .checked_sub(begin)?;
        let mut first = true;
        // Chains are short; a loop in broken data ends here.
        for _ in 0..32 {
            let at = image + u64::from(unwind & !1);
            if unwind & 1 != 0 {
                // An entry that stands for another.
                unwind = entry(memory, at)?.2;
                continue;
            }
            let mut head = [0u8; 4];
            if !memory.bytes(at, &mut head) {
                return None;
            }
            let count = usize::from(head[2]);
            let mut info = vec![0u8; 4 + count * 2];
            if !memory.bytes(at, &mut info) {
                return None;
            }
            if first && within >= u32::from(head[1]) {
                let mut code = [0u8; 32];
                // The last bytes of a module's code may not have 32 after them.
                let got = (1..=code.len())
                    .rev()
                    .find(|&n| memory.bytes(r.rip, &mut code[..n]))?;
                if let Some(steps) = epilog(&code[..got]) {
                    return leave(&steps, r, memory);
                }
            }
            match undo(&info, first.then_some(within), r, memory)? {
                After::MachineFrame => return Some(()),
                After::Done => {
                    r.rip = memory.u64(r.rsp)?;
                    r.rsp = r.rsp.wrapping_add(8);
                    return Some(());
                }
                // The entry of the info chained to follows the codes, which
                // are padded to an even number.
                After::Chained => {
                    unwind = entry(memory, at + 4 + ((count as u64 + 1) & !1) * 2)?.2;
                    first = false;
                }
            }
        }
        None
    }

    /// The stack as addresses, innermost first: where the thread is, then
    /// each return address.
    pub fn walk(mut r: Regs, memory: &Memory) -> Vec<u64> {
        let mut out = vec![r.rip];
        while out.len() < MAX_FRAMES {
            let before = r.rsp;
            if step(&mut r, memory).is_none() {
                break;
            }
            // A caller's stack is above its callee's, inside what was
            // copied; anything else is not a stack any more.
            if r.rip == 0 || r.rsp <= before || !memory.in_stack(r.rsp) {
                break;
            }
            out.push(r.rip);
        }
        out
    }
}

/// A module in memory: its name and the functions it exports, by address.
struct Module {
    base: u64,
    name: String,
    /// (the function's offset in the module, its name's).
    exports: Vec<(u32, u32)>,
}

/// Names for addresses, from the modules' own headers in memory.
struct Names {
    /// The program's own file: it exports nothing to take a name from.
    program: (u64, String),
    modules: Vec<Module>,
}

impl Names {
    fn new() -> Self {
        let base = unsafe { GetModuleHandleW(None) }.map_or(0, |m| m.0 as u64);
        let name = std::env::current_exe()
            .ok()
            .and_then(|p| Some(p.file_name()?.to_string_lossy().into_owned()))
            .unwrap_or_else(|| "program".into());
        Self {
            program: (base, name),
            modules: Vec::new(),
        }
    }

    fn name(&mut self, address: u64) -> String {
        let mut base = core::ptr::null_mut();
        unsafe { RtlPcToFileHeader(address as *const c_void, &mut base) };
        let base = base as u64;
        if base == 0 {
            // Code outside every module: made at run time.
            return format!("{address:#x}");
        }
        let at = match self.modules.iter().position(|m| m.base == base) {
            Some(at) => at,
            None => {
                let mut module = read_module(base);
                if base == self.program.0 {
                    module.name.clone_from(&self.program.1);
                }
                self.modules.push(module);
                self.modules.len() - 1
            }
        };
        let module = &self.modules[at];
        let offset = address - base;
        let before = module
            .exports
            .partition_point(|&(function, _)| u64::from(function) <= offset);
        if let Some(&(function, name)) = before.checked_sub(1).and_then(|i| module.exports.get(i))
            && offset - u64::from(function) < NEAR
            && let Some(name) = c_string(base + u64::from(name), 96)
        {
            return format!("{}!{name}+{:#x}", module.name, offset - u64::from(function));
        }
        format!("{}+{offset:#x}", module.name)
    }
}

fn u16_of(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn u32_of(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn c_string(address: u64, most: usize) -> Option<String> {
    let mut b = vec![0u8; most];
    // A name at the very end of a section has less than `most` after it.
    let got = [most, 32, 8]
        .into_iter()
        .find(|&n| read_own(address, &mut b[..n]))?;
    let end = b[..got].iter().position(|&c| c == 0)?;
    (end > 0).then(|| String::from_utf8_lossy(&b[..end]).into_owned())
}

/// A module's name and exports from its headers; a module that cannot be
/// read is its address.
fn read_module(base: u64) -> Module {
    let mut module = Module {
        base,
        name: format!("{base:#x}"),
        exports: Vec::new(),
    };
    let _ = (|| {
        let mut head = [0u8; 0x400];
        read_own(base, &mut head).then_some(())?;
        (u16_of(&head, 0)? == 0x5A4D).then_some(())?;
        let nt = u32_of(&head, 0x3C)? as usize;
        (u32_of(&head, nt)? == 0x4550 && u16_of(&head, nt + 24)? == 0x20B).then_some(())?;
        // The export table: the first of the 64-bit header's directories.
        let table = u32_of(&head, nt + 24 + 112)?;
        let size = u32_of(&head, nt + 24 + 116)?;
        (table != 0 && size >= 40).then_some(())?;
        let mut dir = [0u8; 40];
        read_own(base + u64::from(table), &mut dir).then_some(())?;
        if let Some(name) = c_string(base + u64::from(u32_of(&dir, 12)?), 64) {
            module.name = name;
        }
        let functions = (u32_of(&dir, 20)? as usize).min(1 << 16);
        let names = (u32_of(&dir, 24)? as usize).min(1 << 16);
        let list = |at: usize, len: usize| {
            let mut b = vec![0u8; len];
            (len == 0 || read_own(base + u64::from(u32_of(&dir, at)?), &mut b)).then_some(b)
        };
        let function_at = list(28, functions * 4)?;
        let name_at = list(32, names * 4)?;
        let ordinal = list(36, names * 2)?;
        for i in 0..names {
            let Some(function) = u32_of(&function_at, usize::from(u16_of(&ordinal, i * 2)?) * 4)
            else {
                continue;
            };
            // Inside the table itself: a name passed on to another module.
            if function == 0 || (table..table + size).contains(&function) {
                continue;
            }
            module.exports.push((function, u32_of(&name_at, i * 4)?));
        }
        module.exports.sort_unstable();
        Some(())
    })();
    module
}

#[cfg(all(test, target_arch = "x86_64"))]
mod tests {
    use super::unwind::{After, Leave, Regs, epilog, undo};
    use super::*;

    fn regs(rsp: u64) -> Regs {
        Regs {
            rip: 0,
            rsp,
            gpr: [0; 16],
        }
    }

    /// A stack of 8-byte values at an address no real stack is near.
    fn stack(at: u64, values: &[u64]) -> (u64, Vec<u8>) {
        (at, values.iter().flat_map(|v| v.to_le_bytes()).collect())
    }

    // push rbp; push rbx; sub rsp, 0x28: the codes are kept last first,
    // each with the offset of the instruction after its own.
    const PUSHES: [u8; 10] = [1, 6, 3, 0, 6, 0x42, 2, 0x30, 1, 0x50];

    #[test]
    fn undoes_a_prolog_and_only_as_much_of_it_as_has_run() {
        let (at, bytes) = stack(
            0x7000_0000,
            &[0, 0, 0, 0, 0, 0xB0B, 0xB9, 0x1400_1234, 0xAAAA],
        );
        let memory = Memory {
            stack_at: at,
            stack: &bytes,
        };
        // In the function's body: the allocation and both pushes.
        let mut r = regs(at);
        assert_eq!(undo(&PUSHES, None, &mut r, &memory), Some(After::Done));
        assert_eq!((r.gpr[3], r.gpr[5]), (0xB0B, 0xB9));
        assert_eq!(r.rsp, at + 0x38);
        assert_eq!(memory.u64(r.rsp), Some(0x1400_1234));
        // After `push rbp` alone: one value down from the return address.
        let mut r = regs(at + 0x30);
        assert_eq!(undo(&PUSHES, Some(1), &mut r, &memory), Some(After::Done));
        assert_eq!((r.gpr[3], r.gpr[5], r.rsp), (0, 0xB9, at + 0x38));
        // At its first instruction: nothing to undo.
        let mut r = regs(at + 0x38);
        assert_eq!(undo(&PUSHES, Some(0), &mut r, &memory), Some(After::Done));
        assert_eq!((r.gpr[5], r.rsp), (0, at + 0x38));
    }

    #[test]
    fn follows_a_frame_register_and_large_allocations() {
        // push rbp; sub rsp, 0x1000; lea rbp, [rsp + 0x20]: RSP comes back
        // from RBP whatever the function did to it since.
        let info = [1, 12, 4, 0x25, 12, 3, 7, 1, 0, 2, 1, 0x50];
        let (at, mut bytes) = stack(0x7000_0000, &[0; 4]);
        bytes.resize(0x1000, 0);
        bytes.extend([0xB9u64, 0x1400_5678].iter().flat_map(|v| v.to_le_bytes()));
        let memory = Memory {
            stack_at: at,
            stack: &bytes,
        };
        let mut r = regs(at - 0x400);
        r.gpr[5] = at + 0x20;
        assert_eq!(undo(&info, None, &mut r, &memory), Some(After::Done));
        assert_eq!((r.gpr[5], r.rsp), (0xB9, at + 0x1008));
        assert_eq!(memory.u64(r.rsp), Some(0x1400_5678));
        // Codes that run past their count are no unwind info.
        assert_eq!(undo(&[1, 4, 1, 0, 4, 1], None, &mut r, &memory), None);
    }

    #[test]
    fn passes_over_the_epilog_codes_of_version_two() {
        // sub rsp, 0x28 after push rbx, with the function's epilogs listed
        // first: one code, two, or three of them.
        for epilogs in 1..=3 {
            let mut info = vec![2, 5, epilogs + 2, 0, 6, 0x16];
            for n in 1..epilogs {
                info.extend([n * 0x20, 0x06]);
            }
            info.extend([5, 0x42, 1, 0x30]);
            let (at, bytes) = stack(0x7000_0000, &[0, 0, 0, 0, 0, 0xB0B, 0x1400_1234]);
            let memory = Memory {
                stack_at: at,
                stack: &bytes,
            };
            let mut r = regs(at);
            assert_eq!(undo(&info, None, &mut r, &memory), Some(After::Done));
            assert_eq!((r.gpr[3], r.rsp), (0xB0B, at + 0x30), "{epilogs} epilogs");
        }
    }

    #[test]
    fn reads_what_is_left_of_an_epilog() {
        // add rsp, 0x28; pop rbx; pop r14; ret
        assert_eq!(
            epilog(&[0x48, 0x83, 0xC4, 0x28, 0x5B, 0x41, 0x5E, 0xC3]),
            Some(vec![
                Leave::Add(0x28),
                Leave::Pop(3),
                Leave::Pop(14),
                Leave::Ret(0)
            ])
        );
        // lea rsp, [rbp - 0x10]; pop rbp; ret
        assert_eq!(
            epilog(&[0x48, 0x8D, 0x65, 0xF0, 0x5D, 0xC3]),
            Some(vec![Leave::Lea(5, -16), Leave::Pop(5), Leave::Ret(0)])
        );
        // Midway: the pops that are left.
        assert_eq!(
            epilog(&[0x5F, 0xC3]),
            Some(vec![Leave::Pop(7), Leave::Ret(0)])
        );
        // mov rax, rsp; ... is a function's body.
        assert_eq!(epilog(&[0x48, 0x8B, 0xC4, 0xC3]), None);
        // add rsp, 0x28; call ...: an add inside a body.
        assert_eq!(epilog(&[0x48, 0x83, 0xC4, 0x28, 0xE8, 0, 0, 0, 0]), None);
    }

    #[inline(never)]
    fn inner(ready: &std::sync::mpsc::Sender<Watched>) -> u32 {
        ready.send(Watched::this_thread().unwrap()).unwrap();
        // Until the test is done with this thread.
        std::thread::park();
        std::hint::black_box(7)
    }

    #[inline(never)]
    fn outer(ready: &std::sync::mpsc::Sender<Watched>) -> u32 {
        std::hint::black_box(inner(ready)) + 1
    }

    /// The addresses a function's code spans, from the function table.
    fn span(function: usize) -> std::ops::Range<u64> {
        use windows::Win32::System::Diagnostics::Debug::RtlLookupFunctionEntry;
        let mut image = 0u64;
        let entry = unsafe { RtlLookupFunctionEntry(function as u64, &mut image, None) };
        assert!(!entry.is_null());
        let (begin, end) = unsafe { ((*entry).BeginAddress, (*entry).EndAddress) };
        image + u64::from(begin)..image + u64::from(end)
    }

    #[test]
    fn walks_a_waiting_thread_back_through_its_callers() {
        let (tx, rx) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || outer(&tx));
        let watched = rx.recv().unwrap();
        // Let it reach its wait.
        std::thread::sleep(std::time::Duration::from_millis(100));
        let mut sampler = Sampler::new(watched);
        let stack = sampler.sample();
        let words = sampler.describe(&stack);
        thread.thread().unpark();
        assert_eq!(thread.join().unwrap(), 8);
        println!("{}", words.join(" < "));
        let place = |f: usize| stack.iter().position(|a| span(f).contains(a));
        let (i, o) = (
            place(inner as *const () as usize),
            place(outer as *const () as usize),
        );
        assert!(i.is_some() && o.is_some(), "{words:?}");
        assert!(i < o, "the callee comes before its caller: {words:?}");
        // The wait itself is in the system's code, by name.
        assert!(words[0].starts_with("ntdll.dll!"), "{words:?}");
        // And the walk reaches the thread's first function.
        assert!(
            words.iter().any(|w| w.contains("RtlUserThreadStart")),
            "{words:?}"
        );
    }

    #[test]
    fn names_an_exported_function_and_leaves_far_code_unnamed() {
        use windows::Win32::System::LibraryLoader::GetProcAddress;
        use windows::core::{s, w};
        let ntdll = unsafe { GetModuleHandleW(w!("ntdll.dll")) }.unwrap();
        let version =
            unsafe { GetProcAddress(ntdll, s!("RtlGetVersion")) }.unwrap() as *const () as u64;
        let mut names = Names::new();
        assert_eq!(names.name(version + 3), "ntdll.dll!RtlGetVersion+0x3");
        // This test's own code: an offset into the test program.
        let own =
            names.name(names_an_exported_function_and_leaves_far_code_unnamed as *const () as u64);
        assert!(own.contains(".exe+0x") && !own.contains('!'), "{own}");
        // No module there.
        assert_eq!(names.name(0x10), "0x10");
    }
}
