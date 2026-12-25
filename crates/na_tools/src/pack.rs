//! Turning images into replacement textures: mip chain, then block
//! compression (Intel's ISPC compressor).

use na_archive::{Error, Result};
use na_formats::dds::{Format, Texture};
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoding {
    /// Best quality per byte; what replacements should normally use.
    Bc7,
    Bc3,
    Bc1,
    /// Uncompressed: four to eight times the memory of the others.
    Rgba8,
}

impl Encoding {
    pub fn parse(name: &str) -> Option<Encoding> {
        Some(match name {
            "bc7" => Encoding::Bc7,
            "bc3" => Encoding::Bc3,
            "bc1" => Encoding::Bc1,
            "rgba8" => Encoding::Rgba8,
            _ => return None,
        })
    }
}

pub struct Image {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

fn srgb_to_linear(value: u8) -> f32 {
    static TABLE: OnceLock<[f32; 256]> = OnceLock::new();
    TABLE.get_or_init(|| {
        std::array::from_fn(|i| {
            let c = i as f32 / 255.0;
            if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
        })
    })[value as usize]
}

fn linear_to_srgb(value: f32) -> u8 {
    let c = if value <= 0.003_130_8 { value * 12.92 } else { 1.055 * value.powf(1.0 / 2.4) - 0.055 };
    (c.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

/// The next mip down: each texel the average of the 2x2 above it.
///
/// For `colour` images the average is taken in linear light, and weighted by
/// alpha so that the colour of transparent texels (usually junk) doesn't
/// bleed into the edges of cut-out shapes. Data images (normals, masks) are
/// averaged channel by channel as stored.
fn half(image: &Image, colour: bool) -> Image {
    let (width, height) = ((image.width / 2).max(1), (image.height / 2).max(1));
    let texel = |x: u32, y: u32| {
        let at = ((y.min(image.height - 1) * image.width + x.min(image.width - 1)) * 4) as usize;
        &image.rgba[at..at + 4]
    };
    let mut rgba = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            let four = [texel(2 * x, 2 * y), texel(2 * x + 1, 2 * y), texel(2 * x, 2 * y + 1), texel(2 * x + 1, 2 * y + 1)];
            let alpha: f32 = four.iter().map(|t| t[3] as f32).sum::<f32>() / 4.0;
            if colour {
                // A sliver of weight for fully transparent texels keeps an
                // all-transparent 2x2 from dividing by zero.
                let weights = four.map(|t| t[3] as f32 + 0.25);
                let total: f32 = weights.iter().sum();
                for channel in 0..3 {
                    let sum: f32 = four.iter().zip(weights).map(|(t, w)| srgb_to_linear(t[channel]) * w).sum();
                    rgba.push(linear_to_srgb(sum / total));
                }
            } else {
                for channel in 0..3 {
                    rgba.push((four.iter().map(|t| t[channel] as f32).sum::<f32>() / 4.0 + 0.5) as u8);
                }
            }
            rgba.push((alpha + 0.5) as u8);
        }
    }
    Image { width, height, rgba }
}

/// `image` grown to a multiple of 4 in each direction by repeating its last
/// row and column, as block compressors need.
fn padded_to_blocks(image: &Image) -> Image {
    let (width, height) = (image.width.div_ceil(4) * 4, image.height.div_ceil(4) * 4);
    if (width, height) == (image.width, image.height) {
        return Image { width, height, rgba: image.rgba.clone() };
    }
    let mut rgba = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            let at = ((y.min(image.height - 1) * image.width + x.min(image.width - 1)) * 4) as usize;
            rgba.extend(&image.rgba[at..at + 4]);
        }
    }
    Image { width, height, rgba }
}

fn encode(image: &Image, encoding: Encoding) -> Vec<u8> {
    use intel_tex_2::{bc1, bc3, bc7, RgbaSurface};
    if encoding == Encoding::Rgba8 {
        return image.rgba.clone();
    }
    let padded = padded_to_blocks(image);
    let surface = RgbaSurface { data: &padded.rgba, width: padded.width, height: padded.height, stride: padded.width * 4 };
    match encoding {
        Encoding::Bc7 => {
            let opaque = padded.rgba.chunks_exact(4).all(|p| p[3] == 255);
            let settings = if opaque { bc7::opaque_basic_settings() } else { bc7::alpha_basic_settings() };
            bc7::compress_blocks(&settings, &surface)
        }
        Encoding::Bc3 => bc3::compress_blocks(&surface),
        Encoding::Bc1 => bc1::compress_blocks(&surface),
        Encoding::Rgba8 => unreachable!(),
    }
}

/// A full replacement texture from one image: every mip down to 1x1, encoded.
pub fn build(image: Image, encoding: Encoding, colour: bool) -> Result<Texture> {
    if image.width == 0 || image.height == 0 || image.rgba.len() != (image.width * image.height * 4) as usize {
        return Err(Error::Format("empty or malformed image".into()));
    }
    if encoding != Encoding::Rgba8 && (image.width % 4 != 0 || image.height % 4 != 0) {
        return Err(Error::Format(format!(
            "{}x{}: block-compressed textures need a width and height that are multiples of 4",
            image.width, image.height
        )));
    }
    let format = match encoding {
        Encoding::Bc7 => Format::Bc7,
        Encoding::Bc3 => Format::Bc3,
        Encoding::Bc1 => Format::Bc1,
        Encoding::Rgba8 => Format::Rgba8,
    };
    let (width, height) = (image.width, image.height);
    let mut data = Vec::new();
    let mut mip_count = 0;
    let mut level = image;
    loop {
        data.extend(encode(&level, encoding));
        mip_count += 1;
        if level.width == 1 && level.height == 1 {
            break;
        }
        level = half(&level, colour);
    }
    Ok(Texture { width, height, mip_count, layers: 1, cube: false, format, srgb: colour, data })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flat(width: u32, height: u32, texel: [u8; 4]) -> Image {
        Image { width, height, rgba: texel.repeat((width * height) as usize) }
    }

    #[test]
    fn mip_chain_runs_down_to_one_texel() {
        let t = build(flat(16, 8, [10, 20, 30, 255]), Encoding::Rgba8, false).unwrap();
        assert_eq!((t.width, t.height, t.mip_count), (16, 8, 5));
        // 16x8, 8x4, 4x2, 2x1, 1x1
        assert_eq!(t.data.len(), (128 + 32 + 8 + 2 + 1) * 4);
        assert_eq!(t.level(0, 4), &[10, 20, 30, 255]);
    }

    #[test]
    fn colour_mips_average_in_linear_light() {
        // Black and white side by side: the sRGB value of 50% light is 188, not 128.
        let mut image = flat(2, 2, [0, 0, 0, 255]);
        for texel in [0, 2] {
            image.rgba[texel * 4..texel * 4 + 3].copy_from_slice(&[255, 255, 255]);
        }
        assert_eq!(half(&image, true).rgba, [188, 188, 188, 255]);
        assert_eq!(half(&image, false).rgba, [128, 128, 128, 255]);
    }

    #[test]
    fn transparent_texels_dont_tint_their_neighbours() {
        // One opaque red texel among three transparent green ones.
        let mut image = flat(2, 2, [0, 255, 0, 0]);
        image.rgba[..4].copy_from_slice(&[255, 0, 0, 255]);
        let mip = half(&image, true).rgba;
        assert!(mip[0] > 250 && mip[1] < 20, "{mip:?}");
        assert_eq!(mip[3], 64);
    }

    #[test]
    fn block_formats_encode_every_mip() {
        for (encoding, block) in [(Encoding::Bc7, 16), (Encoding::Bc3, 16), (Encoding::Bc1, 8)] {
            let t = build(flat(8, 8, [200, 100, 50, 255]), encoding, true).unwrap();
            // 8x8 is 4 blocks; 4x4, 2x2 and 1x1 are one block each.
            assert_eq!((t.mip_count, t.data.len()), (4, 7 * block), "{encoding:?}");
        }
        assert!(build(flat(6, 8, [0; 4]), Encoding::Bc7, true).is_err());
    }
}
