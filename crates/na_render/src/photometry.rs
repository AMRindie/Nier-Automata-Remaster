//! Physical sun, moon and sky light levels, in real photometric units.
//!
//! Everything here answers one question — **how much light is actually falling
//! on the world right now, and what colour is it** — in lux, from the geometry
//! the day/night cycle already computes. Nothing is an artistic ramp.
//!
//! ## Why this replaced a set of hand-tuned 0..1 intensities
//!
//! The old model had noon at 1.0, a full moon at 0.12, and an ambient term that
//! never fell below 0.08. Those numbers are not merely imprecise, they are the
//! wrong SHAPE: the real ratio between a sunlit noon and a full moon is about
//! **400 000 : 1**, and between a full moon and a quarter moon about **11 : 1**,
//! not 2 : 1. A renderer that compresses that range by hand has to keep
//! re-deciding, per effect, how bright "night" is — which is why the sun colour,
//! the fog colour, the ambient level and the shadow gate each carried their own
//! smoothstep over the sun's elevation, all of them fitted independently and
//! none of them agreeing about when dusk ends.
//!
//! With real illuminances there is one number, it comes out of atmospheric
//! physics, and the tone mapper's auto-exposure is what turns it into an image —
//! exactly as a camera or an eye does. Sunset reddening, the blue of a twilight
//! sky and the near-invisibility of a new moon then stop being effects that were
//! added and become consequences that were not prevented.
//!
//! ## Units
//!
//! Illuminance in **lux**, luminance in **cd/m²** (nits). RGB triples carry
//! spectral distribution such that their LUMINANCE (Rec. 709 weights) equals the
//! scalar illuminance — so a caller can use either without a conversion factor.

/// Solar illuminance on a surface facing the sun, above the atmosphere
/// (the "solar constant" in photometric units).
pub const SOLAR_CONSTANT_LUX: f32 = 128_000.0;

/// Illuminance of a FULL moon at the zenith, outside the atmosphere. The
/// familiar ground figure is ~0.25 lx; this is before the extinction applied
/// below.
pub const FULL_MOON_LUX: f32 = 0.32;

/// Illuminance from a moonless, clear night sky: airglow, zodiacal light and
/// starlight together. The floor the world never goes below.
pub const STARLIGHT_LUX: f32 = 0.002;

/// TRUE angular RADIUS of the sun as seen from the ground, in radians (0.267°).
///
/// Deliberately separate from `settings::SUN_ANGULAR_RADIUS`, which is the
/// DRAWN disc and is enlarged so it reads on screen. The two want different
/// numbers for different reasons: a disc a few pixels across is unconvincing,
/// while a penumbra scaled off the enlarged figure would be 60% too soft — and
/// the penumbra is the thing anyone actually measures a shadow by.
pub const SUN_TRUE_ANGULAR_RADIUS: f32 = 0.00465;

/// The moon's, which is very nearly the sun's — a coincidence, and the reason a
/// total eclipse is the near-exact fit it is. One consequence worth having: the
/// shadows cast by a full moon are almost exactly as soft as the sun's, so the
/// same penumbra maths serves both with no night-time special case.
pub const MOON_TRUE_ANGULAR_RADIUS: f32 = 0.00452;

/// Rec. 709 luminance weights.
const LUMA: [f32; 3] = [0.2126, 0.7152, 0.0722];

/// Rayleigh optical depth at sea level for the R, G and B primaries.
///
/// Scattering goes as λ⁻⁴, which is the whole reason the sky is blue and the
/// setting sun is red: blue light is scattered out of the direct beam nearly
/// four times as readily as red. These are that law evaluated at ~610/550/450 nm
/// — the ONLY place the sunset's colour comes from now. There is no sunset
/// colour ramp anywhere in the engine any more; there is this, and a path length.
pub const RAYLEIGH_TAU: [f32; 3] = [0.0722, 0.1247, 0.2880];

/// Aerosol (haze/dust) optical depth at sea level — a clear-but-real day, not a
/// laboratory vacuum. Nearly grey, with a mild wavelength dependence.
pub const AEROSOL_TAU: [f32; 3] = [0.086, 0.100, 0.120];

/// Relative air mass along a ray at elevation `sin_elev` above the horizon
/// (Kasten & Young 1989). 1.0 at the zenith, ~38 at the horizon — which is the
/// entire reason a low sun is dim and red.
pub fn air_mass(sin_elev: f32) -> f32 {
    let s = sin_elev.clamp(-1.0, 1.0);
    // Below the horizon the formula has no meaning; the caller has already
    // faded the light out by then, and clamping keeps it finite.
    let deg = s.asin().to_degrees().max(-2.0);
    let denom = s.max(0.0) + 0.50572 * (deg + 6.07995).max(0.05).powf(-1.6364);
    (1.0 / denom.max(1e-3)).min(40.0)
}

/// Atmospheric transmittance per channel through `am` air masses.
pub fn transmittance(am: f32) -> [f32; 3] {
    let mut t = [0.0f32; 3];
    for c in 0..3 {
        t[c] = (-(RAYLEIGH_TAU[c] + AEROSOL_TAU[c]) * am).exp();
    }
    t
}

/// Scales `rgb` so its Rec. 709 luminance is exactly `target`, preserving its
/// chromaticity. Every RGB illuminance this module returns goes through here,
/// which is what lets callers treat the triple and the scalar interchangeably.
fn with_luminance(rgb: [f32; 3], target: f32) -> [f32; 3] {
    let l = rgb[0] * LUMA[0] + rgb[1] * LUMA[1] + rgb[2] * LUMA[2];
    if l <= 1e-12 {
        return [0.0; 3];
    }
    let k = target / l;
    [rgb[0] * k, rgb[1] * k, rgb[2] * k]
}

/// Rec. 709 luminance of an RGB triple.
pub fn luminance(rgb: [f32; 3]) -> f32 {
    rgb[0] * LUMA[0] + rgb[1] * LUMA[1] + rgb[2] * LUMA[2]
}

/// Direct-beam illuminance from a body of `top_of_atmosphere` lux at elevation
/// `sin_elev`, as an RGB triple whose luminance is the total.
///
/// The last factor is a smooth horizon cutoff. The sun's disc takes about half a
/// degree to set and refraction holds it up a little longer, so an abrupt cut at
/// sin_elev = 0 both looks wrong and puts a discontinuity in the shadow gate.
fn beam(top_of_atmosphere: f32, sin_elev: f32) -> [f32; 3] {
    if sin_elev <= -0.035 {
        return [0.0; 3];
    }
    let am = air_mass(sin_elev);
    let t = transmittance(am);
    let lum = top_of_atmosphere * (t[0] * LUMA[0] + t[1] * LUMA[1] + t[2] * LUMA[2]);
    // −2° to +0.6°: the disc crossing the horizon.
    let horizon = smoothstep(-0.035, 0.010, sin_elev);
    with_luminance(t, lum * horizon)
}

/// Direct solar illuminance (RGB, lux) at elevation `sin_elev`.
///
/// At the zenith this is ~100 000 lx and very slightly warm; at 5° it is a few
/// thousand and deep orange; below the horizon it is zero. All three come out of
/// the same two lines — the air mass and the per-channel optical depth.
pub fn sun_illuminance(sin_elev: f32) -> [f32; 3] {
    beam(SOLAR_CONSTANT_LUX, sin_elev)
}

/// Fraction of the moon's disc that is lit, from the phase angle.
///
/// `sun_moon_dot` is the cosine of the sun–moon separation as seen from here:
/// −1 is opposition (full moon), +1 is conjunction (new moon).
pub fn moon_illuminated_fraction(sun_moon_dot: f32) -> f32 {
    0.5 * (1.0 - sun_moon_dot.clamp(-1.0, 1.0))
}

/// How bright the moon is at phase angle `alpha_deg` (0° = full), relative to
/// full.
///
/// **This is emphatically not the lit fraction**, and that is the single most
/// surprising number in this file. A half-lit moon is not half as bright, it is
/// about a TENTH as bright: the lunar regolith is a mass of shadowed grains, so
/// near opposition each grain hides its own shadow from us and the disc surges
/// in brightness — the opposition effect. The standard photometric fit
/// (Allen's tables) gives Δm = 0.026·|α| + 4×10⁻⁹·α⁴ magnitudes, and this is
/// that, converted out of magnitudes.
///
/// It matters because a quarter moon is a common sight and getting it ten times
/// too bright makes every partial phase read as a floodlight.
pub fn moon_phase_brightness(alpha_deg: f32) -> f32 {
    let a = alpha_deg.abs().min(180.0);
    let delta_mag = 0.026 * a + 4.0e-9 * a * a * a * a;
    10f32.powf(-0.4 * delta_mag)
}

/// Direct lunar illuminance (RGB, lux).
///
/// **The moon is not blue.** Its regolith is a warm grey — the reflected
/// sunlight comes back very slightly REDDER than it went out — and the blue of a
/// moonlit night is a fact about human vision, not about the light: at these
/// levels the cones have stopped responding and the rod peak sits at 507 nm, so
/// we perceive a blue-grey cast. Modelling that belongs in the tone mapper,
/// where the absolute luminance is known (see the Purkinje shift there); putting
/// it in the light itself would tint everything blue even in a shot exposed
/// bright enough to see colour normally.
pub fn moon_illuminance(sin_elev: f32, sun_moon_dot: f32) -> [f32; 3] {
    let alpha = 180.0 - sun_moon_dot.clamp(-1.0, 1.0).acos().to_degrees();
    let top = FULL_MOON_LUX * moon_phase_brightness(alpha);
    let rgb = beam(top, sin_elev);
    // The lunar spectrum is slightly red of the sun's (albedo rises toward the
    // infrared). Small, but it is the right direction.
    with_luminance(
        [rgb[0] * 1.06, rgb[1] * 1.0, rgb[2] * 0.93],
        luminance(rgb),
    )
}

/// Illuminance on a HORIZONTAL surface from the sky itself (RGB, lux) — the
/// diffuse half of daylight, and the only light there is in twilight.
///
/// Three regimes, and the middle one is why twilight is worth modelling at all:
/// * **Day**: the sky delivers roughly a sixth of what the direct beam does, and
///   it is the light that fills every shadow. Blue, because it is the light the
///   atmosphere scattered OUT of the beam — the same τ that reddens the sun,
///   read the other way round.
/// * **Twilight**: the sun is below the horizon but still lighting the air above
///   the observer. Illuminance falls by about a factor of ten for every 2° of
///   depression, which is a range of ~10⁴ between sunset and full night, and it
///   is the part a "night factor" cannot express at all.
/// * **Night**: the starlight floor.
pub fn sky_illuminance(sun_sin_elev: f32, moon: [f32; 3]) -> [f32; 3] {
    let h = sun_sin_elev;
    let day = if h > 0.0 {
        // Diffuse horizontal illuminance of a clear sky. The exponent under 1
        // keeps the sky contributing strongly at low sun, when the direct beam
        // has been extinguished but the whole vault is still lit.
        let am = air_mass(h);
        let scattered = 1.0 - (-(RAYLEIGH_TAU[1]) * am).exp();
        SOLAR_CONSTANT_LUX * h.powf(0.6) * 0.55 * scattered
    } else {
        0.0
    };
    // Twilight: depression angle in degrees, ~1 decade per 2°.
    let depression = (-h).asin().to_degrees().max(0.0);
    let twilight = 3000.0 * 10f32.powf(-depression / 2.0);
    let total = day + twilight;

    // The sky is blue by the complement of the beam's extinction, so its
    // chromaticity comes from the same optical depths — and it reddens toward
    // the horizon-lit end of twilight for the same reason the sun does.
    let am = air_mass(h.max(0.02));
    let t = transmittance(am);
    let scattered_rgb = [1.0 - t[0], 1.0 - t[1], 1.0 - t[2]];
    let sky = with_luminance(scattered_rgb, total);

    // Moonlight scatters in the sky too — roughly a sixth of its direct beam,
    // the same ratio daylight has — plus the starlight floor. Airglow is a
    // faint green-blue; the floor is never zero, because a moonless night
    // outdoors is not black.
    let moon_sky = luminance(moon) * 0.17;
    let floor = STARLIGHT_LUX + moon_sky;
    let star_rgb = with_luminance([0.75, 0.90, 1.15], floor);
    [sky[0] + star_rgb[0], sky[1] + star_rgb[1], sky[2] + star_rgb[2]]
}

/// The least share of its ordinary light the sky keeps in TOTALITY. The moon's
/// shadow is a hundred or two kilometres across and the air beyond it is still
/// sunlit, so the sky round a total eclipse glows like a 360° sunset — ~1–10 lux
/// against daylight's tens of thousands.
pub const ECLIPSE_SKY_FLOOR: f32 = 4.0e-4;
/// The corona's own illuminance in totality, lux — about a full moon's.
pub const CORONA_LUX: f32 = 0.35;

/// 0..1 how much of the corona shows: only when under a percent of the disc
/// is left, all of it at second contact.
pub fn corona_strength(sun_visible: f32) -> f32 {
    let t = (1.0 - sun_visible / 0.01).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// [`sky_illuminance`] under an eclipse: the sky's sun-lit share scales with
/// the share of the sun still showing (down to [`ECLIPSE_SKY_FLOOR`]), and the
/// corona adds its own pearly light.
pub fn sky_illuminance_eclipsed(sun_sin_elev: f32, moon: [f32; 3], sun_visible: f32, corona: f32) -> [f32; 3] {
    let night = sky_illuminance(-1.0, moon);
    let full = sky_illuminance(sun_sin_elev, moon);
    let k = sun_visible.clamp(0.0, 1.0).max(ECLIPSE_SKY_FLOOR);
    let c = CORONA_LUX * corona.clamp(0.0, 1.0);
    let pearl = with_luminance([0.95, 0.97, 1.0], c);
    [0, 1, 2].map(|i| night[i] + (full[i] - night[i]) * k + pearl[i])
}

/// Average luminance of the sky vault (cd/m²) given its horizontal illuminance.
///
/// A uniform hemisphere delivering `E` lux onto the ground beneath it has
/// luminance `E/π`. The real sky is not uniform, but for driving a fog colour
/// and a reflected-sky term this is the right magnitude and — more importantly —
/// it is the SAME magnitude the surfaces lit by that sky will have, so nothing
/// has to be re-balanced when the light changes.
pub fn sky_luminance(sky_illuminance: [f32; 3]) -> [f32; 3] {
    let inv_pi = 1.0 / std::f32::consts::PI;
    [
        sky_illuminance[0] * inv_pi,
        sky_illuminance[1] * inv_pi,
        sky_illuminance[2] * inv_pi,
    ]
}

/// EV100 for a scene of average luminance `nits` — the exposure value a camera
/// with a calibration constant of 12.5 would meter.
pub fn ev100_from_luminance(nits: f32) -> f32 {
    (nits.max(1e-6) * 100.0 / 12.5).log2()
}

/// Exposure multiplier (scene luminance → ~middle grey) for a given EV100.
pub fn exposure_from_ev100(ev100: f32) -> f32 {
    1.0 / (1.2 * 2f32.powf(ev100))
}

fn smoothstep(lo: f32, hi: f32, x: f32) -> f32 {
    let t = ((x - lo) / (hi - lo)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noon_sun_is_about_a_hundred_thousand_lux() {
        // The textbook figure for a clear zenith sun is ~100 000 lx on a surface
        // facing it. If this drifts, every exposure in the engine drifts with it.
        let e = luminance(sun_illuminance(1.0));
        assert!(
            (90_000.0..110_000.0).contains(&e),
            "zenith sun {e} lx, expected ~100 000"
        );
    }

    #[test]
    fn a_low_sun_is_dim_and_red() {
        let noon = sun_illuminance(1.0);
        let low = sun_illuminance(5f32.to_radians().sin());
        let (ln, ll) = (luminance(noon), luminance(low));
        // Six air masses of extinction is most of an order of magnitude.
        assert!(ll < ln * 0.35, "5° sun {ll} vs noon {ln}");
        // And what survives is red: the blue/red ratio collapses.
        let noon_ratio = noon[2] / noon[0];
        let low_ratio = low[2] / low[0];
        assert!(
            low_ratio < noon_ratio * 0.5,
            "sunset should redden: b/r {low_ratio} vs {noon_ratio}"
        );
        assert!(low[0] > low[2], "a low sun is red-dominant {low:?}");
        // Below the horizon the direct beam is gone entirely.
        assert_eq!(luminance(sun_illuminance(-0.2)), 0.0);
    }

    #[test]
    fn the_sun_is_hundreds_of_thousands_of_times_the_moon() {
        let sun = luminance(sun_illuminance(1.0));
        let full_moon = luminance(moon_illuminance(1.0, -1.0));
        let ratio = sun / full_moon;
        assert!(
            (250_000.0..600_000.0).contains(&ratio),
            "sun/full-moon ratio {ratio}, expected ~400 000"
        );
    }

    /// The opposition surge — the reason a half moon is not half as bright.
    #[test]
    fn a_quarter_moon_is_a_tenth_of_a_full_moon_not_a_half() {
        let full = moon_phase_brightness(0.0);
        let quarter = moon_phase_brightness(90.0);
        assert!((full - 1.0).abs() < 1e-5, "full moon is the reference");
        assert!(
            (0.06..0.14).contains(&quarter),
            "quarter moon {quarter} of full, expected ~0.09"
        );
        // Lit FRACTION at quarter is a half — the whole point is that brightness
        // is not the lit fraction.
        assert!((moon_illuminated_fraction(0.0) - 0.5).abs() < 1e-6);
        // A new moon gives essentially nothing.
        assert!(moon_phase_brightness(180.0) < 0.01);
    }

    #[test]
    fn twilight_spans_four_decades_and_night_never_reaches_zero() {
        let at = |deg: f32| luminance(sky_illuminance(deg.to_radians().sin(), [0.0; 3]));
        let sunset = at(0.0);
        let civil = at(-6.0);
        let nautical = at(-12.0);
        let night = at(-30.0);
        assert!(sunset > civil && civil > nautical && nautical > night);
        assert!(
            sunset / nautical > 1_000.0,
            "sunset {sunset} to nautical dusk {nautical} should span decades"
        );
        assert!(night > 0.0, "a moonless night is not perfectly black");
        assert!(night < 0.01, "…but it is very dark indeed ({night} lx)");
        // A full moon lifts the night sky well clear of the starlight floor.
        let moonlit = luminance(sky_illuminance((-30f32).to_radians().sin(), [0.3, 0.3, 0.3]));
        assert!(moonlit > night * 10.0, "moonlight brightens the sky too");
    }

    #[test]
    fn daylight_is_mostly_direct_and_the_sky_fills_the_shadows() {
        // Clear-sky diffuse illuminance is a modest but never negligible share
        // of the direct beam — it is what lights every shadowed surface, so the
        // ratio decides how dark a shadow is.
        let direct = luminance(sun_illuminance(1.0));
        let sky = luminance(sky_illuminance(1.0, [0.0; 3]));
        let share = sky / (sky + direct);
        assert!(
            (0.08..0.35).contains(&share),
            "sky share of daylight {share}, expected ~0.15"
        );
        // And the sky is blue while the beam is not.
        let s = sky_illuminance(1.0, [0.0; 3]);
        assert!(s[2] > s[0] * 1.3, "daytime sky should be blue {s:?}");
    }

    #[test]
    fn ev100_tracks_the_light_by_stops() {
        // Doubling the luminance is one stop, by definition.
        let a = ev100_from_luminance(100.0);
        let b = ev100_from_luminance(200.0);
        assert!((b - a - 1.0).abs() < 1e-4, "one stop: {a} → {b}");
        // A sunlit 18% GREY CARD — what "sunny 16" is defined against — should
        // meter near EV 15. It has to be the grey card and not a white surface:
        // white is ~2.5 stops above middle grey and would meter ~17.8, which is
        // correct and is not the number the rule quotes.
        let grey = luminance(sun_illuminance(1.0)) * 0.18 / std::f32::consts::PI;
        let ev = ev100_from_luminance(grey);
        assert!((14.5..16.0).contains(&ev), "sunlit grey card meters at EV {ev}");
        // …and a full-moonlit one lands about 19 stops below it, which is the
        // range auto-exposure has to cover.
        let moon = luminance(moon_illuminance(1.0, -1.0)) * 0.18 / std::f32::consts::PI;
        let drop = ev - ev100_from_luminance(moon);
        assert!((17.0..21.0).contains(&drop), "day to full moon is {drop} stops");
        // Exposure and EV are inverses: more light, less exposure.
        assert!(exposure_from_ev100(15.0) < exposure_from_ev100(5.0));
    }
}
