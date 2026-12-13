//! Images: PNG (every colour type, not interlaced) and binary PPM in, PNG out. Pixels are
//! `0xAARRGGBB`, row after row.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

use alloc::vec;
use alloc::vec::Vec;

/// Most pixels an image may have: what 256 MiB of them takes is too much for this system.
pub const MAX_PIXELS: usize = 24 * 1024 * 1024;

const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Neither a PNG nor a binary PPM.
    Unknown,
    /// Cut short or inconsistent.
    Damaged,
    /// Valid, but a form that is not read (interlaced).
    Unsupported,
    TooLarge,
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Error::Unknown => "not a PNG or PPM image",
            Error::Damaged => "the image is damaged",
            Error::Unsupported => "interlaced PNG images are not supported",
            Error::TooLarge => "the image is too large",
        })
    }
}

/// Read a PNG or PPM, told apart by how they begin.
pub fn decode(data: &[u8]) -> Result<Image, Error> {
    if data.starts_with(&SIGNATURE) {
        png(data)
    } else if data.starts_with(b"P6") {
        ppm(data)
    } else {
        Err(Error::Unknown)
    }
}

fn checked_size(width: usize, height: usize) -> Result<usize, Error> {
    let n = width.checked_mul(height).ok_or(Error::TooLarge)?;
    if n == 0 {
        Err(Error::Damaged)
    } else if n > MAX_PIXELS {
        Err(Error::TooLarge)
    } else {
        Ok(n)
    }
}

fn ppm(data: &[u8]) -> Result<Image, Error> {
    let mut at = 2;
    let mut number = || -> Option<usize> {
        loop {
            match data.get(at)? {
                b'#' => {
                    while *data.get(at)? != b'\n' {
                        at += 1;
                    }
                }
                c if c.is_ascii_whitespace() => at += 1,
                _ => break,
            }
        }
        let mut n = 0usize;
        while data.get(at)?.is_ascii_digit() {
            n = n.checked_mul(10)?.checked_add((data[at] - b'0') as usize)?;
            at += 1;
        }
        Some(n)
    };
    let (Some(width), Some(height), Some(max)) = (number(), number(), number()) else { return Err(Error::Damaged) };
    if max != 255 {
        return Err(Error::Unsupported);
    }
    let n = checked_size(width, height)?;
    // One white-space byte ends the header.
    let body = data.get(at + 1..at + 1 + n * 3).ok_or(Error::Damaged)?;
    let pixels = body.chunks_exact(3).map(|p| 0xFF00_0000 | u32::from(p[0]) << 16 | u32::from(p[1]) << 8 | u32::from(p[2])).collect();
    Ok(Image { width, height, pixels })
}

struct Header {
    width: usize,
    height: usize,
    depth: usize,
    color: u8,
}

fn channels(color: u8) -> Option<usize> {
    match color {
        0 | 3 => Some(1),
        2 => Some(3),
        4 => Some(2),
        6 => Some(4),
        _ => None,
    }
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let p = i32::from(a) + i32::from(b) - i32::from(c);
    let (pa, pb, pc) = ((p - i32::from(a)).abs(), (p - i32::from(b)).abs(), (p - i32::from(c)).abs());
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

fn png(data: &[u8]) -> Result<Image, Error> {
    let mut at = SIGNATURE.len();
    let mut header = None;
    let mut palette: Vec<u32> = Vec::new();
    // The one colour that is transparent, in images without an alpha channel.
    let mut clear: Vec<u16> = Vec::new();
    let mut compressed = Vec::new();
    loop {
        let length = u32::from_be_bytes(data.get(at..at + 4).ok_or(Error::Damaged)?.try_into().map_err(|_| Error::Damaged)?) as usize;
        let name = data.get(at + 4..at + 8).ok_or(Error::Damaged)?;
        let body = data.get(at + 8..at + 8 + length.min(data.len())).ok_or(Error::Damaged)?;
        at += 12 + length;
        match name {
            b"IHDR" => {
                if body.len() != 13 {
                    return Err(Error::Damaged);
                }
                if body[12] != 0 {
                    return Err(Error::Unsupported);
                }
                header = Some(Header {
                    width: u32::from_be_bytes([body[0], body[1], body[2], body[3]]) as usize,
                    height: u32::from_be_bytes([body[4], body[5], body[6], body[7]]) as usize,
                    depth: body[8] as usize,
                    color: body[9],
                });
            }
            b"PLTE" => palette = body.chunks_exact(3).map(|p| 0xFF00_0000 | u32::from(p[0]) << 16 | u32::from(p[1]) << 8 | u32::from(p[2])).collect(),
            b"tRNS" => match header.as_ref().map(|h| h.color) {
                Some(3) => {
                    for (entry, &alpha) in palette.iter_mut().zip(body) {
                        *entry = *entry & 0x00FF_FFFF | u32::from(alpha) << 24;
                    }
                }
                _ => clear = body.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect(),
            },
            b"IDAT" => compressed.extend_from_slice(body),
            b"IEND" => break,
            _ => {}
        }
    }
    let h = header.ok_or(Error::Damaged)?;
    let n = checked_size(h.width, h.height)?;
    let channels = channels(h.color).ok_or(Error::Damaged)?;
    let depth_fits = match h.color {
        0 => matches!(h.depth, 1 | 2 | 4 | 8 | 16),
        3 => matches!(h.depth, 1 | 2 | 4 | 8),
        _ => matches!(h.depth, 8 | 16),
    };
    if !depth_fits {
        return Err(Error::Damaged);
    }
    let row = (h.width * channels * h.depth).div_ceil(8);
    // Bytes back to the same channel of the pixel before.
    let step = (channels * h.depth).div_ceil(8);
    let size = (row + 1) * h.height;
    let mut raw = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(&compressed, size).map_err(|_| Error::Damaged)?;
    if raw.len() != size {
        return Err(Error::Damaged);
    }
    for y in 0..h.height {
        let start = y * (row + 1);
        let filter = raw[start];
        for x in 0..row {
            let i = start + 1 + x;
            let a = if x >= step { raw[i - step] } else { 0 };
            let b = if y > 0 { raw[i - row - 1] } else { 0 };
            let c = if y > 0 && x >= step { raw[i - row - 1 - step] } else { 0 };
            let add = match filter {
                0 => 0,
                1 => a,
                2 => b,
                3 => ((u16::from(a) + u16::from(b)) / 2) as u8,
                4 => paeth(a, b, c),
                _ => return Err(Error::Damaged),
            };
            raw[i] = raw[i].wrapping_add(add);
        }
    }
    let mut pixels = vec![0u32; n];
    for (y, out) in pixels.chunks_exact_mut(h.width).enumerate() {
        let line = &raw[y * (row + 1) + 1..(y + 1) * (row + 1)];
        // Sample `i` of the row, as stored (not scaled).
        let sample = |i: usize| -> u16 {
            match h.depth {
                16 => u16::from_be_bytes([line[2 * i], line[2 * i + 1]]),
                8 => u16::from(line[i]),
                d => u16::from(line[i * d / 8] >> (8 - d - i * d % 8)) & ((1 << d) - 1),
            }
        };
        let scale = |v: u16| -> u32 {
            match h.depth {
                16 => u32::from(v >> 8),
                8 => u32::from(v),
                d => u32::from(v) * 255 / ((1 << d) - 1),
            }
        };
        for (x, p) in out.iter_mut().enumerate() {
            let s = |c: usize| sample(x * channels + c);
            let argb = |a: u32, r: u32, g: u32, b: u32| a << 24 | r << 16 | g << 8 | b;
            *p = match h.color {
                0 => {
                    let v = s(0);
                    let g = scale(v);
                    argb(if clear.first() == Some(&v) { 0 } else { 255 }, g, g, g)
                }
                2 => {
                    let (r, g, b) = (s(0), s(1), s(2));
                    let a = if clear.len() == 3 && clear[0] == r && clear[1] == g && clear[2] == b { 0 } else { 255 };
                    argb(a, scale(r), scale(g), scale(b))
                }
                3 => *palette.get(s(0) as usize).ok_or(Error::Damaged)?,
                4 => {
                    let g = scale(s(0));
                    argb(scale(s(1)), g, g, g)
                }
                _ => argb(scale(s(3)), scale(s(0)), scale(s(1)), scale(s(2))),
            };
        }
    }
    Ok(Image { width: h.width, height: h.height, pixels })
}

fn crc(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (i, slot) in table.iter_mut().enumerate() {
        let mut c = i as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
        *slot = c;
    }
    !data.iter().fold(!0u32, |c, &b| table[((c ^ u32::from(b)) & 0xFF) as usize] ^ (c >> 8))
}

fn chunk(out: &mut Vec<u8>, name: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(name);
    out.extend_from_slice(body);
    let sum = crc(&out[start..]);
    out.extend_from_slice(&sum.to_be_bytes());
}

/// Write `pixels` (rows `stride` apart; alpha is not kept) as a PNG, favouring speed.
pub fn encode(pixels: &[u32], width: usize, height: usize, stride: usize) -> Vec<u8> {
    let mut raw = Vec::with_capacity((width * 3 + 1) * height);
    for y in 0..height {
        // Every row is stored as its difference from the one above, which suits screenshots.
        raw.push(2);
        for x in 0..width {
            let p = pixels[y * stride + x];
            let above = if y > 0 { pixels[(y - 1) * stride + x] } else { 0 };
            for shift in [16, 8, 0] {
                raw.push(((p >> shift) as u8).wrapping_sub((above >> shift) as u8));
            }
        }
    }
    let mut header = Vec::with_capacity(13);
    header.extend_from_slice(&(width as u32).to_be_bytes());
    header.extend_from_slice(&(height as u32).to_be_bytes());
    header.extend_from_slice(&[8, 2, 0, 0, 0]);
    let mut out = SIGNATURE.to_vec();
    chunk(&mut out, b"IHDR", &header);
    chunk(&mut out, b"IDAT", &miniz_oxide::deflate::compress_to_vec_zlib(&raw, 2));
    chunk(&mut out, b"IEND", &[]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_written_is_read_back() {
        let pixels: Vec<u32> = (0..7 * 5).map(|i| 0xFF00_0000 | i * 0x0007_0311).collect();
        let file = encode(&pixels, 6, 5, 7);
        let image = decode(&file).unwrap();
        assert_eq!((image.width, image.height), (6, 5));
        for y in 0..5 {
            assert_eq!(image.pixels[y * 6..y * 6 + 6], pixels[y * 7..y * 7 + 6]);
        }
    }

    #[test]
    fn a_palette_image_with_two_bits_a_pixel() {
        let mut out = SIGNATURE.to_vec();
        chunk(&mut out, b"IHDR", &[0, 0, 0, 3, 0, 0, 0, 1, 2, 3, 0, 0, 0]);
        chunk(&mut out, b"PLTE", &[1, 2, 3, 4, 5, 6, 7, 8, 9]);
        chunk(&mut out, b"tRNS", &[0]);
        chunk(&mut out, b"IDAT", &miniz_oxide::deflate::compress_to_vec_zlib(&[0, 0b00_01_10_00], 1));
        chunk(&mut out, b"IEND", &[]);
        assert_eq!(decode(&out).unwrap().pixels, [0x0001_0203, 0xFF04_0506, 0xFF07_0809]);
    }

    #[test]
    fn ppm_with_a_comment() {
        let image = decode(b"P6 # c\n2 1\n255\n\x01\x02\x03\x04\x05\x06").unwrap();
        assert_eq!(image.pixels, [0xFF01_0203, 0xFF04_0506]);
    }

    #[test]
    fn broken_files_are_refused() {
        assert_eq!(decode(b"GIF89a"), Err(Error::Unknown));
        let good = encode(&[0xFF00_0000; 4], 2, 2, 2);
        for cut in [8, 20, 40, good.len() - 13] {
            assert!(decode(&good[..cut]).is_err(), "{cut}");
        }
        assert_eq!(decode(b"P6\n100000 100000\n255\n"), Err(Error::TooLarge));
    }
}
