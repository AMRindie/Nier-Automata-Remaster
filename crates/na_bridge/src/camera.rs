//! The game's camera, for mods: where it is, and putting it elsewhere (a
//! photo mode's free camera).
//!
//! Where it is comes from the view the game drew the last frame with
//! ([`seen`], from the scene reader). Putting it elsewhere writes the
//! game's own camera, three copies of it in the exe's globals (found
//! 2026-11-15 with the memory scanner, Steam build of July 2021): its
//! position, the point it looks at, its up direction and its field of view.
//! It is written at every `Present` while a mod asks, so the game's next
//! frame is drawn from it. With the world paused the game's camera doesn't
//! move by itself; with it going, the game's own camera pulls back towards
//! where it wants to be.
//!
//! Before the first write the copy is checked against the view (it must be
//! where the camera was drawn from): another build of the game, with the
//! camera elsewhere, gets no free camera, and the log says so.

use glam::{Mat4, Vec3};
use na_script::Pose;
use std::sync::Mutex;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;

/// The three copies: position, point looked at, up, then the distance to
/// the point looked at and the field of view (radians, top to bottom).
const COPIES: [(usize, usize, usize, usize, usize); 3] = [
    (0x1020BC0, 0x1020BD0, 0x1020BE0, 0x1020C00, 0x1020C54),
    (0x1020CA0, 0x1020CB0, 0x1020CD0, 0x1020CE4, 0x1020CE8),
    (0x1020CF0, 0x1020D00, 0x1020D20, 0x1020D34, 0x1020D38),
];

struct State {
    /// The view last drawn: position, ahead, up, field of view (radians).
    seen: Option<(Vec3, Vec3, Vec3, f32)>,
    wanted: Option<Pose>,
    /// Whether the game's copy was found where the view was: checked once.
    checked: Option<bool>,
}

static STATE: Mutex<State> = Mutex::new(State { seen: None, wanted: None, checked: None });

/// The view a frame was drawn with (the game's matrices, row-major).
pub fn seen(inverse_view: &[f32; 16], projection: &[f32; 16]) {
    let to_world = Mat4::from_cols_array(inverse_view).transpose();
    let at = to_world.w_axis.truncate();
    let ahead = -to_world.z_axis.truncate().normalize_or_zero();
    let up = to_world.y_axis.truncate().normalize_or_zero();
    let fov = 2.0 * (1.0 / projection[5].abs().max(1e-6)).atan();
    if let Ok(mut state) = STATE.try_lock() {
        state.seen = Some((at, ahead, up, fov));
    }
}

/// The camera as it was drawn last.
pub fn current() -> Option<Pose> {
    let (at, ahead, up, fov) = STATE.lock().ok()?.seen?;
    let yaw = ahead.x.atan2(ahead.z).to_degrees();
    let pitch = ahead.y.clamp(-1.0, 1.0).asin().to_degrees();
    let (right0, up0) = level_axes(ahead);
    let roll = up.dot(right0).atan2(up.dot(up0)).to_degrees();
    Some(Pose { x: at.x as f64, y: at.y as f64, z: at.z as f64, yaw: yaw as f64, pitch: pitch as f64, roll: roll as f64, fov: fov.to_degrees() as f64 })
}

/// Right and up of a camera looking `ahead` with no roll.
fn level_axes(ahead: Vec3) -> (Vec3, Vec3) {
    let right = ahead.cross(Vec3::Y).try_normalize().unwrap_or(Vec3::X);
    (right, right.cross(ahead).normalize_or_zero())
}

/// Puts the camera where a mod asks, or gives it back to the game.
pub fn set(pose: Option<Pose>) {
    if let Ok(mut state) = STATE.lock() {
        if state.wanted.is_some() && pose.is_none() {
            log!("camera: given back to the game");
        }
        state.wanted = pose;
    }
}

/// At `Present`: writes the camera asked for into the game's.
pub fn each_frame() {
    let Ok(mut state) = STATE.lock() else { return };
    let Some(pose) = state.wanted else { return };
    let base = unsafe { GetModuleHandleW(None).map(|module| module.0 as usize).unwrap_or(0) };
    if base == 0 {
        return;
    }
    let read = |at: usize| unsafe { ((base + at) as *const [f32; 3]).read_unaligned() };
    if state.checked.is_none() {
        let Some((seen_at, ..)) = state.seen else { return };
        let found = COPIES.iter().all(|copy| (Vec3::from(read(copy.0)) - seen_at).length() < 2.0);
        state.checked = Some(found);
        if found {
            log!("camera: the game's camera found; mods may move it");
        } else {
            log!("camera: the game's camera isn't where this build was expected to keep it ({:?} against the view's {seen_at:?}); no free camera", read(COPIES[0].0));
        }
    }
    if state.checked != Some(true) {
        return;
    }
    let at = Vec3::new(pose.x as f32, pose.y as f32, pose.z as f32);
    let (yaw, pitch, roll) = (pose.yaw.to_radians() as f32, pose.pitch.to_radians() as f32, pose.roll.to_radians() as f32);
    let ahead = Vec3::new(yaw.sin() * pitch.cos(), pitch.sin(), yaw.cos() * pitch.cos());
    let (right0, up0) = level_axes(ahead);
    let up = up0 * roll.cos() + right0 * roll.sin();
    let fov = (pose.fov as f32).to_radians();
    for (position, target, up_at, distance, fov_at) in COPIES {
        let distance = unsafe { ((base + distance) as *const f32).read_unaligned() };
        let distance = if distance.is_finite() && distance > 0.1 { distance } else { 4.0 };
        unsafe {
            ((base + position) as *mut [f32; 3]).write_unaligned(at.to_array());
            ((base + target) as *mut [f32; 3]).write_unaligned((at + ahead * distance).to_array());
            ((base + up_at) as *mut [f32; 3]).write_unaligned(up.to_array());
            ((base + fov_at) as *mut f32).write_unaligned(fov);
        }
    }
}
