//! DDS images, as stored back to back inside `.wtp` texture packs.
//!
//! Both the legacy header (FourCC `DXT1`/`DXT5`/…) and the `DX10` extension
//! are read. Pixel data is layer-major: every mip of layer 0, then every mip
//! of layer 1, and so on (a cubemap has six layers).

use crate::bin::{bad, Bin};
use crate::Result;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Format {
    Bc1,
    Bc2,
    Bc3,
    Bc4,
    Bc5,
    Bc6h,
    Bc7,
    Rgba8,
    Bgra8,
    R8,
}

impl Format {
    /// Bytes per 4×4 block, for block-compressed formats.
    pub fn block_bytes(self) -> Option<usize> {
        match self {
            Format::Bc1 | Format::Bc4 => Some(8),
            Format::Bc2 | Format::Bc3 | Format::Bc5 | Format::Bc6h | Format::Bc7 => Some(16),
            Format::Rgba8 | Format::Bgra8 | Format::R8 => None,
        }
    }

    pub fn pixel_bytes(self) -> Option<usize> {
        match self {
            Format::Rgba8 | Format::Bgra8 => Some(4),
            Format::R8 => Some(1),
            _ => None,
        }
    }

    /// Size in bytes of one `width × height` image.
    pub fn image_size(self, width: u32, height: u32) -> usize {
        let (w, h) = (width.max(1) as usize, height.max(1) as usize);
        match self.block_bytes() {
            Some(block) => w.div_ceil(4) * h.div_ceil(4) * block,
            None => w * h * self.pixel_bytes().unwrap(),
        }
    }

    /// A `DXGI_FORMAT` code, returned as (format, is_srgb).
    pub fn from_dxgi(code: u32) -> Option<(Format, bool)> {
        Some(match code {
            28 => (Format::Rgba8, false),
            29 => (Format::Rgba8, true),
            61 => (Format::R8, false),
            71 => (Format::Bc1, false),
            72 => (Format::Bc1, true),
            74 => (Format::Bc2, false),
            75 => (Format::Bc2, true),
            77 => (Format::Bc3, false),
            78 => (Format::Bc3, true),
            80 => (Format::Bc4, false),
            83 => (Format::Bc5, false),
            87 => (Format::Bgra8, false),
            91 => (Format::Bgra8, true),
            95 => (Format::Bc6h, false),
            98 => (Format::Bc7, false),
            99 => (Format::Bc7, true),
            _ => return None,
        })
    }

    /// The `DXGI_FORMAT` code for this layout, read as sRGB or not. `None`
    /// when the format has no sRGB variant and one was asked for.
    pub fn to_dxgi(self, srgb: bool) -> Option<u32> {
        let (linear, as_srgb) = match self {
            Format::Rgba8 => (28, Some(29)),
            Format::R8 => (61, None),
            Format::Bc1 => (71, Some(72)),
            Format::Bc2 => (74, Some(75)),
            Format::Bc3 => (77, Some(78)),
            Format::Bc4 => (80, None),
            Format::Bc5 => (83, None),
            Format::Bgra8 => (87, Some(91)),
            Format::Bc6h => (95, None),
            Format::Bc7 => (98, Some(99)),
        };
        if srgb { as_srgb } else { Some(linear) }
    }

    /// The byte layout behind a `DXGI_FORMAT` code, whichever way its
    /// channels are interpreted: typeless, signed and sRGB variants included.
    pub fn from_dxgi_family(code: u32) -> Option<Format> {
        Some(match code {
            27..=32 => Format::Rgba8,
            60..=64 => Format::R8,
            70..=72 => Format::Bc1,
            73..=75 => Format::Bc2,
            76..=78 => Format::Bc3,
            79..=81 => Format::Bc4,
            82..=84 => Format::Bc5,
            87 | 88 | 90..=93 => Format::Bgra8,
            94..=96 => Format::Bc6h,
            97..=99 => Format::Bc7,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone)]
pub struct Texture {
    pub width: u32,
    pub height: u32,
    pub mip_count: u32,
    /// 6 per cube for cubemaps.
    pub layers: u32,
    pub cube: bool,
    pub format: Format,
    pub srgb: bool,
    pub data: Vec<u8>,
}

const DDSD_MIPMAPCOUNT: u32 = 0x2_0000;
const DDPF_FOURCC: u32 = 0x4;
const DDPF_RGB: u32 = 0x40;
const DDPF_LUMINANCE: u32 = 0x2_0000;
const DDSCAPS2_CUBEMAP: u32 = 0x200;
const DX10_MISC_TEXTURECUBE: u32 = 0x4;

/// Mip 0 of layer 0 of the DDS in `buf`, without copying anything: (width,
/// height, format, bytes).
pub fn top_mip(buf: &[u8]) -> Result<(u32, u32, Format, &[u8])> {
    let (tex, data_at) = Texture::parse_header(buf)?;
    let bytes = Bin::new(buf, "DDS").bytes(data_at, tex.format.image_size(tex.width, tex.height))?;
    Ok((tex.width, tex.height, tex.format, bytes))
}

/// Everything about the DDS in `buf` but its pixels (`data` is empty), and
/// where in `buf` the pixels start.
pub fn header(buf: &[u8]) -> Result<(Texture, usize)> {
    Texture::parse_header(buf)
}

impl Texture {
    pub fn parse_dds(buf: &[u8]) -> Result<Texture> {
        let (mut tex, data_at) = Self::parse_header(buf)?;
        let size = tex.layer_size() * tex.layers as usize;
        tex.data = Bin::new(buf, "DDS").bytes(data_at, size)?.to_vec();
        Ok(tex)
    }

    /// Everything but the pixels, and where in `buf` the pixels start.
    fn parse_header(buf: &[u8]) -> Result<(Texture, usize)> {
        let b = Bin::new(buf, "DDS");
        if b.bytes(0, 4)? != b"DDS " {
            return Err(bad("missing DDS magic"));
        }
        let flags = b.u32(8)?;
        let height = b.u32(12)?;
        let width = b.u32(16)?;
        let mips = b.u32(28)?;
        let mip_count = if flags & DDSD_MIPMAPCOUNT != 0 { mips.max(1) } else { 1 };
        let pf_flags = b.u32(80)?;
        let fourcc = b.bytes(84, 4)?;
        let caps2 = b.u32(112)?;

        let mut cube = caps2 & DDSCAPS2_CUBEMAP != 0;
        let mut array = 1;
        let mut data_at = 128;
        let (format, srgb) = if pf_flags & DDPF_FOURCC != 0 {
            match fourcc {
                b"DXT1" => (Format::Bc1, false),
                b"DXT2" | b"DXT3" => (Format::Bc2, false),
                b"DXT4" | b"DXT5" => (Format::Bc3, false),
                b"ATI1" | b"BC4U" => (Format::Bc4, false),
                b"ATI2" | b"BC5U" => (Format::Bc5, false),
                b"DX10" => {
                    let code = b.u32(128)?;
                    cube |= b.u32(136)? & DX10_MISC_TEXTURECUBE != 0;
                    array = b.u32(140)?.max(1);
                    data_at = 148;
                    Format::from_dxgi(code).ok_or_else(|| bad(format!("unsupported DXGI format {code}")))?
                }
                other => return Err(bad(format!("unsupported DDS FourCC {:?}", String::from_utf8_lossy(other)))),
            }
        } else if pf_flags & DDPF_RGB != 0 && b.u32(88)? == 32 {
            match b.u32(92)? {
                0x0000_00ff => (Format::Rgba8, false),
                0x00ff_0000 => (Format::Bgra8, false),
                mask => return Err(bad(format!("unsupported 32-bit DDS channel layout (red mask {mask:#x})"))),
            }
        } else if pf_flags & DDPF_LUMINANCE != 0 && b.u32(88)? == 8 {
            (Format::R8, false)
        } else {
            return Err(bad(format!("unsupported DDS pixel format (flags {pf_flags:#x})")));
        };

        let layers = if cube { array * 6 } else { array };
        Ok((Texture { width, height, mip_count, layers, cube, format, srgb, data: Vec::new() }, data_at))
    }

    pub fn mip_extent(&self, mip: u32) -> (u32, u32) {
        ((self.width >> mip).max(1), (self.height >> mip).max(1))
    }

    fn layer_size(&self) -> usize {
        (0..self.mip_count)
            .map(|m| {
                let (w, h) = self.mip_extent(m);
                self.format.image_size(w, h)
            })
            .sum()
    }

    /// Bytes from one row of mip `mip` to the next: a row of blocks for
    /// block-compressed formats, a row of pixels otherwise.
    pub fn row_pitch(&self, mip: u32) -> usize {
        let width = self.mip_extent(mip).0 as usize;
        match self.format.block_bytes() {
            Some(block) => width.div_ceil(4) * block,
            None => width * self.format.pixel_bytes().unwrap(),
        }
    }

    /// The texture as a `.dds` file, with the `DX10` header extension (the
    /// only way to name BC7 or sRGB).
    pub fn to_dds(&self) -> Vec<u8> {
        let compressed = self.format.block_bytes().is_some();
        let mut f = Vec::with_capacity(148 + self.data.len());
        let put = |f: &mut Vec<u8>, values: &[u32]| values.iter().for_each(|v| f.extend(v.to_le_bytes()));
        f.extend(b"DDS ");
        // CAPS | HEIGHT | WIDTH | PIXELFORMAT | MIPMAPCOUNT, then LINEARSIZE or PITCH.
        let flags = 0x1007 | DDSD_MIPMAPCOUNT | if compressed { 0x8_0000 } else { 0x8 };
        let pitch_or_size = if compressed { self.format.image_size(self.width, self.height) } else { self.row_pitch(0) };
        put(&mut f, &[124, flags, self.height, self.width, pitch_or_size as u32, 0, self.mip_count]);
        put(&mut f, &[0; 11]);
        put(&mut f, &[32, DDPF_FOURCC]);
        f.extend(b"DX10");
        put(&mut f, &[0; 5]);
        // TEXTURE, plus COMPLEX | MIPMAP when there's more than one surface.
        let caps = 0x1000 | if self.mip_count > 1 || self.layers > 1 { 0x40_0008 } else { 0 };
        put(&mut f, &[caps, if self.cube { 0xfe00 } else { 0 }, 0, 0, 0]);
        let dxgi = self.format.to_dxgi(self.srgb).or(self.format.to_dxgi(false)).unwrap();
        let array = if self.cube { self.layers / 6 } else { self.layers };
        // Format, dimension (3 = 2D texture), misc flags, array size, alpha mode.
        put(&mut f, &[dxgi, 3, if self.cube { DX10_MISC_TEXTURECUBE } else { 0 }, array, 0]);
        f.extend(&self.data);
        f
    }

    /// Mip `mip` of layer `layer` as RGBA8, for the formats the game ships
    /// (BC1, BC2, BC3 and uncompressed). `None` for the rest.
    pub fn decode_rgba8(&self, layer: u32, mip: u32) -> Option<Vec<u8>> {
        let (width, height) = self.mip_extent(mip);
        let (w, h) = (width as usize, height as usize);
        let src = self.level(layer, mip);
        match self.format {
            Format::Rgba8 => Some(src.to_vec()),
            Format::Bgra8 => Some(src.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0], p[3]]).collect()),
            Format::Bc1 | Format::Bc2 | Format::Bc3 => {
                let block_bytes = self.format.block_bytes().unwrap();
                let mut out = vec![0u8; w * h * 4];
                for (i, block) in src.chunks_exact(block_bytes).enumerate() {
                    let (bx, by) = (i % w.div_ceil(4) * 4, i / w.div_ceil(4) * 4);
                    let texels = match self.format {
                        Format::Bc1 => decode_bc1(block, true),
                        Format::Bc2 => decode_bc2(block),
                        _ => decode_bc3(block),
                    };
                    for (t, texel) in texels.iter().enumerate() {
                        let (x, y) = (bx + t % 4, by + t / 4);
                        if x < w && y < h {
                            out[(y * w + x) * 4..][..4].copy_from_slice(texel);
                        }
                    }
                }
                Some(out)
            }
            _ => None,
        }
    }

    /// The bytes of one mip of one layer.
    pub fn level(&self, layer: u32, mip: u32) -> &[u8] {
        let mut at = self.layer_size() * layer as usize;
        for m in 0..mip {
            let (w, h) = self.mip_extent(m);
            at += self.format.image_size(w, h);
        }
        let (w, h) = self.mip_extent(mip);
        &self.data[at..at + self.format.image_size(w, h)]
    }
}

/// The 16 texels of a BC1 colour block. `punch_through` allows the
/// three-colour mode with transparent black; BC3's colour block never uses it.
fn decode_bc1(block: &[u8], punch_through: bool) -> [[u8; 4]; 16] {
    let c0 = u16::from_le_bytes([block[0], block[1]]);
    let c1 = u16::from_le_bytes([block[2], block[3]]);
    let expand = |c: u16| {
        let (r, g, b) = ((c >> 11) as u32, ((c >> 5) & 63) as u32, (c & 31) as u32);
        [(r << 3 | r >> 2) as u32, (g << 2 | g >> 4) as u32, (b << 3 | b >> 2) as u32]
    };
    let (a, b) = (expand(c0), expand(c1));
    let mix = |wa: u32, wb: u32, alpha: u8| {
        let d = wa + wb;
        [((a[0] * wa + b[0] * wb) / d) as u8, ((a[1] * wa + b[1] * wb) / d) as u8, ((a[2] * wa + b[2] * wb) / d) as u8, alpha]
    };
    let palette = if c0 > c1 || !punch_through {
        [mix(1, 0, 255), mix(0, 1, 255), mix(2, 1, 255), mix(1, 2, 255)]
    } else {
        [mix(1, 0, 255), mix(0, 1, 255), mix(1, 1, 255), [0, 0, 0, 0]]
    };
    let bits = u32::from_le_bytes([block[4], block[5], block[6], block[7]]);
    std::array::from_fn(|i| palette[(bits >> (2 * i) & 3) as usize])
}

/// The 16 texels of a BC2 block: 4-bit alpha as it is, then a BC1 colour block.
fn decode_bc2(block: &[u8]) -> [[u8; 4]; 16] {
    let mut texels = decode_bc1(&block[8..], false);
    for (i, texel) in texels.iter_mut().enumerate() {
        let a = block[i / 2] >> (4 * (i % 2)) & 15;
        texel[3] = a << 4 | a;
    }
    texels
}

/// The 16 texels of a BC3 block: interpolated alpha, then a BC1 colour block.
fn decode_bc3(block: &[u8]) -> [[u8; 4]; 16] {
    let (a0, a1) = (block[0] as u32, block[1] as u32);
    let alpha = |index: u64| -> u8 {
        let i = index as u32;
        (match (i, a0 > a1) {
            (0, _) => a0,
            (1, _) => a1,
            (_, true) => ((8 - i) * a0 + (i - 1) * a1) / 7,
            (6, false) => 0,
            (7, false) => 255,
            (_, false) => ((6 - i) * a0 + (i - 1) * a1) / 5,
        }) as u8
    };
    let bits = block[2..8].iter().rev().fold(0u64, |acc, &b| acc << 8 | b as u64);
    let mut texels = decode_bc1(&block[8..], false);
    for (i, texel) in texels.iter_mut().enumerate() {
        texel[3] = alpha(bits >> (3 * i) & 7);
    }
    texels
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn written_dds_reads_back_the_same() {
        let tex = Texture {
            width: 8,
            height: 4,
            mip_count: 2,
            layers: 1,
            cube: false,
            format: Format::Bc7,
            srgb: true,
            data: (0..48u8).collect(),
        };
        let back = Texture::parse_dds(&tex.to_dds()).unwrap();
        assert_eq!((back.width, back.height, back.mip_count, back.layers), (8, 4, 2, 1));
        assert_eq!((back.format, back.srgb, back.cube), (Format::Bc7, true, false));
        assert_eq!(back.data, tex.data);
        assert_eq!(tex.row_pitch(0), 32);
    }

    #[test]
    fn bc1_and_bc3_decode() {
        // Endpoints pure red and pure blue; the first texel uses the first
        // endpoint, the second the second, the third the 2:1 mix.
        let colour = [0x00, 0xf8, 0x1f, 0x00, 0b0010_0100, 0, 0, 0];
        let bc1 = Texture { width: 4, height: 4, mip_count: 1, layers: 1, cube: false, format: Format::Bc1, srgb: false, data: colour.to_vec() };
        let pixels = bc1.decode_rgba8(0, 0).unwrap();
        assert_eq!(&pixels[0..4], &[255, 0, 0, 255]);
        assert_eq!(&pixels[4..8], &[0, 0, 255, 255]);
        assert_eq!(&pixels[8..12], &[170, 0, 85, 255]);

        // Alpha endpoints 255 and 0, first texel index 0 (255), second index 1 (0).
        let mut block = vec![255, 0, 0b0000_1000, 0, 0, 0, 0, 0];
        block.extend(colour);
        let bc3 = Texture { format: Format::Bc3, data: block, ..bc1 };
        let pixels = bc3.decode_rgba8(0, 0).unwrap();
        assert_eq!(&pixels[0..4], &[255, 0, 0, 255]);
        assert_eq!(&pixels[4..8], &[0, 0, 255, 0]);
    }

    fn header(width: u32, height: u32, mips: u32, fourcc: &[u8; 4]) -> Vec<u8> {
        let mut h = vec![0u8; 128];
        h[..4].copy_from_slice(b"DDS ");
        h[4..8].copy_from_slice(&124u32.to_le_bytes());
        h[8..12].copy_from_slice(&(0x1007 | DDSD_MIPMAPCOUNT).to_le_bytes());
        h[12..16].copy_from_slice(&height.to_le_bytes());
        h[16..20].copy_from_slice(&width.to_le_bytes());
        h[28..32].copy_from_slice(&mips.to_le_bytes());
        h[76..80].copy_from_slice(&32u32.to_le_bytes());
        h[80..84].copy_from_slice(&DDPF_FOURCC.to_le_bytes());
        h[84..88].copy_from_slice(fourcc);
        h
    }

    #[test]
    fn bc3_mip_chain() {
        // 8×8 BC3 with 4 mips: 2×2 blocks, then 1 block for 4×4, 2×2 and 1×1.
        let mut f = header(8, 8, 4, b"DXT5");
        let sizes = [64, 16, 16, 16];
        for (i, n) in sizes.iter().enumerate() {
            f.extend(std::iter::repeat_n(i as u8, *n));
        }
        let t = Texture::parse_dds(&f).unwrap();
        assert_eq!((t.format, t.mip_count, t.layers), (Format::Bc3, 4, 1));
        assert_eq!(t.data.len(), 112);
        assert_eq!(t.level(0, 2), &[2u8; 16]);
        assert_eq!(t.mip_extent(3), (1, 1));
    }

    #[test]
    fn top_mip_borrows_the_first_level() {
        let mut f = header(8, 8, 2, b"DXT1");
        f.extend([7u8; 32]);
        f.extend([9u8; 8]);
        let (w, h, format, bytes) = top_mip(&f).unwrap();
        assert_eq!((w, h, format), (8, 8, Format::Bc1));
        assert_eq!(bytes, &[7u8; 32]);
    }

    #[test]
    fn dxgi_families_cover_typeless_and_srgb() {
        for code in [70, 71, 72] {
            assert_eq!(Format::from_dxgi_family(code), Some(Format::Bc1));
        }
        assert_eq!(Format::from_dxgi_family(76), Some(Format::Bc3));
        assert_eq!(Format::from_dxgi_family(27), Some(Format::Rgba8));
        assert_eq!(Format::from_dxgi_family(45), None);
    }

    #[test]
    fn truncated_data_is_an_error() {
        let mut f = header(8, 8, 1, b"DXT1");
        f.extend([0u8; 16]);
        assert!(Texture::parse_dds(&f).is_err());
    }
}
