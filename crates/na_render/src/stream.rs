//! Which mips of the streamed textures ([`crate::texture::Streamed`]) what
//! is drawn reads.
//!
//! Every few frames, each placement of each model drawn tells its streamed
//! textures the sharpest mip any of their surfaces is read at from where
//! the eye is: the mip the sampler itself picks, from the most texels a
//! metre of the batch carries ([`crate::model::StreamUse`]) and the pixels a metre
//! covers at that distance, worked out so that it is never coarser than the
//! sampler's (the nearest point of each batch's bounds, the screen's corner
//! where a metre covers the most pixels, the mip bias) and then
//! [`MARGIN`] sharper still. The textures then keep that much on the GPU
//! ([`crate::texture::Streamer::settle`]).

use crate::model::{GpuModel, Instances};
use glam::{Mat4, Vec3};

/// How many mips sharper than the estimate are kept: one because an
/// anisotropic sampler divides the footprint's long axis by a whole number
/// of taps, which can read up to a mip sharper than its short axis alone
/// (a footprint 1.01 times as long as it is wide takes two taps, each half
/// as long); and half of one for what comes nearer between rounds.
const MARGIN: f32 = 1.5;

/// Pixels a metre covers at a metre from the eye, as textures are read,
/// where on the screen it is most: `height` the picture's in pixels (as
/// drawn), `projection` the camera's, `mip_bias` the bias textures are
/// read with.
///
/// Along a view ray a pinhole camera shows a metre at a distance `d` and an
/// angle `a` from the screen's centre over `f / (d cos^2 a)` pixels (`f` the
/// focal length in pixels). With anisotropic filtering the sampler picks
/// its mip by the footprint's shorter axis, which is that one: at the
/// screen's corner a texture is read up to a mip and a quarter sharper
/// than at its centre.
/// `None` for a projection that is no camera's (a frame without one: all
/// zeros, or a field of view of more than 160 degrees).
pub fn sharpness(height: u32, projection: &Mat4, mip_bias: f32) -> Option<f32> {
    let (sx, sy) = (projection.x_axis.x.abs(), projection.y_axis.y.abs());
    let widest = 1.0 / 80f32.to_radians().tan();
    if !(sx.is_finite() && sy.is_finite() && sx > widest && sy > widest && height > 0 && mip_bias.is_finite()) {
        return None;
    }
    let focal = height as f32 * sy / 2.0;
    let corner_cos2 = 1.0 / (1.0 + 1.0 / (sx * sx) + 1.0 / (sy * sy));
    Some(focal * (-mip_bias).exp2() / corner_cos2)
}

/// Rounds left out for want of a camera.
pub static SKIPPED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The first mip read of a texture laid on at `texels_per_metre`, seen from
/// `distance`.
fn first_mip(texels_per_metre: f32, distance: f32, sharpness: f32) -> u32 {
    if !texels_per_metre.is_finite() {
        return 0;
    }
    let lod = (texels_per_metre * distance / sharpness).log2() - MARGIN;
    if lod.is_finite() && lod > 0.0 {
        lod.floor() as u32
    } else {
        0
    }
}

/// How far `point` is from the box, 0 inside.
fn distance_to(point: Vec3, (low, high): (Vec3, Vec3)) -> f32 {
    (low - point).max(point - high).max(Vec3::ZERO).length()
}

/// One round: what `seen` reads of its streamed textures from `eye`, and
/// all of what `posed` has (characters come close, and their placements
/// are their bones).
/// Nothing is planned without a camera (`sharpness` `None`, or an eye
/// nowhere): a round in which everything seemed near would have every
/// texture made whole.
pub(crate) fn plan(seen: &[(&GpuModel, &Instances)], posed: &[&GpuModel], eye: Vec3, sharpness: Option<f32>) -> bool {
    let Some(sharpness) = sharpness.filter(|_| eye.is_finite()) else {
        SKIPPED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return false;
    };
    for (model, instances) in seen {
        if model.streams.is_empty() {
            continue;
        }
        for transform in instances.transforms() {
            // Distances and densities in the model's own units scale alike,
            // so they are measured there; a placement stretched unevenly is
            // taken as if shrunk to its least stretched axis.
            let scales = [transform.x_axis, transform.y_axis, transform.z_axis].map(|axis| axis.truncate().length());
            let (least, most) = scales.iter().fold((f32::MAX, 0.0f32), |(low, high), &s| (low.min(s), high.max(s)));
            if most <= 0.0 {
                continue;
            }
            let local = transform.inverse().transform_point3(eye);
            for used in &model.streams {
                let first = used
                    .batches
                    .iter()
                    .map(|&(batch, texels_per_metre)| {
                        let near = model.batch_bounds(batch).map_or(0.0, |bounds| distance_to(local, bounds) * least / most);
                        first_mip(texels_per_metre, near, sharpness)
                    })
                    .min();
                if let Some(first) = first {
                    used.texture.need(first);
                }
            }
        }
    }
    for model in posed {
        for used in &model.streams {
            used.texture.need(0);
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mips_follow_distance() {
        // 1440 rows, 60 degrees up and down, 16:9, DLSS's bias at quality.
        let projection = Mat4::perspective_rh(60f32.to_radians(), 16.0 / 9.0, 0.1, 1000.0);
        let sharp = sharpness(960, &projection, (960.0f32 / 1440.0).log2() - 1.0).unwrap();
        assert!(sharpness(960, &Mat4::ZERO, 0.0).is_none());
        // A 4096 texture over 8 m: whole near by, smaller far off.
        let density = 512.0;
        assert_eq!(first_mip(density, 2.0, sharp), 0);
        assert_eq!(first_mip(density, 0.0, sharp), 0);
        assert_eq!(first_mip(density, 100.0, sharp), 1);
        let far = first_mip(density, 400.0, sharp);
        assert!(far >= 3, "{far}");
        assert!(first_mip(density, 30.0, sharp) <= far);
        assert_eq!(first_mip(f32::INFINITY, 100.0, sharp), 0);
    }
}
