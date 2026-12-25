//! View-frustum culling: planes from any view-projection matrix (the main
//! camera's reversed-Z perspective or a shadow cascade's ortho box), tested
//! against world-space AABBs.

use glam::{Mat4, Vec3, Vec4};

/// Views culled each frame: the camera, then one per shadow cascade, then
/// the map that looks straight down ([`crate::shadow::Occlusion`]).
pub const VIEWS: usize = 3 + crate::shadow::MAX_CASCADES;
/// The look-down map's view.
pub const SKY_VIEW: usize = 1 + crate::shadow::MAX_CASCADES;
/// The sun's map of what bounces its light ([`crate::bounce`]).
pub const BOUNCE_VIEW: usize = 2 + crate::shadow::MAX_CASCADES;
pub const CAMERA_VIEW: usize = 0;

pub fn cascade_view(cascade: usize) -> usize {
    1 + cascade
}

#[derive(Debug, Clone, Copy)]
pub struct Frustum {
    /// (normal, distance) with inside where dot(n, p) + d >= 0.
    planes: [Vec4; 6],
    count: usize,
}

impl Frustum {
    /// Planes of the clip volume of `view_proj` (wgpu: -w..w in x/y, 0..w in
    /// z). `far` adds the z <= w plane; leave it off for an infinite
    /// reversed-Z projection, whose far plane is at infinity.
    pub fn from_matrix(view_proj: Mat4, far: bool) -> Frustum {
        let (r0, r1, r2, r3) = (view_proj.row(0), view_proj.row(1), view_proj.row(2), view_proj.row(3));
        let mut planes = [r3 + r0, r3 - r0, r3 + r1, r3 - r1, r2, r3 - r2];
        for p in &mut planes {
            *p /= p.truncate().length().max(1e-12);
        }
        Frustum { planes, count: if far { 6 } else { 5 } }
    }

    /// Whether the box `centre ± extent` is at least partly inside.
    pub fn intersects(&self, centre: Vec3, extent: Vec3) -> bool {
        self.planes[..self.count].iter().all(|p| {
            let n = p.truncate();
            n.dot(centre) + p.w + n.abs().dot(extent) >= 0.0
        })
    }
}

/// World-space centre and half-extent of a local AABB under `m`.
pub fn transform_aabb(m: &Mat4, min: Vec3, max: Vec3) -> (Vec3, Vec3) {
    let centre = (min + max) * 0.5;
    let extent = (max - min) * 0.5;
    let world_centre = m.transform_point3(centre);
    let abs = glam::Mat3::from_cols(m.x_axis.truncate().abs(), m.y_axis.truncate().abs(), m.z_axis.truncate().abs());
    (world_centre, abs * extent)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn perspective_frustum_keeps_ahead_and_drops_behind() {
        let view = Mat4::look_at_rh(Vec3::ZERO, Vec3::NEG_Z, Vec3::Y);
        let proj = Mat4::perspective_infinite_reverse_rh(1.0, 1.0, 0.1);
        let f = Frustum::from_matrix(proj * view, false);
        assert!(f.intersects(Vec3::new(0.0, 0.0, -50.0), Vec3::splat(1.0)));
        assert!(f.intersects(Vec3::new(0.0, 0.0, -1e6), Vec3::splat(1.0)), "no far plane");
        assert!(!f.intersects(Vec3::new(0.0, 0.0, 50.0), Vec3::splat(1.0)), "behind");
        assert!(!f.intersects(Vec3::new(500.0, 0.0, -50.0), Vec3::splat(1.0)), "far off to the side");
    }

    #[test]
    fn ortho_frustum_is_a_box() {
        let view = Mat4::look_at_rh(Vec3::new(0.0, 100.0, 0.0), Vec3::ZERO, Vec3::Z);
        let proj = Mat4::orthographic_rh(-10.0, 10.0, -10.0, 10.0, 1.0, 200.0);
        let f = Frustum::from_matrix(proj * view, true);
        assert!(f.intersects(Vec3::ZERO, Vec3::splat(1.0)));
        assert!(!f.intersects(Vec3::new(30.0, 0.0, 0.0), Vec3::splat(1.0)));
        assert!(!f.intersects(Vec3::new(0.0, -500.0, 0.0), Vec3::splat(1.0)), "beyond far");
    }

    #[test]
    fn rotated_aabb_grows() {
        let m = Mat4::from_rotation_y(std::f32::consts::FRAC_PI_4);
        let (c, e) = transform_aabb(&m, Vec3::splat(-1.0), Vec3::splat(1.0));
        assert!(c.length() < 1e-6);
        assert!((e.x - 2f32.sqrt()).abs() < 1e-5 && (e.y - 1.0).abs() < 1e-5);
    }
}
