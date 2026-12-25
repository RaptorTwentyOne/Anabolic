// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::time::Duration;

use anabolic_core::etw::{
    Buffers, OPCODE_PROCESS_RUNDOWN, OPCODE_PROCESS_START, QpcClock, Session, pointer_at,
    pointer_size, process_image, u32_at, u64_at, user_data,
};
use windows::Win32::System::Diagnostics::Etw::{
    EVENT_TRACE_FLAG_CSWITCH, EVENT_TRACE_FLAG_DISPATCHER, EVENT_TRACE_FLAG_DPC,
    EVENT_TRACE_FLAG_IMAGE_LOAD, EVENT_TRACE_FLAG_INTERRUPT, EVENT_TRACE_FLAG_PROCESS,
    EVENT_TRACE_FLAG_PROFILE, EVENT_TRACE_FLAG_THREAD, EVENT_TRACE_SYSTEM_LOGGER_MODE,
    ImageLoadGuid, PerfInfoGuid, ProcessGuid, ThreadGuid,
};
use windows::core::GUID;

const DXGI: GUID = GUID::from_u128(0xCA11C036_0102_4A2D_A6AD_F03CFED5D3C9);
const D3D9: GUID = GUID::from_u128(0x783ACA0A_790E_4D7F_8451_AA850511C6B9);
const DXGI_PRESENT_START: u16 = 42;
const DXGI_PRESENT_MPO_START: u16 = 55;
const D3D9_PRESENT_START: u16 = 1;
const DXGI_PRESENT_TEST: u32 = 0x1;
const LEVEL_VERBOSE: u8 = 5;

const OPCODE_SAMPLED_PROFILE: u8 = 46;
const OPCODE_THREADED_DPC: u8 = 66;
const OPCODE_ISR: u8 = 67;
const OPCODE_DPC: u8 = 68;
const OPCODE_TIMER_DPC: u8 = 69;
const OPCODE_THREAD_START: u8 = 1;
const OPCODE_THREAD_RUNDOWN: u8 = 3;
const OPCODE_IMAGE_LOAD: u8 = 10;
const OPCODE_IMAGE_RUNDOWN: u8 = 3;
const OPCODE_CSWITCH: u8 = 36;
const OPCODE_READY_THREAD: u8 = 50;

fn utf16_at(d: &[u8], at: usize) -> String {
    let units: Vec<u16> = d
        .get(at..)
        .unwrap_or(&[])
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&b| u16::from_le_bytes(b))
        .take_while(|&c| c != 0)
        .collect();
    String::from_utf16_lossy(&units)
}

pub fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (Some(pid), Some(seconds), Some(prefix)) = (
        args.get(1).and_then(|a| a.parse::<u32>().ok()),
        args.get(2).and_then(|a| a.parse::<f32>().ok()),
        args.get(3),
    ) else {
        eprintln!("usage: stutterprobe PID SECONDS OUT_PREFIX [switches]");
        return;
    };
    // Context switches and who readied whom: exact, and many times the
    // events. Only for a short look.
    let switches = args.get(4).is_some_and(|a| a == "switches");
    if !anabolic_core::hardening::is_elevated() {
        eprintln!("Needs an elevated prompt.");
        return;
    }
    let _ =
        anabolic_core::hardening::enable_privilege(windows::core::w!("SeSystemProfilePrivilege"));
    let clock = QpcClock::new();

    let mut flags = EVENT_TRACE_FLAG_PROFILE.0
        | EVENT_TRACE_FLAG_THREAD.0
        | EVENT_TRACE_FLAG_PROCESS.0
        | EVENT_TRACE_FLAG_IMAGE_LOAD.0
        | EVENT_TRACE_FLAG_DPC.0
        | EVENT_TRACE_FLAG_INTERRUPT.0;
    if switches {
        flags |= EVENT_TRACE_FLAG_CSWITCH.0 | EVENT_TRACE_FLAG_DISPATCHER.0;
    }
    let kernel = match Session::start_instance(
        "Anabolic-Probe",
        0,
        EVENT_TRACE_SYSTEM_LOGGER_MODE,
        flags,
        Buffers {
            kb: 1024,
            min: 64,
            max: 512,
        },
    ) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("kernel session: {e}");
            return;
        }
    };
    let mut out = BufWriter::with_capacity(
        1 << 20,
        File::create(format!("{prefix}.kernel.tsv")).expect("the output file"),
    );
    let _ = writeln!(out, "Q\t{}\t{pid}", clock.freq);
    let k = kernel
        .consume(move |record| {
            let h = &record.EventHeader;
            let op = h.EventDescriptor.Opcode;
            let d = user_data(record);
            let p = pointer_size(record);
            let ts = h.TimeStamp;
            let cpu = unsafe { record.BufferContext.Anonymous.ProcessorIndex };
            if h.ProviderId == PerfInfoGuid {
                match op {
                    OPCODE_SAMPLED_PROFILE => {
                        // InstructionPointer, ThreadId, Count.
                        if let (Some(ip), Some(tid)) = (pointer_at(d, 0, p), u32_at(d, p)) {
                            let _ = writeln!(out, "S\t{ts}\t{cpu}\t{tid}\t{ip:x}");
                        }
                    }
                    OPCODE_DPC | OPCODE_TIMER_DPC | OPCODE_THREADED_DPC | OPCODE_ISR => {
                        // InitialTime, Routine.
                        if let (Some(initial), Some(routine)) = (u64_at(d, 0), u64_at(d, 8)) {
                            let kind = if op == OPCODE_ISR { 'I' } else { 'D' };
                            let _ = writeln!(out, "{kind}\t{ts}\t{cpu}\t{initial}\t{routine:x}");
                        }
                    }
                    _ => {}
                }
            } else if h.ProviderId == ThreadGuid {
                match op {
                    OPCODE_THREAD_START | OPCODE_THREAD_RUNDOWN => {
                        if let (Some(owner), Some(tid)) = (u32_at(d, 0), u32_at(d, 4)) {
                            let _ = writeln!(out, "T\t{ts}\t{owner}\t{tid}");
                        }
                    }
                    OPCODE_CSWITCH => {
                        // NewThreadId, OldThreadId, NewThreadPriority,
                        // OldThreadPriority, PreviousCState, SpareByte,
                        // OldThreadWaitReason, OldThreadWaitMode,
                        // OldThreadState, ...
                        if let (Some(new), Some(old)) = (u32_at(d, 0), u32_at(d, 4)) {
                            let reason = d.get(12).copied().unwrap_or(0);
                            let state = d.get(14).copied().unwrap_or(0);
                            let _ =
                                writeln!(out, "C\t{ts}\t{cpu}\t{new}\t{old}\t{reason}\t{state}");
                        }
                    }
                    OPCODE_READY_THREAD => {
                        // TThreadId readied by the thread the event is
                        // logged on.
                        if let Some(tid) = u32_at(d, 0) {
                            let _ = writeln!(out, "R\t{ts}\t{cpu}\t{tid}\t{}", h.ThreadId);
                        }
                    }
                    _ => {}
                }
            } else if h.ProviderId == ProcessGuid {
                if (op == OPCODE_PROCESS_START || op == OPCODE_PROCESS_RUNDOWN)
                    && let Some((owner, image)) = process_image(d)
                {
                    let _ = writeln!(out, "P\t{ts}\t{owner}\t{image}");
                }
            } else if h.ProviderId == ImageLoadGuid
                && (op == OPCODE_IMAGE_LOAD || op == OPCODE_IMAGE_RUNDOWN)
            {
                // ImageBase, ImageSize, ProcessId, ... FileName at 3
                // pointers and 32 bytes in.
                if let (Some(base), Some(size), Some(owner)) =
                    (pointer_at(d, 0, p), pointer_at(d, p, p), u32_at(d, 2 * p))
                {
                    let name = utf16_at(d, 3 * p + 32);
                    let _ = writeln!(out, "M\t{ts}\t{owner}\t{base:x}\t{size:x}\t{name}");
                }
            }
        })
        .expect("the kernel consumer");

    let frames = Session::start("Anabolic-ProbeFrames", 0, 0).expect("the frame session");
    frames
        .enable_ids(
            &DXGI,
            LEVEL_VERBOSE,
            u64::MAX,
            &[DXGI_PRESENT_START, DXGI_PRESENT_MPO_START],
        )
        .expect("DXGI");
    frames
        .enable_ids(&D3D9, LEVEL_VERBOSE, u64::MAX, &[D3D9_PRESENT_START])
        .expect("D3D9");
    let mut fout =
        BufWriter::new(File::create(format!("{prefix}.frames.tsv")).expect("the output file"));
    let f = frames
        .consume(move |record| {
            let h = &record.EventHeader;
            let d = user_data(record);
            let p = pointer_size(record);
            let dxgi = h.ProviderId == DXGI;
            if dxgi && u32_at(d, p).is_some_and(|flags| flags & DXGI_PRESENT_TEST != 0) {
                return;
            }
            let chain = pointer_at(d, 0, p).unwrap_or(0);
            // Every program's presents: who else draws matters too.
            let _ = writeln!(
                fout,
                "F\t{}\t{}\t{}\t{chain:x}",
                h.TimeStamp, h.ProcessId, h.ThreadId
            );
        })
        .expect("the frame consumer");

    std::thread::sleep(Duration::from_secs_f32(seconds.clamp(1.0, 180.0)));
    let (lost_events, lost_buffers) = kernel.lost();
    let (lost_frames, _) = frames.lost();
    drop(frames);
    drop(kernel);
    let _ = f.join();
    let _ = k.join();
    println!(
        "done: lost {lost_events} kernel events ({lost_buffers} buffers), {lost_frames} frame events"
    );
}
