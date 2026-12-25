// Auto-exposure: meter the HDR scene and decide how much light to let through.
//
// Two dispatches, no readback and no CPU involvement at all. That is the whole
// reason it is built this way: the alternative — reducing the frame to a number,
// mapping it back to the CPU and feeding it into next frame's uniforms — costs
// two or three frames of latency and a buffer ring, and the value is needed by
// nothing except the tone mapper, which runs on the GPU beside it.
//
//   1. `histogram` — every 2×2 block of the scene bins its log-luminance into
//      one of BINS buckets with an atomic increment.
//   2. `resolve`  — ONE workgroup reads the histogram, throws away the darkest
//      and brightest tails, converts what is left to an EV, and eases the
//      running exposure toward it.
//
// A HISTOGRAM rather than a plain average, because an average is decided by
// whatever is brightest: the sun's disc is ~10⁹ cd/m² against a landscape at
// ~10³, so a mean over the frame is a reading of the sun and nothing else, and
// pointing the camera near the horizon would stop the world down to black.
// Discarding the tails is what makes the metering read the SUBJECT.

struct ExposureParams {
    // x = pre-exposure the scene was rendered with (divide it out to recover
    //     real cd/m²), y = delta time (s), z = min EV100, w = max EV100.
    ctrl: vec4<f32>,
    // x = adaptation speed toward brighter, y = toward darker, z = exposure
    // compensation in stops, w = 1 if the running value should be reset.
    adapt: vec4<f32>,
};

@group(0) @binding(0) var<uniform> params: ExposureParams;
@group(0) @binding(1) var scene: texture_2d<f32>;
@group(0) @binding(2) var<storage, read_write> histogram: array<atomic<u32>, 256>;
// [current exposure, previous exposure, metered EV100, average luminance].
// The PREVIOUS value is kept because the TAA history was exposed with it: when
// the exposure moves, last frame's accumulated image is at the wrong scale and
// has to be rescaled by the ratio before it can be blended, or every adaptation
// would drag a bright/dark smear behind it.
@group(0) @binding(3) var<storage, read_write> result: array<f32, 4>;

const BINS: u32 = 256u;
// The metering range in log2(luminance). −10 is a starlit surface, +18 is snow
// in full sun with room to spare; 28 stops across 256 bins is ~0.11 stops a bin,
// finer than any adaptation the eye performs.
const LOG_MIN: f32 = -10.0;
const LOG_RANGE: f32 = 28.0;

fn luminance(c: vec3<f32>) -> f32 {
    return dot(c, vec3<f32>(0.2126, 0.7152, 0.0722));
}

// Bin index for a luminance, with bin 0 reserved for "effectively black" so an
// unlit sky does not drag the average down a decade.
//
// **THE TOP OF THE RANGE MUST NOT WRAP INTO BIN 0.** This was `… + 1.0) % BINS`,
// and at the top of the range that is `u32(255 + 1) % 256` = **0** — the black
// bin. So the sun's disc (~1.6×10⁹ cd/m²), every specular glint and everything
// else above 2^18 cd/m² was counted as BLACK. It did not show up as a bright
// scene metering dark, because bin 0 is skipped when the average is taken; it
// showed up in the TRIM WINDOW, which is computed against a total that includes
// bin 0 — see `resolve_exposure`.
fn bin_of(lum: f32) -> u32 {
    if (lum < 1e-5) {
        return 0u;
    }
    let t = (log2(lum) - LOG_MIN) / LOG_RANGE;
    return min(u32(clamp(t, 0.0, 1.0) * f32(BINS - 2u) + 1.0), BINS - 1u);
}

fn lum_of_bin(bin: u32) -> f32 {
    if (bin == 0u) {
        return 0.0;
    }
    let t = (f32(bin) - 1.0) / f32(BINS - 2u);
    return exp2(t * LOG_RANGE + LOG_MIN);
}

@compute @workgroup_size(16, 16)
fn clear_histogram(@builtin(global_invocation_id) id: vec3<u32>) {
    let i = id.y * 16u + id.x;
    if (i < BINS) {
        atomicStore(&histogram[i], 0u);
    }
}

// Per-workgroup histogram in WORKGROUP memory, merged into the global one once
// at the end. **This is not a micro-optimisation.** Incrementing 256 global
// atomic addresses from half a million invocations serialises the whole
// dispatch on 256 memory locations — measured, it cost about three quarters of
// the frame rate on its own. Accumulating locally first turns half a million
// contended global atomics into 256 per workgroup, and the local ones contend
// only within a workgroup that is already resident.
var<workgroup> local_hist: array<atomic<u32>, 256>;

@compute @workgroup_size(16, 16)
fn histogram_pass(
    @builtin(global_invocation_id) id: vec3<u32>,
    @builtin(local_invocation_index) li: u32,
) {
    // 16×16 = 256 threads = one thread per bin, so clearing and merging are
    // both a single indexed operation with no loop.
    atomicStore(&local_hist[li], 0u);
    workgroupBarrier();

    let dims = textureDimensions(scene);
    // Every other pixel in each axis: a quarter of the fetches for a reading
    // that is statistically identical over a million-pixel frame.
    let coord = vec2<u32>(id.x * 2u, id.y * 2u);
    if (coord.x < dims.x && coord.y < dims.y) {
        let rgb = textureLoad(scene, vec2<i32>(coord), 0).rgb;
        // Back to real cd/m²: everything in the scene buffer was pre-exposed,
        // and the EV this produces has to be an absolute one or the clamps
        // below would mean nothing.
        let lum = luminance(max(rgb, vec3<f32>(0.0))) / max(params.ctrl.x, 1e-12);

        // CENTRE-WEIGHTED metering. A frame is not uniformly interesting: the
        // sun in a corner, or a strip of bright sky along the top, should not
        // decide the exposure of what you are looking at. Weighting toward the
        // middle is what every camera does and it costs one dot product.
        let uv = (vec2<f32>(coord) + 0.5) / vec2<f32>(dims);
        let d = (uv - vec2<f32>(0.5)) * vec2<f32>(2.0, 2.0);
        let w = mix(1.0, 4.0, 1.0 - smoothstep(0.0, 1.1, length(d)));
        atomicAdd(&local_hist[bin_of(lum)], u32(w * 16.0));
    }

    workgroupBarrier();
    let v = atomicLoad(&local_hist[li]);
    if (v > 0u) {
        atomicAdd(&histogram[li], v);
    }
}

var<workgroup> partial: array<u32, 256>;

@compute @workgroup_size(256)
fn resolve_exposure(@builtin(local_invocation_index) i: u32) {
    partial[i] = atomicLoad(&histogram[i]);
    workgroupBarrier();
    if (i != 0u) {
        return;
    }

    // **THE POPULATION IS THE BINS THAT ARE ACTUALLY WALKED**, which is 1..255:
    // bin 0 is the black bin and the loop below skips it. Counting it in the
    // total (which is what this did) makes the percentile window a fraction of
    // a bigger number than the one being stepped through, so the window slides
    // toward the bright end by however much of the frame is black — and it
    // MOVES as you turn, because how much sky is in shot changes. Measured
    // against the intended 30%–92%: a noon shot with the sun in frame metered
    // the 32%–98% band, and a night shot facing the sky metered the top 14%,
    // i.e. it read the brightest thing in the picture, which is the exact
    // failure the histogram exists to prevent.
    var total = 0u;
    for (var b = 1u; b < BINS; b++) {
        total += partial[b];
    }
    // Nothing lit (a zero-size frame, or a wholly black one). Leave the running
    // value alone rather than metering an empty population.
    if (total == 0u) {
        return;
    }

    // THROW AWAY THE TAILS. The dark end is mostly deep shadow; the bright end
    // is the sun, a specular glint and the sky. What is between them is the
    // scene someone is actually looking at.
    let lo = u32(f32(total) * 0.30);
    let hi = u32(f32(total) * 0.92);
    var seen = 0u;
    var weighted = 0.0;
    var count = 0.0;
    for (var b = 1u; b < BINS; b++) {
        let n = partial[b];
        let start = seen;
        seen += n;
        // Overlap of this bin's [start, seen) span with the kept window.
        let a = max(f32(start), f32(lo));
        let z = min(f32(seen), f32(hi));
        let keep = max(z - a, 0.0);
        if (keep > 0.0) {
            // Averaged in LOG space: exposure is multiplicative, so the
            // geometric mean is the meaningful centre. A linear mean of
            // luminances is pulled to the bright end all over again, which is
            // the very thing the tails were trimmed to prevent.
            weighted += (f32(b) - 1.0) / f32(BINS - 2u) * keep;
            count += keep;
        }
    }
    var avg_lum = 0.0;
    if (count > 0.0) {
        avg_lum = exp2(weighted / count * LOG_RANGE + LOG_MIN);
    } else {
        avg_lum = lum_of_bin(BINS / 2u);
    }

    // EV100 from luminance, with the standard reflected-light calibration
    // constant (K = 12.5, the value Canon and Nikon meters use).
    var ev = log2(max(avg_lum, 1e-6) * 100.0 / 12.5);
    // **THE LIMITS ARE APPLIED LAST, AFTER THE COMPENSATION.** A camera pointed
    // at a moonlit field WILL expose it to middle grey given the time, and that
    // is exactly what one does not want to see; clamping the EV is how the
    // scene keeps its absolute brightness, and it is a limit on adaptation,
    // which is what the eye has too.
    //
    // Clamping BEFORE the compensation — which is what this did — is not a
    // limit at all: the subtraction then moves the result straight back outside
    // the band, so a few stops of compensation buys back every stop the floor
    // was there to hold. Whatever comes out of here has to be inside the range,
    // or the range is a comment rather than a clamp.
    ev = clamp(ev - params.adapt.z, params.ctrl.z, params.ctrl.w);

    // NB `target` is a RESERVED WGSL KEYWORD — like `patch`, which this
    // renderer has been caught by before.
    let want = 1.0 / (1.2 * exp2(ev));
    let prev = result[0];
    var next = want;
    if (params.adapt.w < 0.5 && prev > 0.0) {
        // Eye adaptation, and it is DELIBERATELY ASYMMETRIC: going from dark to
        // light takes a fraction of a second and light to dark takes minutes.
        // Equal speeds read as a camera, not as vision.
        let speed = select(params.adapt.y, params.adapt.x, want > prev);
        next = prev + (want - prev) * (1.0 - exp(-params.ctrl.y * speed));
    }
    result[1] = prev;
    result[0] = next;
    result[2] = ev;
    result[3] = avg_lum;
}
