//! The frame's light, in real photometric units ([`SkyState`],
//! `compose_sky`).
//!
//! One input, where the sun and moon are, becomes every light level the frame
//! needs: the sun's illuminance (reddened by the air mass it crosses), the
//! sky's, the sky's luminance, and the pre-exposure scale. Nothing is a
//! hand-fitted ramp, so dawn, noon and dusk agree with each other.
//!
//! Values handed to shaders are PRE-EXPOSED: multiplied by
//! [`SkyState::pre_exposure`] so a fully lit surface lands near 1.0 in the
//! half-float target at any hour. Auto-exposure divides it back out to meter
//! absolute luminance, so the final picture doesn't depend on it.

use crate::photometry as ph;
use glam::Vec3;

/// The sun's true angular radius. Enlarged, it
/// only looks like a sticker; the aureole is what makes a sun read.
pub const SUN_ANGULAR_RADIUS: f32 = ph::SUN_TRUE_ANGULAR_RADIUS;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SkyState {
    /// True unit direction toward the sun (may point below the horizon).
    pub sun_dir: Vec3,
    pub moon_dir: Vec3,
    /// 0 = night, 1 = full day. A description, not a lighting term.
    pub day: f32,
    /// Direction of the active light: the sun by day, the moon at night.
    pub light_dir: Vec3,
    /// The active light's illuminance, pre-exposed (RGB carries the spectrum).
    pub light_color: Vec3,
    /// The sky's illuminance on a horizontal surface, pre-exposed.
    pub ambient: f32,
    /// Average sky luminance (cd/m²), pre-exposed.
    pub sky_luminance: f32,
    /// The scale every light value above was multiplied by.
    pub pre_exposure: f32,
    /// Total illuminance in real lux, before pre-exposure.
    pub illuminance_lux: f32,
    /// The sun's own illuminance (scalar, pre-exposed), for its disc.
    pub sun_illuminance: f32,
    pub sun_radius_rad: f32,
    /// Shadow-map gate: 0 when no light is strong enough to cast.
    pub shadow_strength: f32,
}

impl SkyState {
    /// A sun held at one direction (no clock), through the same physics.
    pub fn studio(sun_dir: Vec3) -> SkyState {
        compose_sky(sun_dir.normalize(), -sun_dir.normalize(), 1.0)
    }
}

fn smooth(lo: f32, hi: f32, x: f32) -> f32 {
    let t = ((x - lo) / (hi - lo)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Every light level from the sun and moon directions. `sun_visible` is the
/// share of the sun's disc not covered by the moon (1 outside an eclipse).
pub fn compose_sky(sun_dir: Vec3, moon_dir: Vec3, sun_visible: f32) -> SkyState {
    let visible = sun_visible.clamp(0.0, 1.0);
    let elev = sun_dir.y;

    let sun_lux = ph::sun_illuminance(elev).map(|c| c * visible);
    let moon_lux = ph::moon_illuminance(moon_dir.y, sun_dir.dot(moon_dir));
    let corona = ph::corona_strength(visible) * smooth(-0.02, 0.05, elev);
    let sky_lux = ph::sky_illuminance_eclipsed(elev, moon_lux, visible, corona);

    let sun_e = ph::luminance(sun_lux);
    let moon_e = ph::luminance(moon_lux);
    let sky_e = ph::luminance(sky_lux);

    // The sun outshines the moon by five orders of magnitude whenever it's up,
    // so the handover lands where the sun's beam is extinguished.
    let sun_wins = sun_e >= moon_e;
    let (light_dir, light_lux, direct_e) =
        if sun_wins { (sun_dir, sun_lux, sun_e) } else { (moon_dir, moon_lux, moon_e) };

    let total_e = (direct_e + sky_e).max(1e-5);
    let pre_exposure = 1.0 / total_e;
    let sky_lum = ph::luminance(ph::sky_luminance(sky_lux));
    let shadow_strength = if sun_wins { smooth(0.005, 0.06, elev) } else { (moon_e / 0.06).clamp(0.0, 1.0) };

    SkyState {
        sun_dir,
        moon_dir,
        day: smooth(-0.03, 0.10, elev),
        light_dir,
        light_color: Vec3::from(light_lux) * pre_exposure,
        ambient: sky_e * pre_exposure,
        sky_luminance: sky_lum * pre_exposure,
        pre_exposure,
        illuminance_lux: total_e,
        sun_illuminance: sun_e * pre_exposure,
        sun_radius_rad: SUN_ANGULAR_RADIUS,
        shadow_strength,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noon_is_bright_and_pre_exposed_near_one() {
        let s = SkyState::studio(Vec3::new(0.2, 0.95, 0.1));
        assert!(s.illuminance_lux > 50_000.0, "{}", s.illuminance_lux);
        // Sun plus sky, pre-exposed, sums to ~1 by construction.
        let lit = ph::luminance(s.light_color.to_array()) + s.ambient;
        assert!((lit - 1.0).abs() < 0.05, "{lit}");
        assert!(s.shadow_strength > 0.99);
    }

    #[test]
    fn low_sun_is_redder_than_high_sun() {
        let high = SkyState::studio(Vec3::new(0.0, 0.9, 0.43));
        let low = SkyState::studio(Vec3::new(0.0, 0.08, 0.99));
        let ratio = |s: &SkyState| s.light_color.x / s.light_color.z;
        assert!(ratio(&low) > ratio(&high));
    }
}
