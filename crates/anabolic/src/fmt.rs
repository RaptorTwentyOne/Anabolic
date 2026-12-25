// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! Number formatting for humans.

use std::fmt::Write;
use std::time::Duration;

pub fn bytes(n: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    if n < 1024 {
        return format!("{n} B");
    }
    let mut value = n as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    let decimals = if value >= 100.0 {
        0
    } else if value >= 10.0 {
        1
    } else {
        2
    };
    format!("{value:.decimals$} {}", UNITS[unit])
}

/// Bytes per second; blank when there is nothing to show.
pub fn rate(bytes_per_sec: f64) -> String {
    if bytes_per_sec < 1.0 {
        String::new()
    } else {
        format!("{}/s", bytes(bytes_per_sec as u64))
    }
}

pub fn rate_always(bytes_per_sec: f64) -> String {
    format!("{}/s", bytes(bytes_per_sec.max(0.0) as u64))
}

/// CPU percentage; blank below the display threshold, "< 0.01" for trickles.
pub fn cpu(pct: f32) -> String {
    if pct <= 0.0 {
        String::new()
    } else if pct < 0.01 {
        "< 0.01".into()
    } else {
        format!("{pct:.2}")
    }
}

pub fn count(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

pub fn duration(d: Duration) -> String {
    let secs = d.as_secs();
    let (days, hours, mins, s) = (secs / 86400, secs / 3600 % 24, secs / 60 % 60, secs % 60);
    let mut out = String::new();
    if days > 0 {
        let _ = write!(out, "{days}d ");
    }
    let _ = write!(out, "{hours:02}:{mins:02}:{s:02}");
    out
}

/// The local time of day, "14:32:05", with milliseconds when asked.
pub fn clock(at: std::time::SystemTime, millis: bool) -> String {
    let since = at.duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    // 100 ns since 1601.
    let filetime = since.as_nanos() as i64 / 100 + 116_444_736_000_000_000;
    match anabolic_core::sysinfo::local_time(filetime) {
        Some(t) if millis => format!("{}.{:03}", &t[11..], since.subsec_millis()),
        Some(t) => t[11..].to_string(),
        None => String::new(),
    }
}

/// A span in words: "8 s", "29 min", "2 h 5 min".
pub fn span(d: Duration) -> String {
    let secs = d.as_secs();
    if secs < 60 {
        format!("{secs} s")
    } else if secs < 3600 {
        format!("{} min", secs / 60)
    } else if secs % 3600 < 60 {
        format!("{} h", secs / 3600)
    } else {
        format!("{} h {} min", secs / 3600, secs / 60 % 60)
    }
}

/// A long span in words: "8 s", "29 min", "2 h 5 min", "5 d 18 h".
pub fn days(d: Duration) -> String {
    let secs = d.as_secs();
    if secs < 86_400 {
        span(d)
    } else if secs % 86_400 < 3600 {
        format!("{} d", secs / 86_400)
    } else {
        format!("{} d {} h", secs / 86_400, secs / 3600 % 24)
    }
}

/// Steady growth of a process, in a line: "handles +6,000/h for 29 min
/// (1,000 → 3,900)".
pub fn leak(l: &anabolic_core::growth::Leak) -> String {
    use anabolic_core::growth::Metric;
    let amount = |v: f64| match l.metric {
        Metric::Memory => bytes(v.max(0.0) as u64),
        _ => count(v.max(0.0) as u64),
    };
    format!(
        "{} +{}/h for {} ({} → {})",
        l.metric.label(),
        amount(l.per_hour),
        span(l.span),
        amount(l.from),
        amount(l.to)
    )
}

/// 100 ns units (FILETIME deltas, CPU times) as h:mm:ss.fff.
pub fn cpu_time(hundred_ns: u64) -> String {
    let ms = hundred_ns / 10_000;
    let (h, m, s, ms) = (ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000);
    format!("{h}:{m:02}:{s:02}.{ms:03}")
}

pub fn millis(d: Duration) -> String {
    format!("{:.1} ms", d.as_secs_f64() * 1000.0)
}

/// An account without its domain, as Task Manager shows it: `SYSTEM`, not
/// `NT AUTHORITY\SYSTEM`. The details pane keeps the whole name.
pub fn account(user: &str) -> &str {
    user.rsplit_once('\\').map_or(user, |(_, name)| name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accounts_lose_their_domain() {
        assert_eq!(account(r"DESKTOP-1\alice"), "alice");
        assert_eq!(account(r"NT AUTHORITY\LOCAL SERVICE"), "LOCAL SERVICE");
        assert_eq!(account("S-1-5-18"), "S-1-5-18");
    }

    #[test]
    fn formats() {
        assert_eq!(bytes(512), "512 B");
        assert_eq!(bytes(1536), "1.50 KB");
        assert_eq!(bytes(150 * 1024 * 1024), "150 MB");
        assert_eq!(count(1234567), "1,234,567");
        assert_eq!(count(999), "999");
        assert_eq!(cpu(0.0), "");
        assert_eq!(cpu(0.004), "< 0.01");
        assert_eq!(cpu(12.345), "12.35");
        assert_eq!(cpu_time(36_610_000_000 + 1_230_000), "1:01:01.123");
        assert_eq!(duration(Duration::from_secs(90061)), "1d 01:01:01");
    }
}
