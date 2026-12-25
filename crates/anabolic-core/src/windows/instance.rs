// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! One Anabolic per session. The first instance creates a named event and
//! waits on it; a later one (a second double-click, a shortcut clicked
//! while the first is still starting) signals it and exits, and the first
//! brings its window to the front.
//!
//! The event is created before anything else happens at startup, so two
//! instances starting together cannot both miss each other the way a search
//! for an existing window could.

use std::sync::atomic::{AtomicIsize, Ordering};
use std::thread;
use std::time::Duration;

use windows::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HLOCAL, HWND, LPARAM, LocalFree, WAIT_OBJECT_0,
};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::System::Threading::{
    CreateEventW, INFINITE, OpenProcess, PROCESS_SYNCHRONIZE, SetEvent, WaitForSingleObject,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GW_OWNER, GetForegroundWindow, GetWindow, GetWindowThreadProcessId,
    InternalGetWindowText, IsIconic, IsWindowVisible, SW_RESTORE, SW_SHOW, SetForegroundWindow,
    ShowWindow, SwitchToThisWindow,
};
use windows::core::{BOOL, PCWSTR, w};

use crate::util::{OwnedHandle, wide};

use super::*;

/// The named event the first instance waits on.
pub type Activation = OwnedHandle;

pub const ACTIVATE_EVENT: &str = r"Local\Anabolic-Activate";

/// Anyone signed in may signal it (a second start may run unelevated while
/// the first runs elevated), and the low integrity label lets a medium
/// integrity process write to an object a high one created.
const SECURITY: PCWSTR = w!("D:(A;;0x1F0003;;;AU)(A;;0x1F0003;;;SY)S:(ML;;NW;;;LW)");

/// Becomes the session's Anabolic, or hands over to the one already running.
pub fn claim() -> Claim {
    claim_named(ACTIVATE_EVENT)
}

fn claim_named(name: &str) -> Claim {
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    let have_descriptor = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            SECURITY,
            SDDL_REVISION_1,
            &mut descriptor,
            None,
        )
    }
    .is_ok();
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: false.into(),
    };
    let name = wide(name);
    let created = unsafe {
        CreateEventW(
            have_descriptor.then_some(&attributes as *const _),
            false,
            false,
            PCWSTR(name.as_ptr()),
        )
    };
    let existed = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    if have_descriptor {
        unsafe {
            let _ = LocalFree(Some(HLOCAL(descriptor.0)));
        }
    }
    match created {
        Ok(handle) if existed => {
            unsafe {
                let _ = SetEvent(handle);
            }
            drop(OwnedHandle(handle));
            Claim::Running
        }
        Ok(handle) => Claim::First(OwnedHandle(handle)),
        Err(_) => Claim::Unavailable,
    }
}

/// Waits up to `timeout` for process `pid` to exit: the instance that
/// started us elevated and is closing to make room.
pub fn await_exit(pid: u32, timeout: Duration) {
    if let Ok(process) = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) } {
        let process = OwnedHandle(process);
        unsafe {
            WaitForSingleObject(process.raw(), timeout.as_millis() as u32);
        }
    }
}

/// Runs `on_activate` on a thread of its own every time another instance
/// asks for this one.
pub fn serve(event: OwnedHandle, on_activate: impl Fn() + Send + 'static) {
    // Stays open as long as the process: it is what makes this instance the
    // one the others find.
    let raw = event.raw().0 as usize;
    std::mem::forget(event);
    let spawned = thread::Builder::new()
        .name("anabolic-activate".into())
        .spawn(move || {
            let handle = HANDLE(raw as *mut _);
            while unsafe { WaitForSingleObject(handle, INFINITE) } == WAIT_OBJECT_0 {
                on_activate();
            }
        });
    if let Err(e) = spawned {
        eprintln!("anabolic: no activation thread: {e}");
    }
}

/// Restores and raises this process' main window. Waits a few seconds for
/// it when the request came while the window was still being created.
pub fn bring_to_front() -> bool {
    for _ in 0..50 {
        if let Some(hwnd) = own_window() {
            // Called up during a full-screen game: open beside it, on
            // another monitor, rather than over it. Before anything else,
            // while the game is still the foreground window.
            if let Some(game) = crate::placement::fullscreen_monitor() {
                crate::placement::avoid(hwnd, game);
            }
            crate::placement::rescue(hwnd);
            unsafe {
                if IsIconic(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                } else if !IsWindowVisible(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_SHOW);
                }
                // The hotkey, the tray icon or a second start gave us the
                // right to take the foreground; if that did not reach us,
                // do what Alt+Tab does.
                if !SetForegroundWindow(hwnd).as_bool() || GetForegroundWindow() != hwnd {
                    SwitchToThisWindow(hwnd, true);
                }
            }
            return true;
        }
        thread::sleep(Duration::from_millis(100));
    }
    false
}

/// Paints the title bar dark, in `caption` and `border` (0xRRGGBB), so it
/// belongs to the window instead of sitting on it in Windows' light gray.
/// The colors need Windows 11; the dark mode works on Windows 10 too.
/// Returns false while the window does not exist yet.
pub fn style_title_bar(caption: u32, border: u32) -> bool {
    use windows::Win32::Graphics::Dwm::{
        DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
        DwmSetWindowAttribute,
    };
    let Some(hwnd) = own_window() else {
        return false;
    };
    // COLORREF is 0x00BBGGRR.
    let colorref = |rgb: u32| ((rgb & 0xFF) << 16) | (rgb & 0xFF00) | ((rgb >> 16) & 0xFF);
    let dark: u32 = 1;
    let caption = colorref(caption);
    let border = colorref(border);
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&raw const dark).cast(),
            4,
        );
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_CAPTION_COLOR, (&raw const caption).cast(), 4);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_BORDER_COLOR, (&raw const border).cast(), 4);
    }
    true
}

/// This process' top-level "Anabolic…" window. Found once and kept: the
/// window lives as long as the program, and the UI asks every two seconds.
///
/// Never waits for another thread. The titles are read where Windows
/// keeps them: GetWindowText asks a window of this process itself, with a
/// message, and waits for as long as that window's thread is busy. The
/// notification icon's is, for as long as Explorer does not answer it, and
/// the UI thread stood still with it.
pub fn own_window() -> Option<HWND> {
    static FOUND: AtomicIsize = AtomicIsize::new(0);
    struct Search {
        pid: u32,
        found: Option<HWND>,
    }
    unsafe extern "system" fn visit(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let search = unsafe { &mut *(lparam.0 as *mut Search) };
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if pid != search.pid || unsafe { GetWindow(hwnd, GW_OWNER) }.is_ok_and(|o| !o.is_invalid())
        {
            return BOOL(1);
        }
        let mut title = [0u16; 64];
        let len = unsafe { InternalGetWindowText(hwnd, &mut title) }.max(0) as usize;
        if !String::from_utf16_lossy(&title[..len]).starts_with("Anabolic") {
            return BOOL(1);
        }
        search.found = Some(hwnd);
        BOOL(0)
    }
    let mut search = Search {
        pid: std::process::id(),
        found: None,
    };
    // Still there and still ours: a handle is given out again once its
    // window is gone.
    let kept = HWND(FOUND.load(Ordering::Relaxed) as *mut _);
    let mut owner = 0u32;
    if !kept.is_invalid()
        && unsafe { GetWindowThreadProcessId(kept, Some(&mut owner)) } != 0
        && owner == search.pid
    {
        return Some(kept);
    }
    let _ = unsafe { EnumWindows(Some(visit), LPARAM(&raw mut search as isize)) };
    FOUND.store(search.found.map_or(0, |h| h.0 as isize), Ordering::Relaxed);
    search.found
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn second_claim_signals_the_first() {
        let name = format!(r"Local\Anabolic-Activate-test-{}", std::process::id());
        let Claim::First(event) = claim_named(&name) else {
            panic!("the first claim should own the event");
        };
        let (tx, rx) = mpsc::channel();
        serve(event, move || {
            let _ = tx.send(());
        });
        assert!(matches!(claim_named(&name), Claim::Running));
        rx.recv_timeout(Duration::from_secs(2))
            .expect("the first instance was not signalled");
        // And again: the event resets itself.
        assert!(matches!(claim_named(&name), Claim::Running));
        rx.recv_timeout(Duration::from_secs(2))
            .expect("the second signal was lost");
    }

    #[test]
    fn finds_its_window_without_waiting_for_the_thread_that_owns_it() {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_OVERLAPPED,
        };
        // A window of a thread that answers no message, as the notification
        // icon's does not while Explorer hangs.
        let (made, made_rx) = mpsc::channel();
        let (done, done_rx) = mpsc::channel::<()>();
        let owner = thread::spawn(move || unsafe {
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("Anabolic (a test's window)"),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                None,
                None,
                None,
                None,
            )
            .expect("a window");
            made.send(hwnd.0 as isize).unwrap();
            let _ = done_rx.recv();
            let _ = DestroyWindow(hwnd);
        });
        let hwnd = made_rx.recv().unwrap();
        let (found, found_rx) = mpsc::channel();
        thread::spawn(move || {
            let _ = found.send(own_window().map(|h| h.0 as isize));
        });
        let found = found_rx.recv_timeout(Duration::from_secs(3));
        drop(done);
        owner.join().unwrap();
        assert_eq!(found, Ok(Some(hwnd)), "waited for the window's thread");
        // Gone: the handle kept is not handed out again.
        assert_ne!(own_window().map(|h| h.0 as isize), Some(hwnd));
    }
}
