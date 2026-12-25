//! "What touches this?": a hardware data breakpoint on every thread of the
//! game, for the memory scanner ([`crate::scan`]'s `watch`). Each time the
//! watched bytes are written (or read and written), the CPU stops just after
//! the instruction and our vectored handler notes where it was, with the
//! registers and callers of the first time, and lets it go on. Nothing is allocated or
//! locked in the handler: [`HITS`] is a fixed table of atomics.
//!
//! The address the handler gives (`rip`) is the instruction AFTER the one
//! that touched the bytes (data breakpoints trap after).

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use windows::Win32::Foundation::{CloseHandle, EXCEPTION_SINGLE_STEP};
use windows::Win32::System::Diagnostics::Debug::{AddVectoredExceptionHandler, GetThreadContext, RtlLookupFunctionEntry, RtlVirtualUnwind, SetThreadContext, CONTEXT, CONTEXT_FLAGS, EXCEPTION_POINTERS, RTL_VIRTUAL_UNWIND_HANDLER_TYPE};
use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32};
use windows::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId, OpenThread, ResumeThread, SuspendThread, THREAD_GET_CONTEXT, THREAD_SET_CONTEXT, THREAD_SUSPEND_RESUME};

/// `CONTEXT_DEBUG_REGISTERS` on x64.
const DEBUG_REGISTERS: CONTEXT_FLAGS = CONTEXT_FLAGS(0x0010_0010);
/// How many places one watch can tell apart.
const SLOTS: usize = 64;
/// Registers noted per place: rax rbx rcx rdx rsi rdi rbp rsp r8..r15, then
/// the low floats of xmm0..xmm7.
pub const REGS: usize = 24;
pub const REG_NAMES: [&str; REGS] = ["rax", "rbx", "rcx", "rdx", "rsi", "rdi", "rbp", "rsp", "r8", "r9", "r10", "r11", "r12", "r13", "r14", "r15", "xmm0", "xmm1", "xmm2", "xmm3", "xmm4", "xmm5", "xmm6", "xmm7"];

/// Callers noted per place (return addresses, nearest first).
pub const FRAMES: usize = 14;

struct Slot {
    rip: AtomicU64,
    count: AtomicU64,
    regs: [AtomicU64; REGS],
    frames: [AtomicU64; FRAMES],
}

#[allow(clippy::declare_interior_mutable_const)]
const EMPTY: Slot = Slot { rip: AtomicU64::new(0), count: AtomicU64::new(0), regs: [const { AtomicU64::new(0) }; REGS], frames: [const { AtomicU64::new(0) }; FRAMES] };
static HITS: [Slot; SLOTS] = [EMPTY; SLOTS];
static MISSED: AtomicU64 = AtomicU64::new(0);
static INSTALLED: AtomicBool = AtomicBool::new(false);
static WATCHED: AtomicUsize = AtomicUsize::new(0);

#[repr(C, align(16))]
struct Aligned(CONTEXT);

unsafe extern "system" fn handler(info: *mut EXCEPTION_POINTERS) -> i32 {
    const CONTINUE_EXECUTION: i32 = -1;
    const CONTINUE_SEARCH: i32 = 0;
    let info = unsafe { &*info };
    let record = unsafe { &*info.ExceptionRecord };
    if record.ExceptionCode != EXCEPTION_SINGLE_STEP {
        return CONTINUE_SEARCH;
    }
    let context = unsafe { &mut *info.ContextRecord };
    if context.Dr6 & 1 == 0 {
        return CONTINUE_SEARCH;
    }
    context.Dr6 = 0;
    let rip = context.Rip;
    for i in 0..SLOTS {
        let slot = &HITS[(rip as usize / 3 + i) % SLOTS];
        let held = slot.rip.load(Ordering::Relaxed);
        if held == rip {
            slot.count.fetch_add(1, Ordering::Relaxed);
            return CONTINUE_EXECUTION;
        }
        if held == 0 && slot.rip.compare_exchange(0, rip, Ordering::AcqRel, Ordering::Relaxed).is_ok() {
            let c = &*context;
            let floats = unsafe { &c.Anonymous.Anonymous };
            let xmm = [floats.Xmm0, floats.Xmm1, floats.Xmm2, floats.Xmm3, floats.Xmm4, floats.Xmm5, floats.Xmm6, floats.Xmm7];
            let gp = [c.Rax, c.Rbx, c.Rcx, c.Rdx, c.Rsi, c.Rdi, c.Rbp, c.Rsp, c.R8, c.R9, c.R10, c.R11, c.R12, c.R13, c.R14, c.R15];
            for (r, v) in gp.iter().chain(xmm.iter().map(|x| &x.Low)).enumerate() {
                slot.regs[r].store(*v, Ordering::Relaxed);
            }
            // Who called: unwound from a copy of the stopped context by
            // the images' unwind tables (a function without one is a leaf:
            // its return address is on top of the stack).
            let mut walk = Aligned(*c);
            for frame in slot.frames.iter() {
                let mut image = 0u64;
                let entry = unsafe { RtlLookupFunctionEntry(walk.0.Rip, &mut image, None) };
                if entry.is_null() {
                    let mut back = [0u8; 8];
                    if walk.0.Rsp == 0 || !crate::scan::read_into(walk.0.Rsp as usize, &mut back) {
                        break;
                    }
                    walk.0.Rip = u64::from_le_bytes(back);
                    walk.0.Rsp += 8;
                } else {
                    let (mut data, mut establisher) = (std::ptr::null_mut(), 0u64);
                    unsafe { RtlVirtualUnwind(RTL_VIRTUAL_UNWIND_HANDLER_TYPE(0), image, walk.0.Rip, entry, &mut walk.0, &mut data, &mut establisher, None) };
                }
                if walk.0.Rip == 0 {
                    break;
                }
                frame.store(walk.0.Rip, Ordering::Relaxed);
            }
            slot.count.fetch_add(1, Ordering::Relaxed);
            return CONTINUE_EXECUTION;
        }
    }
    MISSED.fetch_add(1, Ordering::Relaxed);
    CONTINUE_EXECUTION
}

/// Sets debug register 0 on every thread but this one to `at` (`len` 1, 2,
/// 4 or 8 bytes; `writes` only, or reads and writes), or clears it (`at`
/// 0). Gives how many threads took it.
pub fn set(at: usize, len: usize, writes: bool) -> Result<usize, String> {
    if at != 0 && at % len != 0 {
        return Err(format!("a {len}-byte watch must be {len}-aligned"));
    }
    if !INSTALLED.swap(true, Ordering::AcqRel) {
        unsafe { AddVectoredExceptionHandler(1, Some(handler)) };
    }
    if at != 0 {
        for slot in HITS.iter() {
            slot.rip.store(0, Ordering::Relaxed);
            slot.count.store(0, Ordering::Relaxed);
            for frame in slot.frames.iter() {
                frame.store(0, Ordering::Relaxed);
            }
        }
        MISSED.store(0, Ordering::Relaxed);
    }
    let size_bits: u64 = match len {
        1 => 0b00,
        2 => 0b01,
        8 => 0b10,
        _ => 0b11,
    };
    let rw_bits: u64 = if writes { 0b01 } else { 0b11 };
    let (me, process) = unsafe { (GetCurrentThreadId(), GetCurrentProcessId()) };
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) }.map_err(|e| e.to_string())?;
    let mut entry = THREADENTRY32 { dwSize: std::mem::size_of::<THREADENTRY32>() as u32, ..Default::default() };
    let mut set = 0;
    let mut more = unsafe { Thread32First(snapshot, &mut entry) }.is_ok();
    while more {
        if entry.th32OwnerProcessID == process && entry.th32ThreadID != me {
            if let Ok(thread) = unsafe { OpenThread(THREAD_GET_CONTEXT | THREAD_SET_CONTEXT | THREAD_SUSPEND_RESUME, false, entry.th32ThreadID) } {
                unsafe {
                    if SuspendThread(thread) != u32::MAX {
                        let mut context = Aligned(CONTEXT { ContextFlags: DEBUG_REGISTERS, ..Default::default() });
                        if GetThreadContext(thread, &mut context.0).is_ok() {
                            let c = &mut context.0;
                            c.Dr0 = at as u64;
                            c.Dr7 &= !(0b11 | (0b1111 << 16));
                            if at != 0 {
                                c.Dr7 |= 1 | (rw_bits << 16) | (size_bits << 18);
                            }
                            c.ContextFlags = DEBUG_REGISTERS;
                            if SetThreadContext(thread, &context.0).is_ok() {
                                set += 1;
                            }
                        }
                        ResumeThread(thread);
                    }
                    let _ = CloseHandle(thread);
                }
            }
        }
        more = unsafe { Thread32Next(snapshot, &mut entry) }.is_ok();
    }
    unsafe {
        let _ = CloseHandle(snapshot);
    }
    WATCHED.store(at, Ordering::Relaxed);
    Ok(set)
}

pub fn watched() -> usize {
    WATCHED.load(Ordering::Relaxed)
}

/// The places seen so far: (rip after the instruction, count, registers),
/// most hits first, and how many hits found no free slot.
pub fn hits() -> (Vec<(u64, u64, [u64; REGS], [u64; FRAMES])>, u64) {
    let mut found: Vec<_> = HITS
        .iter()
        .filter(|slot| slot.rip.load(Ordering::Acquire) != 0)
        .map(|slot| (slot.rip.load(Ordering::Relaxed), slot.count.load(Ordering::Relaxed), std::array::from_fn(|r| slot.regs[r].load(Ordering::Relaxed)), std::array::from_fn(|f| slot.frames[f].load(Ordering::Relaxed))))
        .collect();
    found.sort_by(|a, b| b.1.cmp(&a.1));
    (found, MISSED.load(Ordering::Relaxed))
}
