// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! The notification area icon. With its window closed Anabolic keeps
//! running (the history is recorded, rules applied); the icon brings the
//! window back or quits. A thread of its own owns a hidden window that
//! receives the icon's clicks, so they work while the UI thread sleeps.
//!
//! That thread is also the only one that talks to the taskbar. A
//! Shell_NotifyIcon call waits for Explorer's answer for as long as
//! Explorer takes: against a taskbar that did not answer for 20 seconds,
//! one call came back after 19.6. Made from the UI thread, as they once
//! were, such calls froze the window whenever Explorer hung. The UI thread
//! now leaves what it wants shown (`Asks`) and goes on.

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use eframe::egui;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDIBits,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIIF_INFO, NIIF_RESPECT_QUIET_TIME,
    NIIF_WARNING, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION, NOTIFYICON_VERSION_4,
    NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, ChangeWindowMessageFilterEx, CreateIconIndirect, CreatePopupMenu, CreateWindowExW,
    DefWindowProcW, DestroyIcon, DestroyMenu, DispatchMessageW, GWLP_USERDATA, GetCursorPos,
    GetIconInfo, GetMessageW, GetSystemMetrics, GetWindowLongPtrW, HICON, ICONINFO, IMAGE_ICON,
    KillTimer, LR_DEFAULTCOLOR, LoadImageW, MF_SEPARATOR, MF_STRING, MSG, MSGFLT_ALLOW,
    PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SM_CXSMICON,
    SM_CYSMICON, SetForegroundWindow, SetMenuDefaultItem, SetTimer, SetWindowLongPtrW,
    TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage,
    WINDOW_EX_STYLE, WM_APP, WM_CLOSE, WM_CONTEXTMENU, WM_DESTROY, WM_LBUTTONUP, WM_NULL, WM_TIMER,
    WNDCLASSW, WS_OVERLAPPED,
};
use windows::core::{PCWSTR, w};

pub enum TrayEvent {
    /// The window was brought back.
    Open,
    Quit,
}

pub struct Tray {
    hwnd: isize,
    events: Receiver<TrayEvent>,
    /// The icon is in the notification area (see `present`).
    present: Arc<AtomicBool>,
    asks: Arc<Asks>,
    /// The icon's size in pixels: the meter's levels are counted in them.
    size: usize,
    /// What was asked for last: the same is not asked for again.
    meter_asked: Cell<Option<Level>>,
    tip_asked: RefCell<String>,
}

/// The meter's level and whether it is the hot colour; None: the plain logo.
type Level = Option<(usize, bool)>;

/// What the UI thread wants the icon to show, left here for the icon's
/// thread. The newest meter and text replace the ones before: a taskbar
/// that was long in answering finds one thing to do afterwards, not a
/// queue of them.
#[derive(Default)]
struct Asks {
    wanted: Mutex<Wanted>,
    /// A WM_ASKED is on its way to the icon's window.
    posted: AtomicBool,
}

#[derive(Default)]
struct Wanted {
    meter: Option<Level>,
    tip: Option<String>,
    notes: Vec<Note>,
}

struct Note {
    title: String,
    text: String,
    warning: bool,
}

impl Wanted {
    fn note(&mut self, note: Note) {
        // Kept for a taskbar that does not answer: the oldest give way.
        if self.notes.len() >= MAX_NOTES {
            self.notes.remove(0);
        }
        self.notes.push(note);
    }
}

/// The CPU meter drawn into the icon (see `meter`), kept by the icon's
/// thread.
struct Meter {
    /// The logo's pixels at the icon's size, RGBA; empty when unreadable.
    logo: Vec<u8>,
    size: usize,
    want: Level,
    /// What the icon shows.
    shown: Level,
    /// The icon drawn last, destroyed once replaced.
    icon: HICON,
}

const WM_TRAY: u32 = WM_APP + 1;
/// The UI thread has left something in `Asks`.
const WM_ASKED: u32 = WM_APP + 2;
/// Notifications kept while the taskbar does not answer.
const MAX_NOTES: usize = 4;
const ICON_ID: u32 = 1;
const OPEN: usize = 1;
const QUIT: usize = 2;
/// Enter on the focused icon (NIN_SELECT | NINF_KEY).
const NIN_KEYSELECT: u32 = 0x401;
/// A click on one of the icon's notifications.
const NIN_BALLOONUSERCLICK: u32 = 0x405;
/// While the icon is not in the notification area, it is tried again this
/// often.
const RETRY: usize = 1;
const RETRY_MS: u32 = 2000;

struct State {
    events: Sender<TrayEvent>,
    ctx: egui::Context,
    icon: HICON,
    /// Sent to every top-level window when Explorer (re)starts: the icon
    /// has to be added again.
    taskbar_created: u32,
    present: Arc<AtomicBool>,
    asks: Arc<Asks>,
    meter: RefCell<Meter>,
    /// The text set last, set again on an icon added anew.
    tip: RefCell<String>,
}

/// Copies `text` into a fixed, nul-terminated buffer, cut to fit.
fn fill(dst: &mut [u16], text: &str) {
    let n = dst.len() - 1;
    let mut i = 0;
    for c in text.encode_utf16().take(n) {
        dst[i] = c;
        i += 1;
    }
    dst[i] = 0;
}

/// A 32-bit DIB section header, top-down.
fn dib_header(size: i32) -> BITMAPINFO {
    BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size,
            biHeight: -size,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    }
}

/// The executable's icon at `size` pixels, RGBA.
fn logo_pixels(size: i32) -> Option<Vec<u8>> {
    unsafe {
        let module = GetModuleHandleW(None).ok()?;
        let icon = LoadImageW(
            Some(module.into()),
            PCWSTR(std::ptr::without_provenance(1)),
            IMAGE_ICON,
            size,
            size,
            LR_DEFAULTCOLOR,
        )
        .ok()?;
        let icon = HICON(icon.0);
        let pixels = icon_pixels(icon, size);
        let _ = DestroyIcon(icon);
        pixels
    }
}

/// An icon's pixels, RGBA, `size` square.
fn icon_pixels(icon: HICON, size: i32) -> Option<Vec<u8>> {
    unsafe {
        let mut info = ICONINFO::default();
        GetIconInfo(icon, &mut info).ok()?;
        let dc = CreateCompatibleDC(None);
        let mut header = dib_header(size);
        let mut pixels = vec![0u8; (size * size * 4) as usize];
        let lines = GetDIBits(
            dc,
            info.hbmColor,
            0,
            size as u32,
            Some(pixels.as_mut_ptr().cast()),
            &mut header,
            DIB_RGB_COLORS,
        );
        let _ = DeleteDC(dc);
        let _ = DeleteObject(info.hbmColor.into());
        let _ = DeleteObject(info.hbmMask.into());
        if lines == 0 {
            return None;
        }
        for px in pixels.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
        }
        // An icon drawn without alpha would come out invisible.
        if pixels.as_chunks::<4>().0.iter().all(|p| p[3] == 0) {
            for px in pixels.as_chunks_mut::<4>().0 {
                px[3] = 255;
            }
        }
        Some(pixels)
    }
}

/// An icon from RGBA pixels (straight alpha), `size` square.
fn icon_from(rgba: &[u8], size: i32) -> Option<HICON> {
    unsafe {
        let header = dib_header(size);
        let mut bits = std::ptr::null_mut();
        let color = CreateDIBSection(None, &header, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        let dst = std::slice::from_raw_parts_mut(bits.cast::<u8>(), rgba.len());
        for (d, s) in dst
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(rgba.as_chunks::<4>().0)
        {
            *d = [s[2], s[1], s[0], s[3]];
        }
        // The alpha says what shows; the mask has to be there all the same.
        let row = (size as usize).div_ceil(16) * 2;
        let zeros = vec![0u8; row * size as usize];
        let mask = CreateBitmap(size, size, 1, 1, Some(zeros.as_ptr().cast()));
        let info = ICONINFO {
            fIcon: true.into(),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask,
            hbmColor: color,
        };
        let icon = CreateIconIndirect(&info).ok();
        let _ = DeleteObject(color.into());
        let _ = DeleteObject(mask.into());
        icon
    }
}

fn data(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: ICON_ID,
        ..Default::default()
    }
}

fn add_icon(hwnd: HWND, icon: HICON) -> bool {
    let mut d = data(hwnd);
    d.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
    d.uCallbackMessage = WM_TRAY;
    d.hIcon = icon;
    fill(&mut d.szTip, "Anabolic");
    unsafe {
        // An add can fail while Explorer is too busy to answer in time and
        // still happen: then the icon is there to change.
        if !Shell_NotifyIconW(NIM_ADD, &d).as_bool() && !Shell_NotifyIconW(NIM_MODIFY, &d).as_bool()
        {
            return false;
        }
        d.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        let _ = Shell_NotifyIconW(NIM_SETVERSION, &d);
    }
    true
}

/// Puts the icon into the notification area, at the start and into one
/// made anew, or tries again in a moment when there is none yet.
fn put_back(hwnd: HWND, state: &State) {
    let added = add_icon(hwnd, state.icon);
    state.present.store(added, Ordering::Relaxed);
    unsafe {
        if added {
            let _ = KillTimer(Some(hwnd), RETRY);
        } else {
            SetTimer(Some(hwnd), RETRY, RETRY_MS, None);
        }
    }
    if added {
        // Added with the plain logo and name: the meter and the text follow.
        state.meter.borrow_mut().shown = None;
        show_meter(hwnd, state);
        let tip = state.tip.borrow().clone();
        if !tip.is_empty() {
            show_tip(hwnd, &tip);
        }
    }
    crate::repaint(&state.ctx);
}

/// Draws the meter wanted into the icon, unless it is what shows. Nothing
/// of `state` is borrowed while the taskbar is told: a message sent to
/// this window meanwhile comes in through `window_proc`, on this thread.
fn show_meter(hwnd: HWND, state: &State) {
    let (want, icon) = {
        let meter = state.meter.borrow();
        if meter.logo.is_empty() || meter.want == meter.shown {
            return;
        }
        let pixels = match meter.want {
            Some((level, hot)) => crate::meter::draw(&meter.logo, meter.size, level, hot),
            None => meter.logo.clone(),
        };
        let Some(icon) = icon_from(&pixels, meter.size as i32) else {
            return;
        };
        (meter.want, icon)
    };
    let mut d = data(hwnd);
    d.uFlags = NIF_ICON;
    d.hIcon = icon;
    let told = unsafe { Shell_NotifyIconW(NIM_MODIFY, &d) }.as_bool();
    // Not told (no taskbar just now): what shows is still the one before.
    let spare = if told {
        let mut meter = state.meter.borrow_mut();
        meter.shown = want;
        std::mem::replace(&mut meter.icon, icon)
    } else {
        icon
    };
    if !spare.is_invalid() {
        unsafe {
            let _ = DestroyIcon(spare);
        }
    }
}

/// The text shown when the pointer rests on the icon.
fn show_tip(hwnd: HWND, text: &str) {
    let mut d = data(hwnd);
    d.uFlags = NIF_TIP | NIF_SHOWTIP;
    fill(&mut d.szTip, text);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &d);
    }
}

/// Carries out what the UI thread has asked for since the last time.
fn serve(hwnd: HWND, state: &State) {
    // First: whatever is asked from here on posts again.
    state.asks.posted.store(false, Ordering::SeqCst);
    let wanted = std::mem::take(&mut *state.asks.wanted.lock().unwrap_or_else(|e| e.into_inner()));
    if let Some(level) = wanted.meter {
        state.meter.borrow_mut().want = level;
        show_meter(hwnd, state);
    }
    if let Some(tip) = wanted.tip {
        show_tip(hwnd, &tip);
        *state.tip.borrow_mut() = tip;
    }
    for note in wanted.notes {
        let mut d = data(hwnd);
        d.uFlags = NIF_INFO;
        fill(&mut d.szInfoTitle, &note.title);
        fill(&mut d.szInfo, &note.text);
        d.dwInfoFlags = if note.warning {
            NIIF_WARNING
        } else {
            NIIF_INFO
        } | NIIF_RESPECT_QUIET_TIME;
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &d);
        }
    }
}

fn open(state: &State) {
    crate::come_forward(&state.ctx);
    let _ = state.events.send(TrayEvent::Open);
}

fn menu(hwnd: HWND, state: &State) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        let _ = AppendMenuW(menu, MF_STRING, OPEN, w!("Open Anabolic"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, QUIT, w!("Quit Anabolic"));
        let _ = SetMenuDefaultItem(menu, OPEN as u32, 0);
        let mut at = POINT::default();
        let _ = GetCursorPos(&mut at);
        // Without this the menu does not close when clicked away from.
        let _ = SetForegroundWindow(hwnd);
        let chosen = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY,
            at.x,
            at.y,
            None,
            hwnd,
            None,
        );
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        match chosen.0 as usize {
            OPEN => open(state),
            QUIT => {
                let _ = state.events.send(TrayEvent::Quit);
                crate::repaint(&state.ctx);
            }
            _ => {}
        }
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let state = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const State;
    if state.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let state = unsafe { &*state };
    match msg {
        WM_TRAY => {
            // Version 4: the event is in the low word of lParam.
            match (lparam.0 & 0xFFFF) as u32 {
                WM_LBUTTONUP | NIN_KEYSELECT | NIN_BALLOONUSERCLICK => open(state),
                WM_CONTEXTMENU => menu(hwnd, state),
                _ => {}
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &data(hwnd));
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        WM_ASKED => {
            serve(hwnd, state);
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == RETRY => {
            put_back(hwnd, state);
            LRESULT(0)
        }
        m if m == state.taskbar_created => {
            put_back(hwnd, state);
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

impl Tray {
    /// Puts the icon in the notification area, now or as soon as there is
    /// one: started as Windows signs in, Anabolic can be there before
    /// Explorer has its taskbar. Until then, and with no Explorer on this
    /// desktop, `present` is false and closing the window must not hide it.
    /// None when the icon's window could not be made.
    pub fn start(ctx: egui::Context) -> Option<Tray> {
        let (events, rx) = mpsc::channel();
        let (ready, ready_rx) = mpsc::channel::<Option<isize>>();
        let present = Arc::new(AtomicBool::new(false));
        let present_too = present.clone();
        let asks = Arc::new(Asks::default());
        let asks_too = asks.clone();
        let size = unsafe { GetSystemMetrics(SM_CXSMICON) };
        let spawned = std::thread::Builder::new()
            .name("anabolic-tray".into())
            .spawn(move || unsafe {
                let Ok(module) = GetModuleHandleW(None) else {
                    let _ = ready.send(None);
                    return;
                };
                let instance = module.into();
                let class = w!("AnabolicNotifyIcon");
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(window_proc),
                    hInstance: instance,
                    lpszClassName: class,
                    ..Default::default()
                };
                // Fails harmlessly when a previous icon registered it.
                RegisterClassW(&wc);
                // No title: the window search for Anabolic's own window
                // looks for one starting with "Anabolic".
                let Ok(hwnd) = CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    class,
                    w!(""),
                    WS_OVERLAPPED,
                    0,
                    0,
                    0,
                    0,
                    None,
                    None,
                    Some(instance),
                    None,
                ) else {
                    let _ = ready.send(None);
                    return;
                };
                // The icon embedded in the executable (resource 1), small size.
                let icon = LoadImageW(
                    Some(instance),
                    // MAKEINTRESOURCE(1): an id, not an address.
                    PCWSTR(std::ptr::without_provenance(1)),
                    IMAGE_ICON,
                    GetSystemMetrics(SM_CXSMICON),
                    GetSystemMetrics(SM_CYSMICON),
                    LR_DEFAULTCOLOR,
                )
                .map(|h| HICON(h.0))
                .unwrap_or_default();
                let taskbar_created = RegisterWindowMessageW(w!("TaskbarCreated"));
                // Explorer runs unelevated, and Windows keeps its messages
                // from an elevated Anabolic's windows unless they take them.
                let _ = ChangeWindowMessageFilterEx(hwnd, taskbar_created, MSGFLT_ALLOW, None);
                let state = Box::into_raw(Box::new(State {
                    events,
                    ctx,
                    icon,
                    taskbar_created,
                    present: present_too,
                    asks: asks_too,
                    meter: RefCell::new(Meter {
                        logo: logo_pixels(size).unwrap_or_default(),
                        size: size.max(0) as usize,
                        want: None,
                        shown: None,
                        icon: HICON::default(),
                    }),
                    tip: RefCell::new(String::new()),
                }));
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as isize);
                // Before the icon is asked for: the UI thread waits for this,
                // and must not wait for a taskbar that is slow to answer.
                let _ = ready.send(Some(hwnd.0 as isize));
                put_back(hwnd, &*state);
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let state = Box::from_raw(state);
                let drawn = state.meter.borrow().icon;
                if !drawn.is_invalid() {
                    let _ = DestroyIcon(drawn);
                }
            });
        if spawned.is_err() {
            return None;
        }
        let hwnd = ready_rx.recv_timeout(Duration::from_secs(3)).ok()??;
        Some(Tray {
            hwnd,
            events: rx,
            present,
            asks,
            size: size.max(0) as usize,
            meter_asked: Cell::new(None),
            tip_asked: RefCell::new(String::new()),
        })
    }

    /// The icon is in the notification area: a closed window can be
    /// brought back from it, and its notifications are seen.
    pub fn present(&self) -> bool {
        self.present.load(Ordering::Relaxed)
    }

    /// Leaves something for the icon's thread to show, and tells it. Never
    /// waits for it: it may itself be waiting for the taskbar.
    fn ask(&self, set: impl FnOnce(&mut Wanted)) {
        set(&mut self.asks.wanted.lock().unwrap_or_else(|e| e.into_inner()));
        if !self.asks.posted.swap(true, Ordering::SeqCst)
            && unsafe { PostMessageW(Some(self.hwnd()), WM_ASKED, WPARAM(0), LPARAM(0)) }.is_err()
        {
            self.asks.posted.store(false, Ordering::SeqCst);
        }
    }

    /// The CPU meter at `cpu` percent, or the plain logo for None. Redrawn
    /// only when the bar moves a step.
    pub fn cpu(&self, cpu: Option<f32>) {
        let want = cpu.map(|c| (crate::meter::level(c, self.size), c >= 90.0));
        if self.meter_asked.replace(Some(want)) != Some(want) {
            self.ask(|w| w.meter = Some(want));
        }
    }

    fn hwnd(&self) -> HWND {
        HWND(self.hwnd as *mut _)
    }

    pub fn events(&self) -> impl Iterator<Item = TrayEvent> + '_ {
        self.events.try_iter()
    }

    /// The text shown when the pointer rests on the icon.
    pub fn tip(&self, text: &str) {
        if *self.tip_asked.borrow() == text {
            return;
        }
        text.clone_into(&mut self.tip_asked.borrow_mut());
        self.ask(|w| w.tip = Some(text.to_string()));
    }

    /// A notification from the icon; quiet while Windows' focus assist is.
    pub fn notify(&self, title: &str, text: &str, warning: bool) {
        self.ask(|w| {
            w.note(Note {
                title: title.to_string(),
                text: text.to_string(),
                warning,
            });
        });
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        // The thread removes the icon and ends with its window.
        unsafe {
            let _ = PostMessageW(Some(self.hwnd()), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_meter_icon_shows_what_was_drawn() {
        let size = 16;
        // A half-transparent orange square for the logo.
        let logo: Vec<u8> = (0..size * size).flat_map(|_| [255, 106, 61, 128]).collect();
        let drawn = crate::meter::draw(&logo, size, 8, false);
        let icon = icon_from(&drawn, size as i32).expect("an icon");
        let back = icon_pixels(icon, size as i32).expect("its pixels");
        unsafe {
            let _ = DestroyIcon(icon);
        }
        assert_eq!(back, drawn);
    }

    #[test]
    fn what_is_left_for_a_slow_taskbar_stays_small() {
        let mut wanted = Wanted::default();
        for n in 0..10 {
            // What the UI thread does on each change, while nobody takes it.
            wanted.meter = Some(Some((n, false)));
            wanted.tip = Some(format!("CPU {n} %"));
            wanted.note(Note {
                title: format!("alert {n}"),
                text: String::new(),
                warning: true,
            });
        }
        assert_eq!(wanted.meter, Some(Some((9, false))));
        assert_eq!(wanted.tip.as_deref(), Some("CPU 9 %"));
        let titles: Vec<&str> = wanted.notes.iter().map(|n| n.title.as_str()).collect();
        assert_eq!(titles, ["alert 6", "alert 7", "alert 8", "alert 9"]);
    }
}
