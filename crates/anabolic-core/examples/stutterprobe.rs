// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! Records what the machine did around each frame of one program that
//! draws, to find what its stutters have in common: its presents, the
//! sampled profile of every processor (the address and thread, no stacks),
//! DPCs and interrupts, and the thread, process and module lists to place
//! them. Nothing is opened: all of it is the kernel's and the graphics
//! runtime's own events. Needs an elevated prompt.
//!
//! cargo run --release -p anabolic-core --example stutterprobe PID SECONDS OUT_PREFIX

#[cfg(windows)]
#[path = "windows/stutterprobe.rs"]
mod example;

fn main() {
    #[cfg(windows)]
    example::main();
    #[cfg(not(windows))]
    eprintln!("This example reads Windows' kernel traces: it runs on Windows only.");
}
