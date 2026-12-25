//! The `dinput8.dll` half. The game imports exactly one function from
//! DINPUT8.dll, `DirectInput8Create`, so a DLL of that name beside the
//! executable is loaded into the process at startup. Every export here
//! forwards to the real system DLL, loaded by full path on first use (never
//! under the loader lock).

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::sync::OnceLock;
use windows::core::{GUID, HRESULT, PCSTR, PCWSTR};
use windows::Win32::Foundation::{E_FAIL, HINSTANCE, HMODULE};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;

/// The real `System32\dinput8.dll`, as a raw module handle; or, where the
/// installer found another mod's `dinput8.dll` in the game's folder and
/// moved it to the pack's `chain` folder, that one, which goes on to the
/// real one itself: both mods then run.
fn real() -> Option<HMODULE> {
    static REAL: OnceLock<usize> = OnceLock::new();
    let handle = *REAL.get_or_init(|| unsafe {
        if let Some(chained) = crate::config::pack_dir().map(|pack| pack.join("chain").join("dinput8.dll")).filter(|path| path.is_file()) {
            let wide: Vec<u16> = chained.as_os_str().encode_wide().chain([0]).collect();
            match LoadLibraryW(PCWSTR(wide.as_ptr())) {
                Ok(module) => {
                    log!("loaded another mod's dinput8.dll from {}", chained.display());
                    return module.0 as usize;
                }
                Err(e) => log!("couldn't load another mod's dinput8.dll from {}: {e}", chained.display()),
            }
        }
        let mut dir = [0u16; 260];
        let len = GetSystemDirectoryW(Some(&mut dir)) as usize;
        let mut path: Vec<u16> = dir[..len].to_vec();
        path.extend("\\dinput8.dll\0".encode_utf16());
        match LoadLibraryW(PCWSTR(path.as_ptr())) {
            Ok(module) => module.0 as usize,
            Err(e) => {
                log!("couldn't load the system dinput8.dll: {e}");
                0
            }
        }
    });
    (handle != 0).then_some(HMODULE(handle as *mut c_void))
}

unsafe fn real_fn(name: PCSTR) -> Option<unsafe extern "system" fn() -> isize> {
    GetProcAddress(real()?, name)
}

#[no_mangle]
pub unsafe extern "system" fn DirectInput8Create(
    instance: HINSTANCE,
    version: u32,
    riid: *const GUID,
    out: *mut *mut c_void,
    outer: *mut c_void,
) -> HRESULT {
    type Real = unsafe extern "system" fn(HINSTANCE, u32, *const GUID, *mut *mut c_void, *mut c_void) -> HRESULT;
    match real_fn(windows::core::s!("DirectInput8Create")) {
        Some(f) => {
            let result = std::mem::transmute::<_, Real>(f)(instance, version, riid, out, outer);
            // The game's devices are made from this object: the menu needs
            // to know them, to keep the game from them while it is open.
            if result.is_ok() && !out.is_null() && std::env::var_os("NA_BRIDGE_DISABLE").is_none() {
                crate::input::direct_input_created(*out);
            }
            result
        }
        None => E_FAIL,
    }
}

#[no_mangle]
pub unsafe extern "system" fn DllCanUnloadNow() -> HRESULT {
    type Real = unsafe extern "system" fn() -> HRESULT;
    match real_fn(windows::core::s!("DllCanUnloadNow")) {
        Some(f) => std::mem::transmute::<_, Real>(f)(),
        // S_FALSE: don't unload.
        None => HRESULT(1),
    }
}

#[no_mangle]
pub unsafe extern "system" fn DllGetClassObject(class: *const GUID, riid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    type Real = unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut c_void) -> HRESULT;
    match real_fn(windows::core::s!("DllGetClassObject")) {
        Some(f) => std::mem::transmute::<_, Real>(f)(class, riid, out),
        None => E_FAIL,
    }
}

#[no_mangle]
pub unsafe extern "system" fn DllRegisterServer() -> HRESULT {
    type Real = unsafe extern "system" fn() -> HRESULT;
    match real_fn(windows::core::s!("DllRegisterServer")) {
        Some(f) => std::mem::transmute::<_, Real>(f)(),
        None => E_FAIL,
    }
}

#[no_mangle]
pub unsafe extern "system" fn DllUnregisterServer() -> HRESULT {
    type Real = unsafe extern "system" fn() -> HRESULT;
    match real_fn(windows::core::s!("DllUnregisterServer")) {
        Some(f) => std::mem::transmute::<_, Real>(f)(),
        None => E_FAIL,
    }
}
