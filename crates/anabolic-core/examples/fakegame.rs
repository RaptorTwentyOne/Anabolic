// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! A stand-in for a game that hitches on purpose, to check a recorded
//! session against what really happened. See windows/fakegame.rs.
//!
//! cargo run -p anabolic-core --example fakegame -- --seconds 60

#[cfg(windows)]
#[path = "windows/fakegame.rs"]
mod example;

fn main() {
    #[cfg(windows)]
    example::main();
    #[cfg(not(windows))]
    eprintln!("This example draws with Direct3D: it runs on Windows only.");
}
