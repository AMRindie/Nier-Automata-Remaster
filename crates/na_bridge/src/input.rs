//! The game's keyboard, mouse and controller, for the in-game menu.
//!
//! The menu ([`crate::menu`]) is worked with the same keys and buttons the
//! game is, so while it is open the game mustn't see them: a press that
//! moves the menu's selection would also swing a sword. The bridge is the
//! game's `dinput8.dll`, which puts it in the right place to do that.
//!
//! * **DirectInput.** The game's one call into this DLL, `DirectInput8Create`
//!   ([`crate::proxy`]), hands back the object every device is made from.
//!   Its `CreateDevice` is detoured to learn which device is the keyboard
//!   and which the mouse, and the devices' `GetDeviceState` and
//!   `GetDeviceData` are detoured to blank what they return while the menu
//!   is open.
//! * **XInput.** `XInputGetState` is detoured the same way: the pad reads as
//!   untouched to the game while the menu is open.
//! * **Raw input.** `GetRawInputData` and `GetRawInputBuffer` likewise give
//!   nothing.
//!
//! The menu itself doesn't depend on any of that: it reads the keyboard with
//! `GetAsyncKeyState` and the pad with the un-detoured `XInputGetState`
//! ([`poll`]), which work however the game reads its input.
//!
//! Which of the three the game actually uses is logged once, after it has
//! been running a little while.

use crate::hook::Hook;
use na_menu::Held;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use windows::core::{s, w, GUID, HRESULT};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;

/// `IDirectInput8::CreateDevice`, and the `IDirectInputDevice8` methods.
const SLOT_CREATE_DEVICE: usize = 3;
const SLOT_GET_DEVICE_STATE: usize = 9;
const SLOT_GET_DEVICE_DATA: usize = 10;
const SLOT_SET_COOPERATIVE_LEVEL: usize = 13;

const GUID_SYS_MOUSE: GUID = GUID::from_u128(0x6f1d2b60_d5a0_11cf_bfc7_444553540000);
const GUID_SYS_KEYBOARD: GUID = GUID::from_u128(0x6f1d2b61_d5a0_11cf_bfc7_444553540000);

static CREATE_DEVICE: Hook = Hook::new();
static GET_DEVICE_STATE: Hook = Hook::new();
static GET_DEVICE_DATA: Hook = Hook::new();
static SET_COOPERATIVE_LEVEL: Hook = Hook::new();
static XINPUT_GET_STATE: Hook = Hook::new();
static GET_RAW_INPUT_DATA: Hook = Hook::new();
static GET_RAW_INPUT_BUFFER: Hook = Hook::new();

/// True while the menu is open: the game is to see no input.
static BLOCKED: AtomicBool = AtomicBool::new(false);
/// The game's DirectInput keyboard and mouse devices, once made.
static KEYBOARD: AtomicUsize = AtomicUsize::new(0);
static MOUSE: AtomicUsize = AtomicUsize::new(0);
/// How often the game has asked each source for input: keyboard state,
/// mouse state, other device state, buffered device data, XInput, raw input.
static ASKED: [AtomicU32; 6] = [const { AtomicU32::new(0) }; 6];

/// Which mouse buttons are down: left, right, middle.
pub fn mouse_buttons() -> (bool, bool, bool) {
    let key = |code: i32| unsafe { GetAsyncKeyState(code) } as u16 & 0x8000 != 0;
    (key(0x01), key(0x02), key(0x04))
}

/// Says whether the game is to be kept from its input.
pub fn block(blocked: bool) {
    BLOCKED.store(blocked, Ordering::Relaxed);
}

type CreateDeviceFn = unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void, *mut c_void) -> HRESULT;
type GetDeviceStateFn = unsafe extern "system" fn(*mut c_void, u32, *mut c_void) -> HRESULT;
type GetDeviceDataFn = unsafe extern "system" fn(*mut c_void, u32, *mut c_void, *mut u32, u32) -> HRESULT;
type SetCooperativeLevelFn = unsafe extern "system" fn(*mut c_void, *mut c_void, u32) -> HRESULT;

/// Called with the object `DirectInput8Create` gave the game.
pub unsafe fn direct_input_created(direct_input: *mut c_void) {
    if direct_input.is_null() {
        return;
    }
    let vtable = *(direct_input as *const *const usize);
    match CREATE_DEVICE.attach(vtable.add(SLOT_CREATE_DEVICE).read(), create_device_hook as *const ()) {
        Ok(_) => log!("input: the game opened DirectInput"),
        Err(e) => log!("input: couldn't watch DirectInput's devices: {e:#}"),
    }
}

unsafe extern "system" fn create_device_hook(this: *mut c_void, guid: *const GUID, device: *mut *mut c_void, outer: *mut c_void) -> HRESULT {
    let original: CreateDeviceFn = std::mem::transmute(CREATE_DEVICE.original());
    let result = original(this, guid, device, outer);
    if result.is_ok() && !guid.is_null() && !device.is_null() && !(*device).is_null() {
        let (made, guid) = (*device, *guid);
        let what = if guid == GUID_SYS_KEYBOARD {
            KEYBOARD.store(made as usize, Ordering::Relaxed);
            "the keyboard"
        } else if guid == GUID_SYS_MOUSE {
            MOUSE.store(made as usize, Ordering::Relaxed);
            "the mouse"
        } else {
            "another device"
        };
        log!("input: the game made a DirectInput device for {what} ({guid:?})");
        // Every device shares one implementation of these.
        let vtable = *(made as *const *const usize);
        let attached = GET_DEVICE_STATE
            .attach(vtable.add(SLOT_GET_DEVICE_STATE).read(), get_device_state_hook as *const ())
            .and_then(|_| GET_DEVICE_DATA.attach(vtable.add(SLOT_GET_DEVICE_DATA).read(), get_device_data_hook as *const ()))
            .and_then(|_| SET_COOPERATIVE_LEVEL.attach(vtable.add(SLOT_SET_COOPERATIVE_LEVEL).read(), set_cooperative_level_hook as *const ()));
        if let Err(e) = attached {
            log!("input: couldn't watch the device: {e:#}");
        }
    }
    result
}

unsafe extern "system" fn set_cooperative_level_hook(this: *mut c_void, window: *mut c_void, flags: u32) -> HRESULT {
    let what = if this as usize == KEYBOARD.load(Ordering::Relaxed) {
        "the keyboard"
    } else if this as usize == MOUSE.load(Ordering::Relaxed) {
        "the mouse"
    } else {
        "another device"
    };
    // 1 exclusive, 2 non-exclusive, 4 foreground, 8 background, 16 no Windows key.
    log!("input: {what} is shared with Windows by flags {flags:#x}{}", if flags & 1 != 0 { " (exclusive)" } else { "" });
    let original: SetCooperativeLevelFn = std::mem::transmute(SET_COOPERATIVE_LEVEL.original());
    original(this, window, flags)
}

unsafe extern "system" fn get_device_state_hook(this: *mut c_void, bytes: u32, data: *mut c_void) -> HRESULT {
    let original: GetDeviceStateFn = std::mem::transmute(GET_DEVICE_STATE.original());
    let result = original(this, bytes, data);
    crate::pace::input_read();
    let which = if this as usize == KEYBOARD.load(Ordering::Relaxed) {
        0
    } else if this as usize == MOUSE.load(Ordering::Relaxed) {
        1
    } else {
        2
    };
    ASKED[which].fetch_add(1, Ordering::Relaxed);
    // Written down, or replaced by a recording's (`crate::record`).
    if result.is_ok() && !data.is_null() {
        match which {
            0 => crate::record::keyboard(data as *mut u8, bytes),
            1 => crate::record::mouse(data as *mut u8, bytes),
            _ => {}
        }
    }
    // A device the game has made nothing of is centred sticks and no
    // buttons only if it is all zeros, which a pad's state isn't: only the
    // keyboard and the mouse are blanked this way.
    if BLOCKED.load(Ordering::Relaxed) && which < 2 && result.is_ok() && !data.is_null() {
        std::ptr::write_bytes(data as *mut u8, 0, bytes as usize);
    }
    result
}

unsafe extern "system" fn get_device_data_hook(this: *mut c_void, object_bytes: u32, data: *mut c_void, count: *mut u32, flags: u32) -> HRESULT {
    let original: GetDeviceDataFn = std::mem::transmute(GET_DEVICE_DATA.original());
    let result = original(this, object_bytes, data, count, flags);
    crate::pace::input_read();
    ASKED[3].fetch_add(1, Ordering::Relaxed);
    // The events are taken off the device's queue all the same, and dropped.
    if BLOCKED.load(Ordering::Relaxed) && !count.is_null() {
        *count = 0;
    }
    result
}

/// `XINPUT_STATE`: a packet number, then the pad.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct PadState {
    packet: u32,
    buttons: u16,
    left_trigger: u8,
    right_trigger: u8,
    thumbs: [i16; 4],
}

type XInputGetStateFn = unsafe extern "system" fn(u32, *mut PadState) -> u32;

unsafe extern "system" fn xinput_get_state_hook(user: u32, state: *mut PadState) -> u32 {
    let original: XInputGetStateFn = std::mem::transmute(XINPUT_GET_STATE.original());
    let mut result = original(user, state);
    crate::pace::input_read();
    ASKED[4].fetch_add(1, Ordering::Relaxed);
    if let Some(replaced) = crate::record::pad(user, result, state as *mut [u8; 16]) {
        result = replaced;
    }
    if BLOCKED.load(Ordering::Relaxed) && result == 0 && !state.is_null() {
        // The packet number is kept, so the game sees a pad at rest.
        *state = PadState { packet: (*state).packet, ..Default::default() };
    }
    result
}

type GetRawInputDataFn = unsafe extern "system" fn(*mut c_void, u32, *mut c_void, *mut u32, u32) -> u32;
type GetRawInputBufferFn = unsafe extern "system" fn(*mut c_void, *mut u32, u32) -> u32;

unsafe extern "system" fn get_raw_input_data_hook(input: *mut c_void, command: u32, data: *mut c_void, size: *mut u32, header: u32) -> u32 {
    let original: GetRawInputDataFn = std::mem::transmute(GET_RAW_INPUT_DATA.original());
    crate::pace::input_read();
    ASKED[5].fetch_add(1, Ordering::Relaxed);
    if BLOCKED.load(Ordering::Relaxed) && !data.is_null() {
        // "Nothing copied": the caller has no event to act on.
        return 0;
    }
    original(input, command, data, size, header)
}

unsafe extern "system" fn get_raw_input_buffer_hook(data: *mut c_void, size: *mut u32, header: u32) -> u32 {
    let original: GetRawInputBufferFn = std::mem::transmute(GET_RAW_INPUT_BUFFER.original());
    let result = original(data, size, header);
    crate::pace::input_read();
    ASKED[5].fetch_add(1, Ordering::Relaxed);
    if BLOCKED.load(Ordering::Relaxed) && !data.is_null() {
        return 0;
    }
    result
}

/// Detours the input functions that aren't reached through DirectInput.
/// Called once, when the bridge installs its hooks.
pub unsafe fn install() {
    // Whichever XInput the game loaded; else the one Windows ships.
    let xinput = [w!("xinput1_3.dll"), w!("xinput1_4.dll"), w!("xinput9_1_0.dll")]
        .into_iter()
        .find_map(|name| GetModuleHandleW(name).ok())
        .or_else(|| LoadLibraryW(w!("xinput1_4.dll")).ok());
    if let Some(get_state) = xinput.and_then(|module| GetProcAddress(module, s!("XInputGetState"))) {
        if let Err(e) = XINPUT_GET_STATE.attach(get_state as usize, xinput_get_state_hook as *const ()) {
            log!("input: couldn't watch XInput: {e:#}");
        }
    }
    if let Ok(user32) = GetModuleHandleW(w!("user32.dll")) {
        for (name, hook, with) in [
            (s!("GetRawInputData"), &GET_RAW_INPUT_DATA, get_raw_input_data_hook as *const ()),
            (s!("GetRawInputBuffer"), &GET_RAW_INPUT_BUFFER, get_raw_input_buffer_hook as *const ()),
        ] {
            if let Some(function) = GetProcAddress(user32, name) {
                if let Err(e) = hook.attach(function as usize, with) {
                    log!("input: couldn't watch raw input: {e:#}");
                }
            }
        }
    }
}

/// Logs, once, which ways the game asks for input.
pub fn report_once() {
    static REPORTED: AtomicBool = AtomicBool::new(false);
    if REPORTED.swap(true, Ordering::Relaxed) {
        return;
    }
    let asked: Vec<u32> = ASKED.iter().map(|count| count.load(Ordering::Relaxed)).collect();
    log!(
        "input: so far the game has asked DirectInput for the keyboard's state {} times, the mouse's {}, another device's {}, and for buffered events {}; XInput {}; raw input {}",
        asked[0],
        asked[1],
        asked[2],
        asked[3],
        asked[4],
        asked[5]
    );
}

/// Virtual-key codes.
const VK_RETURN: i32 = 0x0d;
const VK_ESCAPE: i32 = 0x1b;
const VK_SPACE: i32 = 0x20;
const VK_LEFT: i32 = 0x25;
const VK_UP: i32 = 0x26;
const VK_RIGHT: i32 = 0x27;
const VK_DOWN: i32 = 0x28;
const VK_BACK: i32 = 0x08;
const VK_F1: i32 = 0x70;
const VK_F2: i32 = 0x71;
const VK_SHIFT: i32 = 0x10;
/// XInput buttons.
const PAD_UP: u16 = 0x0001;
const PAD_DOWN: u16 = 0x0002;
const PAD_LEFT: u16 = 0x0004;
const PAD_RIGHT: u16 = 0x0008;
const PAD_BACK: u16 = 0x0020;
const PAD_LEFT_THUMB: u16 = 0x0040;
const PAD_RIGHT_THUMB: u16 = 0x0080;
const PAD_LEFT_SHOULDER: u16 = 0x0100;
const PAD_RIGHT_SHOULDER: u16 = 0x0200;
const PAD_A: u16 = 0x1000;
const PAD_B: u16 = 0x2000;

const VK_F9: i32 = 0x78;

/// True once each time F9 goes down: a bookmark of the diagnostics run
/// ([`crate::diag`]). To be asked every frame, so that a key held down
/// counts once.
pub fn mark_pressed() -> bool {
    static HELD: AtomicBool = AtomicBool::new(false);
    let down = unsafe { GetAsyncKeyState(VK_F9) } as u16 & 0x8000 != 0;
    let before = HELD.swap(down, Ordering::Relaxed);
    down && !before
}

/// What is held now of the things that work the menu, read straight from
/// the keyboard and the first pad that answers. The menu opens with F1, or
/// on a pad with the left stick clicked while Back (View) is held: nothing
/// the game uses. The mods' menu likewise with F2, or the right stick.
/// Shift with up or down, or the pad's shoulder buttons, move a mod.
/// What works a mod's panel: the arrow keys (W A S D are a photo mode's
/// camera), Enter, Backspace, and the pad.
pub fn poll_panel() -> Held {
    let key = |code: i32| unsafe { GetAsyncKeyState(code) } as u16 & 0x8000 != 0;
    let mut pad = PadState::default();
    let pad_there = XINPUT_GET_STATE.original() != 0 && (0..4).any(|user| unsafe {
        let get: XInputGetStateFn = std::mem::transmute(XINPUT_GET_STATE.original());
        get(user, &mut pad) == 0
    });
    let button = |mask: u16| pad_there && pad.buttons & mask != 0;
    Held {
        up: key(VK_UP) || button(PAD_UP),
        down: key(VK_DOWN) || button(PAD_DOWN),
        left: key(VK_LEFT) || button(PAD_LEFT),
        right: key(VK_RIGHT) || button(PAD_RIGHT),
        accept: key(VK_RETURN) || button(PAD_A),
        back: key(VK_BACK) || button(PAD_B),
        ..Default::default()
    }
}

pub fn poll() -> Held {
    let key = |code: i32| unsafe { GetAsyncKeyState(code) } as u16 & 0x8000 != 0;
    let letter = |c: char| key(c as i32);
    let mut pad = PadState::default();
    let pad_there = XINPUT_GET_STATE.original() != 0 && (0..4).any(|user| unsafe {
        let get: XInputGetStateFn = std::mem::transmute(XINPUT_GET_STATE.original());
        get(user, &mut pad) == 0
    });
    let button = |mask: u16| pad_there && pad.buttons & mask != 0;
    let stick = |axis: usize, sign: i32| pad_there && pad.thumbs[axis] as i32 * sign > 16000;
    let shift = key(VK_SHIFT);
    let up = key(VK_UP) || letter('W');
    let down = key(VK_DOWN) || letter('S');
    Held {
        open: key(VK_F1) || (button(PAD_BACK) && button(PAD_LEFT_THUMB)),
        mods: key(VK_F2) || (button(PAD_BACK) && button(PAD_RIGHT_THUMB)),
        raise: (shift && up) || button(PAD_LEFT_SHOULDER),
        lower: (shift && down) || button(PAD_RIGHT_SHOULDER),
        up: (!shift && up) || button(PAD_UP) || stick(1, 1),
        down: (!shift && down) || button(PAD_DOWN) || stick(1, -1),
        left: key(VK_LEFT) || letter('A') || button(PAD_LEFT) || stick(0, -1),
        right: key(VK_RIGHT) || letter('D') || button(PAD_RIGHT) || stick(0, 1),
        accept: key(VK_RETURN) || key(VK_SPACE) || button(PAD_A),
        back: key(VK_ESCAPE) || key(VK_BACK) || button(PAD_B),
    }
}
