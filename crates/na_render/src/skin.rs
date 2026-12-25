//! Pre-integrated skin: how much light skin scatters to a point, by how the
//! light falls on it and how curved it is there (Penner and Borshukov,
//! "Pre-Integrated Skin Shading", GPU Pro 2).
//!
//! The game scatters light in skin after the fact: it draws a figure's skin
//! lighting into a picture of its own, blurs that picture twice across the
//! screen, and adds it back (`ps_fp_skinsssss`, `filtershadersssssblur*`,
//! `ps_fp_skin`). Our lit pass is one forward pass, so the scattering is
//! worked out beforehand instead, once: for a sphere of each radius, how
//! much light reaches a point whose normal is a given angle from the light,
//! when light that enters the skin anywhere comes out spread by skin's own
//! diffusion profile (the six Gaussians d'Eon and Luebke measured, in
//! millimetres). The more curved the skin (an ear, a nose, the edge of a
//! lip), the further round the terminator light reaches, and the redder.
//! The game ships a curvature map with every skin material for its own use
//! (`g_CurvatureMap`); it says which row of the table to read.

/// The table's size each way: across, the cosine between the normal and
/// the light from -1 to 1; down, the curvature from none to the most.
pub const SIZE: usize = 64;

/// The curvature the last row stands for, in one over millimetres: a
/// sphere of 1 mm radius (the rim of an ear or a nostril, an eyelid's
/// edge). Broad skin barely scatters past its terminator; this is where it
/// shows. (At 5 mm, red just past the terminator was 0.007 of full.)
pub const MOST_CURVED: f64 = 1.0;

/// Skin's diffusion profile: (variance in mm², weight in red, green, blue).
const PROFILE: [(f64, [f64; 3]); 6] = [
    (0.0064, [0.233, 0.455, 0.649]),
    (0.0484, [0.100, 0.336, 0.344]),
    (0.187, [0.118, 0.198, 0.0]),
    (0.567, [0.113, 0.007, 0.007]),
    (1.99, [0.358, 0.004, 0.0]),
    (7.41, [0.078, 0.0, 0.0]),
];

/// How much light comes out at `d` mm from where it went in, per colour.
fn profile(d: f64) -> [f64; 3] {
    let mut out = [0.0; 3];
    for (variance, weight) in PROFILE {
        let g = (-d * d / (2.0 * variance)).exp() / (2.0 * std::f64::consts::PI * variance);
        for c in 0..3 {
            out[c] += weight[c] * g;
        }
    }
    out
}

/// The light a point gets, per colour, where the light makes the angle
/// whose cosine is `cos_theta` with its normal, on a sphere of curvature
/// `curvature` (one over its radius, in mm). With no curvature, the plain
/// cosine (not below 0).
pub fn scattered(cos_theta: f64, curvature: f64) -> [f64; 3] {
    let theta = cos_theta.clamp(-1.0, 1.0).acos();
    if curvature <= 1e-6 {
        return [theta.cos().max(0.0); 3];
    }
    let radius = 1.0 / curvature;
    // Round the sphere's great circle: each point's light, weighed by how
    // much of it scatters across the chord to this one.
    let steps = 1024;
    let (mut sum, mut weight) = ([0.0f64; 3], [0.0f64; 3]);
    for i in 0..steps {
        let x = -std::f64::consts::PI + (i as f64 + 0.5) * 2.0 * std::f64::consts::PI / steps as f64;
        let light = (theta + x).cos().max(0.0);
        let r = profile(2.0 * radius * (x * 0.5).sin().abs());
        for c in 0..3 {
            sum[c] += light * r[c];
            weight[c] += r[c];
        }
    }
    std::array::from_fn(|c| if weight[c] > 0.0 { sum[c] / weight[c] } else { theta.cos().max(0.0) })
}

/// The table as RGBA bytes (linear), `SIZE` by `SIZE`, row by row: column
/// `i` is the cosine `i / (SIZE - 1) * 2 - 1`, row `j` the curvature
/// `j / (SIZE - 1) * MOST_CURVED`.
pub fn table() -> Vec<u8> {
    let mut out = Vec::with_capacity(SIZE * SIZE * 4);
    for j in 0..SIZE {
        let curvature = j as f64 / (SIZE - 1) as f64 * MOST_CURVED;
        for i in 0..SIZE {
            let cos_theta = i as f64 / (SIZE - 1) as f64 * 2.0 - 1.0;
            let rgb = scattered(cos_theta, curvature);
            out.extend(rgb.iter().map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8));
            out.push(255);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flat_skin_is_lambert() {
        for cos in [-0.5, 0.0, 0.3, 0.8, 1.0] {
            let rgb = scattered(cos, 0.0);
            assert!((rgb[0] - f64::max(cos, 0.0)).abs() < 1e-9);
        }
    }

    #[test]
    fn curved_skin_carries_red_past_the_terminator() {
        // Just past the terminator, a curved patch is lit, red most.
        let past = scattered(-0.1, MOST_CURVED);
        assert!(past[0] > 0.02, "{past:?}");
        assert!(past[0] > past[1] && past[1] >= past[2], "{past:?}");
        // Facing the light it is a little dimmer than the cosine (light
        // leaves it for the shaded side), and never brighter.
        let lit = scattered(1.0, MOST_CURVED);
        assert!(lit.iter().all(|&v| v <= 1.0 + 1e-9 && v > 0.8), "{lit:?}");
        // And broadly gently: barely curved skin is nearly the cosine.
        let gentle = scattered(0.5, MOST_CURVED / 20.0);
        assert!(gentle.iter().all(|&v| (v - 0.5).abs() < 0.03), "{gentle:?}");
    }

    #[test]
    fn table_is_the_right_size_and_rises_with_the_light() {
        let t = table();
        assert_eq!(t.len(), SIZE * SIZE * 4);
        let row = SIZE / 2;
        let red: Vec<u8> = (0..SIZE).map(|i| t[(row * SIZE + i) * 4]).collect();
        assert!(red.windows(2).all(|w| w[1] >= w[0]), "{red:?}");
    }
}
