//! Reading the game's GPU textures back, and making them viewable.
//!
//! For the frame trace: a render target or depth buffer is copied to a
//! staging texture and mapped, then turned into 8-bit images whatever its
//! format. HDR colour is tone-mapped; single-channel data (depth, linear Z,
//! AO) is stretched to its own range, with the range reported so the numbers
//! aren't lost.
//!
//! And for the scene reader, buffers without waiting for the GPU
//! ([`read_buffer_soon`]).

use anyhow::Context;
use std::sync::Mutex;
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Buffer, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_BUFFER_DESC, D3D11_CPU_ACCESS_READ, D3D11_MAPPED_SUBRESOURCE,
    D3D11_MAP_FLAG_DO_NOT_WAIT, D3D11_MAP_READ, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};

/// One subresource of a texture, in CPU memory, rows packed tight.
pub struct Pixels {
    pub width: u32,
    pub height: u32,
    /// The format to read the bytes as (the view's, where the texture is typeless).
    pub format: i32,
    pub data: Vec<u8>,
}

/// How a `DXGI_FORMAT` is laid out, for the formats the game renders to.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Layout {
    Rgba8,
    Bgra8,
    Rgb10A2,
    Rg11B10F,
    Rgba16F,
    Rgba32F,
    Rg16F,
    Rg8,
    R16F,
    R16,
    R32F,
    /// 24 bits of depth, 8 of stencil.
    D24S8,
    R8,
}

impl Layout {
    pub fn of(format: i32) -> Option<Layout> {
        Some(match format {
            27..=32 => Layout::Rgba8,
            87 | 88 | 90..=93 => Layout::Bgra8,
            23..=25 => Layout::Rgb10A2,
            26 => Layout::Rg11B10F,
            9 | 10 => Layout::Rgba16F,
            1 | 2 => Layout::Rgba32F,
            33 | 34 => Layout::Rg16F,
            48..=52 => Layout::Rg8,
            54 => Layout::R16F,
            53 | 55..=59 => Layout::R16,
            39..=43 => Layout::R32F,
            44..=47 => Layout::D24S8,
            60..=65 => Layout::R8,
            _ => return None,
        })
    }

    pub fn bytes(self) -> usize {
        match self {
            Layout::Rgba32F => 16,
            Layout::Rgba16F => 8,
            Layout::Rgba8 | Layout::Bgra8 | Layout::Rgb10A2 | Layout::Rg11B10F | Layout::Rg16F | Layout::R32F | Layout::D24S8 => 4,
            Layout::Rg8 | Layout::R16F | Layout::R16 => 2,
            Layout::R8 => 1,
        }
    }

    pub fn channels(self) -> usize {
        match self {
            Layout::Rgba8 | Layout::Bgra8 | Layout::Rgb10A2 | Layout::Rgba16F | Layout::Rgba32F => 4,
            Layout::Rg11B10F => 3,
            Layout::Rg16F | Layout::Rg8 | Layout::D24S8 => 2,
            Layout::R16F | Layout::R16 | Layout::R32F | Layout::R8 => 1,
        }
    }

    /// True if values aren't confined to 0..1 (floating point).
    fn is_float(self) -> bool {
        matches!(self, Layout::Rg11B10F | Layout::Rgba16F | Layout::Rgba32F | Layout::Rg16F | Layout::R16F | Layout::R32F)
    }
}

/// A typed format with the same layout as `format`, for where D3D11 won't
/// take a typeless one (resolves).
fn typed(format: i32) -> i32 {
    match format {
        27 => 28,
        9 => 10,
        23 => 24,
        33 => 34,
        53 => 54,
        60 => 61,
        90 => 87,
        other => other,
    }
}

fn half(bits: u16) -> f32 {
    let (sign, exponent, mantissa) = (bits >> 15, (bits >> 10) & 31, bits & 1023);
    let value = match exponent {
        0 => mantissa as f32 * 2f32.powi(-24),
        31 => {
            if mantissa == 0 {
                f32::INFINITY
            } else {
                f32::NAN
            }
        }
        e => (1.0 + mantissa as f32 / 1024.0) * 2f32.powi(e as i32 - 15),
    };
    if sign == 1 { -value } else { value }
}

/// An unsigned small float: 5 bits of exponent, then `mantissa_bits` of mantissa.
fn small_float(bits: u32, mantissa_bits: u32) -> f32 {
    let (exponent, mantissa) = (bits >> mantissa_bits, bits & ((1 << mantissa_bits) - 1));
    let scale = (1u32 << mantissa_bits) as f32;
    match exponent {
        0 => mantissa as f32 / scale * 2f32.powi(-14),
        31 => f32::INFINITY,
        e => (1.0 + mantissa as f32 / scale) * 2f32.powi(e as i32 - 15),
    }
}

/// One texel as up to four floats (unused channels are 0).
fn texel(layout: Layout, p: &[u8]) -> [f32; 4] {
    let u16_at = |i: usize| u16::from_le_bytes([p[i], p[i + 1]]);
    let u32_at = |i: usize| u32::from_le_bytes([p[i], p[i + 1], p[i + 2], p[i + 3]]);
    let unorm = |v: u8| v as f32 / 255.0;
    match layout {
        Layout::Rgba8 => [unorm(p[0]), unorm(p[1]), unorm(p[2]), unorm(p[3])],
        Layout::Bgra8 => [unorm(p[2]), unorm(p[1]), unorm(p[0]), unorm(p[3])],
        Layout::Rgb10A2 => {
            let v = u32_at(0);
            [(v & 1023) as f32 / 1023.0, (v >> 10 & 1023) as f32 / 1023.0, (v >> 20 & 1023) as f32 / 1023.0, (v >> 30) as f32 / 3.0]
        }
        Layout::Rg11B10F => {
            let v = u32_at(0);
            [small_float(v & 2047, 6), small_float(v >> 11 & 2047, 6), small_float(v >> 22, 5), 0.0]
        }
        Layout::Rgba16F => [half(u16_at(0)), half(u16_at(2)), half(u16_at(4)), half(u16_at(6))],
        Layout::Rgba32F => [f32::from_bits(u32_at(0)), f32::from_bits(u32_at(4)), f32::from_bits(u32_at(8)), f32::from_bits(u32_at(12))],
        Layout::Rg16F => [half(u16_at(0)), half(u16_at(2)), 0.0, 0.0],
        Layout::Rg8 => [unorm(p[0]), unorm(p[1]), 0.0, 0.0],
        Layout::R16F => [half(u16_at(0)), 0.0, 0.0, 0.0],
        Layout::R16 => [u16_at(0) as f32 / 65535.0, 0.0, 0.0, 0.0],
        Layout::R32F => [f32::from_bits(u32_at(0)), 0.0, 0.0, 0.0],
        Layout::D24S8 => {
            let v = u32_at(0);
            [(v & 0xff_ffff) as f32 / 16_777_215.0, (v >> 24) as f32 / 255.0, 0.0, 0.0]
        }
        Layout::R8 => [unorm(p[0]), 0.0, 0.0, 0.0],
    }
}

/// What a texture holds, channel by channel, and how it was drawn.
pub struct Viewable {
    pub width: u32,
    pub height: u32,
    /// RGBA8, opaque.
    pub colour: Vec<u8>,
    /// The fourth channel as RGBA8 grey, when the format has one and it varies.
    pub alpha: Option<Vec<u8>>,
    /// Per channel: (min, max, mean) of the finite values.
    pub ranges: Vec<(f32, f32, f32)>,
    /// How `colour` relates to the values: "as stored", "tone-mapped" or
    /// "stretched to range".
    pub note: &'static str,
}

/// Turns `pixels` into something a person can look at, shrunk by whole
/// factors until it's at most `max_width` wide.
pub fn viewable(pixels: &Pixels, max_width: u32) -> Option<Viewable> {
    let layout = Layout::of(pixels.format)?;
    let (stride, channels) = (layout.bytes(), layout.channels());
    let step = pixels.width.div_ceil(max_width).max(1) as usize;
    let (width, height) = ((pixels.width as usize / step).max(1), (pixels.height as usize / step).max(1));

    // Box-filtered floats first; ranges come from the same pass.
    let mut values = vec![[0f32; 4]; width * height];
    let mut ranges = vec![(f32::INFINITY, f32::NEG_INFINITY, 0f64, 0u64); channels];
    for y in 0..height {
        for x in 0..width {
            let mut sum = [0f32; 4];
            let mut count = 0f32;
            for sy in 0..step.min(pixels.height as usize - y * step) {
                for sx in 0..step.min(pixels.width as usize - x * step) {
                    let at = ((y * step + sy) * pixels.width as usize + x * step + sx) * stride;
                    let t = texel(layout, &pixels.data[at..at + stride]);
                    for c in 0..channels {
                        if t[c].is_finite() {
                            sum[c] += t[c];
                            let r = &mut ranges[c];
                            *r = (r.0.min(t[c]), r.1.max(t[c]), r.2 + t[c] as f64, r.3 + 1);
                        }
                    }
                    count += 1.0;
                }
            }
            values[y * width + x] = sum.map(|s| s / count);
        }
    }
    let ranges: Vec<(f32, f32, f32)> =
        ranges.iter().map(|&(lo, hi, sum, n)| if n == 0 { (0.0, 0.0, 0.0) } else { (lo, hi, (sum / n as f64) as f32) }).collect();

    let to_byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
    let stretch = |v: f32, (lo, hi, _): (f32, f32, f32)| if hi > lo { (v - lo) / (hi - lo) } else { 0.0 };
    let mut colour = Vec::with_capacity(width * height * 4);
    let note;
    if channels >= 3 {
        if layout.is_float() {
            // Reinhard, then roughly sRGB: enough to recognise an HDR image.
            note = "tone-mapped";
            for v in &values {
                colour.extend([0, 1, 2].map(|c| to_byte((v[c].max(0.0) / (1.0 + v[c].max(0.0))).powf(1.0 / 2.2))));
                colour.push(255);
            }
        } else {
            note = "as stored";
            for v in &values {
                colour.extend([to_byte(v[0]), to_byte(v[1]), to_byte(v[2]), 255]);
            }
        }
    } else if channels == 2 && layout != Layout::D24S8 {
        note = if layout.is_float() { "red and green stretched to range" } else { "as stored" };
        for v in &values {
            let (r, g) = if layout.is_float() { (stretch(v[0], ranges[0]), stretch(v[1], ranges[1])) } else { (v[0], v[1]) };
            colour.extend([to_byte(r), to_byte(g), 0, 255]);
        }
    } else {
        note = "stretched to range";
        for v in &values {
            let grey = to_byte(stretch(v[0], ranges[0]));
            colour.extend([grey, grey, grey, 255]);
        }
    }
    // The last channel on its own when it carries something: G-buffer masks,
    // or the stencil half of a depth buffer.
    let extra = match (channels, layout) {
        (4, _) => Some(3),
        (2, Layout::D24S8) => Some(1),
        _ => None,
    };
    let alpha = extra.filter(|&c| ranges[c].1 > ranges[c].0).map(|c| {
        values
            .iter()
            .flat_map(|v| {
                let grey = to_byte(if layout.is_float() { stretch(v[c], ranges[c]) } else { v[c] });
                [grey, grey, grey, 255]
            })
            .collect()
    });
    Some(Viewable { width: width as u32, height: height as u32, colour, alpha, ranges, note })
}

/// Copies one subresource of `texture` to CPU memory. `view_format` is the
/// format of the view the game uses on it, which is what makes sense of a
/// typeless texture. Multisampled colour is resolved first; multisampled
/// depth can't be, and comes back as an error.
pub unsafe fn read_texture(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    texture: &ID3D11Texture2D,
    subresource: u32,
    view_format: i32,
) -> anyhow::Result<Pixels> {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    texture.GetDesc(&mut desc);
    let format = if view_format != 0 { view_format } else { desc.Format.0 };
    let layout = Layout::of(format).with_context(|| format!("DXGI format {format} isn't read back"))?;
    let mip = subresource % desc.MipLevels.max(1);
    let (width, height) = ((desc.Width >> mip).max(1), (desc.Height >> mip).max(1));

    let single = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        MiscFlags: 0,
        ..desc
    };
    // Multisampled: resolve into a plain texture, then read that.
    let mut resolved: Option<ID3D11Texture2D> = None;
    if desc.SampleDesc.Count > 1 {
        anyhow::ensure!(layout != Layout::D24S8 && !matches!(format, 39 | 40), "multisampled depth can't be resolved");
        let resolve_desc = D3D11_TEXTURE2D_DESC { Format: DXGI_FORMAT(typed(format)), BindFlags: 0, CPUAccessFlags: 0, ..single };
        device.CreateTexture2D(&resolve_desc, None, Some(&mut resolved)).context("creating a resolve texture")?;
        context.ResolveSubresource(resolved.as_ref().unwrap(), 0, texture, subresource, DXGI_FORMAT(typed(format)));
    }
    let staging_desc = D3D11_TEXTURE2D_DESC {
        Format: if resolved.is_some() { DXGI_FORMAT(typed(format)) } else { desc.Format },
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        ..single
    };
    let mut staging: Option<ID3D11Texture2D> = None;
    device.CreateTexture2D(&staging_desc, None, Some(&mut staging)).context("creating a staging texture")?;
    let staging = staging.context("no staging texture")?;
    match &resolved {
        Some(resolved) => context.CopyResource(&staging, resolved),
        None => context.CopySubresourceRegion(&staging, 0, 0, 0, 0, texture, subresource, None),
    }
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).context("mapping the staging texture")?;
    let row = width as usize * layout.bytes();
    let mut data = Vec::with_capacity(row * height as usize);
    for y in 0..height as usize {
        data.extend_from_slice(std::slice::from_raw_parts((mapped.pData as *const u8).add(y * mapped.RowPitch as usize), row));
    }
    context.Unmap(&staging, 0);
    Ok(Pixels { width, height, format, data })
}

/// A buffer on its way back from the GPU: the buffer (held, so that its
/// address stays its own), the copy of it, and the frame the copy was asked
/// for in.
struct Coming {
    source: ID3D11Buffer,
    staging: ID3D11Buffer,
    asked: u32,
}

/// The buffers on their way back, and the frame now.
struct Arrivals {
    coming: Vec<Coming>,
    frame: u32,
}

// Touched only on the game's render thread, under the mutex.
unsafe impl Send for Arrivals {}

static ARRIVALS: Mutex<Arrivals> = Mutex::new(Arrivals { coming: Vec::new(), frame: 0 });
/// Copies waiting at once, at most; and frames a copy is waited for before
/// it is given up (its buffer no longer drawn, say).
const MOST_COMING: usize = 256;
const GIVEN_UP_AFTER: u32 = 120;

/// `buffer`'s contents as a copy asked for at an earlier call has them, if
/// the GPU has made it by now; else `None`, and the copy is asked for if it
/// hasn't been. Never waits for the GPU. [`read_buffer`] does, for all the
/// work queued before it: with ray tracing on that was 20 ms and more in
/// the middle of the game's frame, most of the stutter of a walk through the
/// desert (2026-10-26).
pub unsafe fn read_buffer_soon(device: &ID3D11Device, context: &ID3D11DeviceContext, buffer: &ID3D11Buffer) -> Option<Vec<u8>> {
    let mut arrivals = ARRIVALS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(at) = arrivals.coming.iter().position(|coming| coming.source.as_raw() == buffer.as_raw()) {
        let coming = &arrivals.coming[at];
        let mut desc = D3D11_BUFFER_DESC::default();
        coming.staging.GetDesc(&mut desc);
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // Not there yet is an error here: DXGI_ERROR_WAS_STILL_DRAWING.
        context.Map(&coming.staging, 0, D3D11_MAP_READ, D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32, Some(&mut mapped)).ok()?;
        let data = std::slice::from_raw_parts(mapped.pData as *const u8, desc.ByteWidth as usize).to_vec();
        context.Unmap(&coming.staging, 0);
        arrivals.coming.swap_remove(at);
        return Some(data);
    }
    if arrivals.coming.len() >= MOST_COMING {
        return None;
    }
    let mut desc = D3D11_BUFFER_DESC::default();
    buffer.GetDesc(&mut desc);
    let staging_desc = D3D11_BUFFER_DESC { ByteWidth: desc.ByteWidth, Usage: D3D11_USAGE_STAGING, BindFlags: 0, CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32, MiscFlags: 0, StructureByteStride: 0 };
    let mut staging: Option<ID3D11Buffer> = None;
    device.CreateBuffer(&staging_desc, None, Some(&mut staging)).ok()?;
    let staging = staging?;
    context.CopyResource(&staging, buffer);
    let asked = arrivals.frame;
    arrivals.coming.push(Coming { source: buffer.clone(), staging, asked });
    None
}

/// Called at every `Present`: copies waited for too long are given up.
pub fn frame_ended() {
    let mut arrivals = ARRIVALS.lock().unwrap_or_else(|e| e.into_inner());
    arrivals.frame = arrivals.frame.wrapping_add(1);
    let now = arrivals.frame;
    arrivals.coming.retain(|coming| now.wrapping_sub(coming.asked) <= GIVEN_UP_AFTER);
}

/// Copies a buffer (a constant buffer, say) to CPU memory, waiting for the
/// GPU to get that far.
pub unsafe fn read_buffer(device: &ID3D11Device, context: &ID3D11DeviceContext, buffer: &ID3D11Buffer) -> anyhow::Result<Vec<u8>> {
    let mut desc = D3D11_BUFFER_DESC::default();
    buffer.GetDesc(&mut desc);
    let staging_desc = D3D11_BUFFER_DESC {
        ByteWidth: desc.ByteWidth,
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        MiscFlags: 0,
        StructureByteStride: 0,
    };
    let mut staging: Option<ID3D11Buffer> = None;
    device.CreateBuffer(&staging_desc, None, Some(&mut staging)).context("creating a staging buffer")?;
    let staging = staging.context("no staging buffer")?;
    context.CopyResource(&staging, buffer);
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).context("mapping the staging buffer")?;
    let data = std::slice::from_raw_parts(mapped.pData as *const u8, desc.ByteWidth as usize).to_vec();
    context.Unmap(&staging, 0);
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_and_small_floats_decode() {
        assert_eq!(half(0x3c00), 1.0);
        assert_eq!(half(0xc000), -2.0);
        assert_eq!(half(0x3800), 0.5);
        assert_eq!(half(0), 0.0);
        // 11-bit: exponent 15 is 1.0; mantissa 32/64 adds a half.
        assert_eq!(small_float(15 << 6, 6), 1.0);
        assert_eq!(small_float(15 << 6 | 32, 6), 1.5);
        assert_eq!(small_float(16 << 5, 5), 2.0);
    }

    #[test]
    fn depth_is_stretched_and_its_range_reported() {
        // Two texels of D24S8: depth 0.25 and 0.75, stencil 0 and 255.
        let depth = |d: f32, stencil: u32| ((d * 16_777_215.0) as u32 | stencil << 24).to_le_bytes();
        let data = [depth(0.25, 0), depth(0.75, 255)].concat();
        let view = viewable(&Pixels { width: 2, height: 1, format: 45, data }, 64).unwrap();
        assert!((view.ranges[0].0 - 0.25).abs() < 1e-4 && (view.ranges[0].1 - 0.75).abs() < 1e-4);
        assert_eq!(&view.colour[..8], &[0, 0, 0, 255, 255, 255, 255, 255]);
        assert_eq!(view.note, "stretched to range");
        assert_eq!(view.alpha.unwrap()[..8], [0, 0, 0, 255, 255, 255, 255, 255]);
    }

    #[test]
    fn wide_images_shrink_by_whole_factors() {
        let data = vec![255u8; 8 * 4 * 4];
        let view = viewable(&Pixels { width: 8, height: 4, format: 28, data }, 4).unwrap();
        assert_eq!((view.width, view.height), (4, 2));
        assert_eq!(&view.colour[..4], &[255, 255, 255, 255]);
        assert!(view.alpha.is_none(), "constant alpha isn't worth a second image");
    }
}
