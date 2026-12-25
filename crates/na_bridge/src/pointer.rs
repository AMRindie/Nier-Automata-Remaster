//! The mouse, for the remaster's own menus and mods' panels: read straight
//! from Windows, whatever the game does with it.
//!
//! The game reads its mouse through DirectInput, and only when it wants
//! to: with its world paused it may not ask at all. So the remaster keeps
//! its own watch: a low-level mouse hook (`WH_MOUSE_LL`) on a thread of its
//! own, which sees every move, button and wheel notch before any window
//! does, and lets them all pass on.
//!
//! **Where the input goes** is decided in one place, [`set_ui`]: while F1,
//! F2 or a mod that took the input is up, the input is the remaster's (the
//! game is kept from it, [`crate::input::block`]), our pointer is drawn and
//! moved by the mouse, and Windows' cursor is kept in the middle of the
//! game's window so that it never runs into a screen's edge or clicks
//! another window. Otherwise everything is the game's and nothing here
//! moves.

use std::sync::atomic::{AtomicI32, AtomicI64, AtomicIsize, Ordering};
use std::sync::Once;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetClientRect, GetForegroundWindow, GetMessageW, SetCursorPos, SetWindowsHookExW, MSG, MSLLHOOKSTRUCT, WH_MOUSE_LL, WM_MOUSEMOVE, WM_MOUSEWHEEL,
};

static START: Once = Once::new();
/// Where the cursor was at the last move seen (screen pixels).
static LAST: [AtomicI32; 2] = [AtomicI32::new(i32::MIN), AtomicI32::new(i32::MIN)];
/// Moved and wheel turned (in Windows' 120ths of a notch) since [`take`].
static MOVED: [AtomicI64; 3] = [AtomicI64::new(0), AtomicI64::new(0), AtomicI64::new(0)];
/// The game's window: only the mouse over it while it is in front counts.
static WINDOW: AtomicIsize = AtomicIsize::new(0);

/// Starts the watch, once.
pub fn start() {
    START.call_once(|| {
        let _ = std::thread::Builder::new().name("na-mouse".into()).spawn(|| unsafe {
            match SetWindowsHookExW(WH_MOUSE_LL, Some(hook), None, 0) {
                Ok(_) => log!("pointer: watching the mouse"),
                Err(e) => {
                    log!("pointer: couldn't watch the mouse ({e}); no pointer in the menus");
                    return;
                }
            }
            // A low-level hook is called through this thread's messages.
            let mut message = MSG::default();
            while GetMessageW(&mut message, None, 0, 0).as_bool() {}
        });
    });
}

unsafe extern "system" fn hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && lparam.0 != 0 {
        let event = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        let ours = { GetForegroundWindow().0 as isize == WINDOW.load(Ordering::Relaxed) && WINDOW.load(Ordering::Relaxed) != 0 };
        match wparam.0 as u32 {
            WM_MOUSEMOVE => {
                let (x, y) = (event.pt.x, event.pt.y);
                let (was_x, was_y) = (LAST[0].swap(x, Ordering::Relaxed), LAST[1].swap(y, Ordering::Relaxed));
                if ours && was_x != i32::MIN {
                    MOVED[0].fetch_add((x - was_x) as i64, Ordering::Relaxed);
                    MOVED[1].fetch_add((y - was_y) as i64, Ordering::Relaxed);
                }
            }
            WM_MOUSEWHEEL if ours => {
                MOVED[2].fetch_add(((event.mouseData >> 16) as i16) as i64, Ordering::Relaxed);
            }
            _ => {}
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// The mouse's movement (pixels) and wheel (notches) since the last call.
pub fn take() -> (f32, f32, f32) {
    let dx = MOVED[0].swap(0, Ordering::Relaxed) as f32;
    let dy = MOVED[1].swap(0, Ordering::Relaxed) as f32;
    let wheel = MOVED[2].swap(0, Ordering::Relaxed) as f32 / 120.0;
    (dx, dy, wheel)
}

/// Says whether the input is the remaster's (a menu or a mod has it) and
/// which window is the game's. While it is, Windows' cursor is held in the
/// middle of the game's window.
pub fn set_ui(ui: bool, window: HWND) {
    WINDOW.store(window.0 as isize, Ordering::Relaxed);
    if !ui || window.0.is_null() || unsafe { GetForegroundWindow() } != window {
        return;
    }
    let mut client = RECT::default();
    if unsafe { GetClientRect(window, &mut client) }.is_err() {
        return;
    }
    let mut middle = POINT { x: (client.right - client.left) / 2, y: (client.bottom - client.top) / 2 };
    if unsafe { ClientToScreen(window, &mut middle) }.as_bool() {
        // (The hook sees no move for this: it isn't the mouse's.)
        LAST[0].store(middle.x, Ordering::Relaxed);
        LAST[1].store(middle.y, Ordering::Relaxed);
        let _ = unsafe { SetCursorPos(middle.x, middle.y) };
    }
}
