//! Orbit camera for looking at one asset. Y-up, right-handed, reversed-Z
//! with an infinite far plane (depth clears to 0, compares Greater).

use glam::{Mat4, Vec3};

#[derive(Debug, Clone, Copy)]
pub struct OrbitCamera {
    pub target: Vec3,
    pub distance: f32,
    /// Radians around +Y. 0 looks down -Z.
    pub yaw: f32,
    /// Radians, positive looks down on the target.
    pub pitch: f32,
    pub fov_y: f32,
    pub near: f32,
}

impl Default for OrbitCamera {
    fn default() -> Self {
        OrbitCamera { target: Vec3::ZERO, distance: 3.0, yaw: 0.0, pitch: 0.1, fov_y: 35f32.to_radians(), near: 0.01 }
    }
}

impl OrbitCamera {
    pub fn eye(&self) -> Vec3 {
        let (sy, cy) = self.yaw.sin_cos();
        let (sp, cp) = self.pitch.sin_cos();
        self.target + Vec3::new(sy * cp, sp, cy * cp) * self.distance
    }

    pub fn view(&self) -> Mat4 {
        Mat4::look_at_rh(self.eye(), self.target, Vec3::Y)
    }

    pub fn projection(&self, aspect: f32) -> Mat4 {
        Mat4::perspective_infinite_reverse_rh(self.fov_y, aspect, self.near)
    }

    pub fn view_projection(&self, aspect: f32) -> Mat4 {
        self.projection(aspect) * self.view()
    }

    pub fn orbit(&mut self, d_yaw: f32, d_pitch: f32) {
        self.yaw += d_yaw;
        self.pitch = (self.pitch + d_pitch).clamp(-1.55, 1.55);
    }

    /// Moves the target in the view plane by a fraction of the distance.
    pub fn pan(&mut self, dx: f32, dy: f32) {
        let forward = (self.target - self.eye()).normalize();
        let right = forward.cross(Vec3::Y).normalize();
        let up = right.cross(forward);
        self.target += (right * -dx + up * dy) * self.distance;
    }

    /// Turns the view around the eye (first-person look) instead of
    /// orbiting the target.
    pub fn look(&mut self, d_yaw: f32, d_pitch: f32) {
        let eye = self.eye();
        self.orbit(d_yaw, d_pitch);
        self.target += eye - self.eye();
    }

    /// Moves eye and target together: `right`, `up` (world Y) and `forward`
    /// along the view, in world units.
    pub fn fly(&mut self, right: f32, up: f32, forward: f32) {
        let ahead = (self.target - self.eye()).normalize();
        let side = ahead.cross(Vec3::Y).normalize();
        self.target += side * right + Vec3::Y * up + ahead * forward;
    }

    pub fn zoom(&mut self, factor: f32) {
        self.distance = (self.distance * factor).max(self.near * 4.0);
    }

    /// Centers on a bounding box and backs off until it fits the view.
    pub fn frame(&mut self, min: Vec3, max: Vec3) {
        self.target = (min + max) * 0.5;
        let radius = ((max - min) * 0.5).length().max(0.01);
        self.distance = radius / (self.fov_y * 0.5).sin() * 1.05;
        self.near = (radius * 0.002).max(0.001);
    }
}
