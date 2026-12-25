// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! The program in front: whose window has the foreground, and whether that
//! window covers its whole monitor (a game, full screen or borderless).
//! Window manager queries only; the program is not asked anything.

use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GA_ROOT, GWL_STYLE, GetAncestor, GetClassNameW, GetForegroundWindow, GetWindowLongW,
    GetWindowRect, GetWindowThreadProcessId, InternalGetWindowText, WS_CAPTION, WS_MAXIMIZE,
    WindowFromPoint,
};

use crate::util::from_wide;

use super::*;

/// The desktop and the taskbar cover the screen too; they are not games.
fn shell(class: &str) -> bool {
    matches!(
        class,
        "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
    )
}

/// A window fills its monitor as a game does: it covers all of it, and is
/// not an ordinary maximized window, which covers the monitor too where the
/// taskbar hides itself. A game without borders has no title bar; a
/// maximized program has one.
fn fills(window: &RECT, monitor: &RECT, style: u32) -> bool {
    let covers = window.left <= monitor.left
        && window.top <= monitor.top
        && window.right >= monitor.right
        && window.bottom >= monitor.bottom;
    let maximized = style & WS_MAXIMIZE.0 != 0 && style & WS_CAPTION.0 == WS_CAPTION.0;
    covers && !maximized
}

/// Whose window is at a point of the screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowAt {
    pub pid: u32,
    /// The title of the top-level window it is part of.
    pub title: String,
}

/// The window at a point of the screen, in pixels. The window itself is
/// asked for its process, not the top-level one around it: a Store app's
/// frame belongs to ApplicationFrameHost, the page inside it to the app.
/// The window manager answers; no message goes to the window, so one that
/// has stopped answering is found like any other.
pub fn window_at(x: i32, y: i32) -> Option<WindowAt> {
    unsafe {
        let hwnd = WindowFromPoint(POINT { x, y });
        if hwnd.0.is_null() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return None;
        }
        let root = GetAncestor(hwnd, GA_ROOT);
        let titled = if root.0.is_null() { hwnd } else { root };
        let mut title = [0u16; 256];
        let n = InternalGetWindowText(titled, &mut title).max(0) as usize;
        Some(WindowAt {
            pid,
            title: from_wide(&title[..n.min(title.len())]),
        })
    }
}

pub fn front() -> Option<Front> {
    // Debug builds, for the tests on a desktop that is not shown (nothing
    // is in front there): ANABOLIC_TEST_FRONT names a file that holds the
    // pid of the game "in front", or nothing.
    #[cfg(debug_assertions)]
    if let Some(path) = std::env::var_os("ANABOLIC_TEST_FRONT") {
        let pid = std::fs::read_to_string(path).ok()?.trim().parse().ok()?;
        return Some(Front {
            pid,
            fullscreen: true,
        });
    }
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() {
            return None;
        }
        let mut class = [0u16; 64];
        let n = GetClassNameW(hwnd, &mut class) as usize;
        if shell(&from_wide(&class[..n])) {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return None;
        }
        let mut window = RECT::default();
        GetWindowRect(hwnd, &mut window).ok()?;
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        let fullscreen =
            GetMonitorInfoW(monitor, &mut info).as_bool() && fills(&window, &info.rcMonitor, style);
        Some(Front { pid, fullscreen })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn a_maximized_window_is_not_a_game_though_it_covers_the_screen() {
        let monitor = rect(0, 0, 2560, 1440);
        let popup = 0x8000_0000u32;
        let overlapped = WS_CAPTION.0 | 0x0004_0000;
        // Full screen, or a window without borders the size of the monitor.
        assert!(fills(&rect(0, 0, 2560, 1440), &monitor, popup));
        // Maximized where the taskbar hides itself: over the edges all
        // round, and still a program's ordinary window.
        assert!(!fills(
            &rect(-8, -8, 2568, 1448),
            &monitor,
            overlapped | WS_MAXIMIZE.0
        ));
        // Maximized above a taskbar: does not reach the bottom.
        assert!(!fills(
            &rect(-8, -8, 2568, 1400),
            &monitor,
            overlapped | WS_MAXIMIZE.0
        ));
        // A game that calls its borderless window maximized is still one.
        assert!(fills(
            &rect(0, 0, 2560, 1440),
            &monitor,
            popup | WS_MAXIMIZE.0
        ));
        // A window on the second monitor does not fill the first.
        assert!(!fills(&rect(2560, 0, 5120, 1440), &monitor, popup));
    }

    #[test]
    fn no_window_is_found_off_every_screen() {
        assert_eq!(window_at(i32::MIN / 2, i32::MIN / 2), None);
    }

    /// Whatever is in front on the desktop the tests run on; nothing where
    /// there is none. Window manager queries only.
    #[test]
    fn the_window_in_front_is_read() {
        match front() {
            Some(front) => {
                assert_ne!(front.pid, 0);
                println!(
                    "in front: pid {}, fills its monitor: {}",
                    front.pid, front.fullscreen
                );
            }
            None => println!("nothing in front"),
        }
    }
}
