// Copyright (c) 2027 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! The QR code of the address of the sign-in page, as a PNG image for the wait page of the setup,
//! so that a phone can open the address with its camera.
//!
//! The PNG is 1-bit grayscale with one stored (not compressed) deflate block per 65535 bytes: a
//! QR code has few pixels, and the encoder needs no crate. The address holds the nonce of the
//! page: never log it, the image or its base64.

use log::debug;
use qrcodegen::{QrCode, QrCodeEcc, QrSegment, Version};

/// The pixels of each side of one module.
pub const SCALE: usize = 6;
/// The light modules on each side of the code, as the QR standard asks.
pub const QUIET: i32 = 4;
/// The largest version of the code: 57 x 57 modules. The image of version 12 or larger goes
/// over [`MAX_IMAGE`].
pub const MAX_VERSION: u8 = 10;
/// The most base64 characters of an image of a setup page (ucr-integration
/// `Confirmation::image`). The library leaves out a larger image.
pub const MAX_IMAGE: usize = 32_768;

/// The first bytes of each PNG file.
const SIGNATURE: [u8; 8] = *b"\x89PNG\r\n\x1a\n";
/// The bytes of a chunk besides its data: length, type and CRC.
const CHUNK: usize = 12;
/// The bytes of the data of the `IHDR` chunk.
const IHDR: usize = 13;
/// The most bytes of a stored deflate block.
const MAX_STORED: usize = 0xFFFF;
/// The zlib header: deflate with a 32 KiB window, no dictionary, fastest level.
const ZLIB_HEADER: [u8; 2] = [0x78, 0x01];

const _: () = assert!(image_len(MAX_VERSION) <= MAX_IMAGE);

/// The QR code of `text` with the error correction level medium, as a base64 PNG. `None`, with
/// a debug line, when `text` needs a version over [`MAX_VERSION`].
pub fn png_base64(text: &str) -> Option<String> {
    let segments = QrSegment::make_segments(text);
    let code = QrCode::encode_segments_advanced(
        &segments,
        QrCodeEcc::Medium,
        Version::MIN,
        Version::new(MAX_VERSION),
        None,
        false,
    );
    let Ok(code) = code else {
        debug!("The address of the sign-in page is too long for a QR code");
        return None;
    };
    Some(base64(&png(&code)))
}

/// The pixels of each side of the image of a code of `version`.
const fn pixels(version: u8) -> usize {
    (17 + 4 * version as usize + 2 * QUIET as usize) * SCALE
}

/// The bytes of one row of the image data of an image `width` pixels wide: the filter type and
/// 8 pixels in each byte.
const fn row_len(width: usize) -> usize {
    1 + width.div_ceil(8)
}

/// The bytes of the zlib stream of `raw` bytes.
const fn zlib_len(raw: usize) -> usize {
    let blocks = if raw == 0 {
        1
    } else {
        raw.div_ceil(MAX_STORED)
    };
    ZLIB_HEADER.len() + blocks * 5 + raw + 4
}

/// The bytes of the PNG of an image `width` pixels on each side.
const fn png_len(width: usize) -> usize {
    SIGNATURE.len() + CHUNK + IHDR + CHUNK + zlib_len(row_len(width) * width) + CHUNK
}

/// The base64 characters of the image of a code of `version`.
const fn image_len(version: u8) -> usize {
    png_len(pixels(version)).div_ceil(3) * 4
}

/// The PNG of `code` with a quiet zone of [`QUIET`] modules and [`SCALE`] pixels for each side of
/// a module: black for a dark module, white else.
fn png(code: &QrCode) -> Vec<u8> {
    let modules = code.size() + 2 * QUIET;
    let width = modules as usize * SCALE;
    let row = row_len(width);
    let mut raw = Vec::with_capacity(row * width);
    // Filter type 0, and a set bit for each white pixel.
    let mut line = vec![0_u8; row];
    for y in 0..modules {
        line.fill(0);
        for x in 0..modules {
            // Out of the code, `get_module` is light: the quiet zone.
            if code.get_module(x - QUIET, y - QUIET) {
                continue;
            }
            let first = x as usize * SCALE;
            for pixel in first..first + SCALE {
                line[1 + pixel / 8] |= 0x80 >> (pixel % 8);
            }
        }
        for _ in 0..SCALE {
            raw.extend_from_slice(&line);
        }
    }
    let side = (width as u32).to_be_bytes();
    let mut ihdr = [0_u8; IHDR];
    ihdr[..4].copy_from_slice(&side);
    ihdr[4..8].copy_from_slice(&side);
    // Bit depth 1, grayscale; deflate, filter method 0, no interlace.
    ihdr[8..].copy_from_slice(&[1, 0, 0, 0, 0]);
    let mut png = Vec::with_capacity(png_len(width));
    png.extend_from_slice(&SIGNATURE);
    chunk(&mut png, *b"IHDR", |out| out.extend_from_slice(&ihdr));
    chunk(&mut png, *b"IDAT", |out| zlib(out, &raw));
    chunk(&mut png, *b"IEND", |_| {});
    png
}

/// Append a chunk of `kind` whose data `write` appends, with its length and CRC.
fn chunk(png: &mut Vec<u8>, kind: [u8; 4], write: impl FnOnce(&mut Vec<u8>)) {
    let start = png.len();
    png.extend_from_slice(&[0; 4]);
    png.extend_from_slice(&kind);
    write(png);
    let len = (png.len() - start - 8) as u32;
    png[start..start + 4].copy_from_slice(&len.to_be_bytes());
    let crc = crc32(&png[start + 4..]);
    png.extend_from_slice(&crc.to_be_bytes());
}

/// Append the zlib stream of `data` in stored deflate blocks.
fn zlib(out: &mut Vec<u8>, data: &[u8]) {
    out.extend_from_slice(&ZLIB_HEADER);
    if data.is_empty() {
        // One final block of 0 bytes.
        out.extend_from_slice(&[1, 0, 0, 0xFF, 0xFF]);
    }
    let mut blocks = data.chunks(MAX_STORED).peekable();
    while let Some(block) = blocks.next() {
        // Bit 0 marks the final block; type 00 is a stored block.
        out.push(u8::from(blocks.peek().is_none()));
        let len = block.len() as u16;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(block);
    }
    out.extend_from_slice(&adler32(data).to_be_bytes());
}

/// The CRC-32 of PNG and zlib for each byte value.
const CRC_TABLE: [u32; 256] = {
    let mut table = [0; 256];
    let mut n = 0;
    while n < 256 {
        let mut c = n as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 == 1 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        table[n] = c;
        n += 1;
    }
    table
};

/// The CRC-32 of `bytes`, as a PNG chunk has it.
fn crc32(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(!0, |c, &b| {
        CRC_TABLE[((c ^ u32::from(b)) & 0xFF) as usize] ^ (c >> 8)
    })
}

/// The Adler-32 of `bytes`, as a zlib stream ends with it.
fn adler32(bytes: &[u8]) -> u32 {
    const MOD: u32 = 65_521;
    // The most bytes before the sums could overflow a `u32`.
    const RUN: usize = 5552;
    let (mut a, mut b) = (1_u32, 0_u32);
    for run in bytes.chunks(RUN) {
        for &byte in run {
            a += u32::from(byte);
            b += a;
        }
        a %= MOD;
        b %= MOD;
    }
    (b << 16) | a
}

/// `bytes` in standard base64, with padding.
fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for group in bytes.chunks(3) {
        let n =
            (group.iter().enumerate()).fold(0_u32, |n, (i, &b)| n | (u32::from(b) << (16 - 8 * i)));
        for i in 0..4 {
            if i <= group.len() {
                text.push(char::from(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize]));
            } else {
                text.push('=');
            }
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The longest address that the driver makes without `UC_APPLE_MUSIC_SIGN_IN_URL`.
    const LONGEST_OWN: &str = "http://255.255.255.255:65535/0123456789abcdef0123456789abcdef";

    /// The data of a zlib stream of stored deflate blocks. Panics on anything else: a wrong
    /// header, another block type, a wrong length check or Adler-32, or bytes after the end.
    fn inflate(stream: &[u8]) -> Vec<u8> {
        assert_eq!(ZLIB_HEADER, stream[..2]);
        assert_eq!(0, u16::from_be_bytes([stream[0], stream[1]]) % 31);
        let mut at = 2;
        let mut data = Vec::new();
        loop {
            let head = stream[at];
            assert_eq!(0, (head >> 1) & 3, "a stored block");
            let len = u16::from_le_bytes([stream[at + 1], stream[at + 2]]);
            let nlen = u16::from_le_bytes([stream[at + 3], stream[at + 4]]);
            assert_eq!(!len, nlen);
            at += 5;
            data.extend_from_slice(&stream[at..at + usize::from(len)]);
            at += usize::from(len);
            if head & 1 == 1 {
                break;
            }
        }
        let adler = u32::from_be_bytes(stream[at..at + 4].try_into().expect("4 bytes"));
        assert_eq!(adler32(&data), adler);
        assert_eq!(at + 4, stream.len(), "no bytes after the stream");
        data
    }

    /// The chunks of `png` as type and data, after a check of the signature and of each CRC.
    fn chunks(png: &[u8]) -> Vec<([u8; 4], &[u8])> {
        assert_eq!(SIGNATURE, png[..8]);
        let mut at = 8;
        let mut chunks = Vec::new();
        while at < png.len() {
            let len = u32::from_be_bytes(png[at..at + 4].try_into().expect("4 bytes")) as usize;
            let kind: [u8; 4] = png[at + 4..at + 8].try_into().expect("4 bytes");
            let data = &png[at + 8..at + 8 + len];
            let crc = u32::from_be_bytes(
                png[at + 8 + len..at + 12 + len]
                    .try_into()
                    .expect("4 bytes"),
            );
            assert_eq!(crc32(&png[at + 4..at + 8 + len]), crc);
            chunks.push((kind, data));
            at += 12 + len;
        }
        assert_eq!(png.len(), at);
        chunks
    }

    /// The side of the image of `png` and a test whether the pixel at x and y is white, after
    /// the checks of [`chunks`] and [`inflate`] and of the `IHDR` fields.
    fn pixels_of(png: &[u8]) -> (usize, impl Fn(usize, usize) -> bool) {
        let chunks = chunks(png);
        let kinds: Vec<_> = chunks.iter().map(|(kind, _)| *kind).collect();
        assert_eq!([*b"IHDR", *b"IDAT", *b"IEND"], kinds.as_slice());
        let ihdr = chunks[0].1;
        assert_eq!(IHDR, ihdr.len());
        let width = u32::from_be_bytes(ihdr[..4].try_into().expect("4 bytes")) as usize;
        let height = u32::from_be_bytes(ihdr[4..8].try_into().expect("4 bytes")) as usize;
        assert_eq!(width, height);
        // Bit depth 1, grayscale, deflate, filter method 0, no interlace.
        assert_eq!([1, 0, 0, 0, 0], ihdr[8..]);
        assert_eq!(0, chunks[2].1.len());
        let raw = inflate(chunks[1].1);
        let row = row_len(width);
        assert_eq!(row * height, raw.len());
        for line in raw.chunks(row) {
            assert_eq!(0, line[0], "filter type 0");
        }
        let white = move |x: usize, y: usize| raw[y * row + 1 + x / 8] & (0x80 >> (x % 8)) != 0;
        (width, white)
    }

    #[test]
    fn checksums_and_base64() {
        assert_eq!(0xCBF4_3926, crc32(b"123456789"));
        assert_eq!(0, crc32(b""));
        assert_eq!(0x11E6_0398, adler32(b"Wikipedia"));
        assert_eq!(1, adler32(b""));
        // More than one run of the sums, with the largest byte value.
        let ones = vec![0xFF; 20_000];
        let (mut a, mut b) = (1_u64, 0_u64);
        for &byte in &ones {
            a = (a + u64::from(byte)) % 65_521;
            b = (b + a) % 65_521;
        }
        assert_eq!(((b << 16) | a) as u32, adler32(&ones));
        for (bytes, text) in [
            (&b""[..], ""),
            (b"f", "Zg=="),
            (b"fo", "Zm8="),
            (b"foo", "Zm9v"),
            (b"foob", "Zm9vYg=="),
            (b"fooba", "Zm9vYmE="),
            (b"foobar", "Zm9vYmFy"),
            (b"\xff\xfe\xfd", "//79"),
        ] {
            assert_eq!(text, base64(bytes));
        }
    }

    /// An empty stream, a stream in one block, and one in two blocks inflate to their data.
    #[test]
    fn zlib_streams_inflate() {
        for len in [0, 1, MAX_STORED, MAX_STORED + 1, 70_000] {
            let data: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
            let mut stream = Vec::new();
            zlib(&mut stream, &data);
            assert_eq!(zlib_len(len), stream.len(), "{len}");
            assert_eq!(data, inflate(&stream), "{len}");
        }
    }

    /// The image draws each module of the code with its quiet zone: every pixel has the color of
    /// its module.
    #[test]
    fn the_image_draws_the_code() {
        let code = code(LONGEST_OWN, 1, MAX_VERSION);
        assert_eq!(QrCodeEcc::Medium, code.error_correction_level());
        let png = png(&code);
        let (width, white) = pixels_of(&png);
        let modules = code.size() + 2 * QUIET;
        assert_eq!(modules as usize * SCALE, width);
        assert_eq!(png_len(width), png.len());
        let module = |pixel: usize| i32::try_from(pixel / SCALE).expect("small") - QUIET;
        for y in 0..width {
            for x in 0..width {
                let dark = code.get_module(module(x), module(y));
                assert_eq!(!dark, white(x, y), "{x} {y}");
            }
        }
        // The corner of the quiet zone is white, the corner of the finder pattern is black.
        let corner = QUIET as usize * SCALE;
        assert!(white(0, 0));
        assert!(white(corner - 1, corner - 1));
        assert!(!white(corner, corner));
        assert!(!white(corner + SCALE - 1, corner + SCALE - 1));
        assert_eq!(Some(base64(&png)), png_base64(LONGEST_OWN));
    }

    /// The image of the largest version is below the limit of the library, and its size is what
    /// the const check counts. A text that needs a larger version has no image.
    #[test]
    fn the_size_limit() {
        assert_eq!(4, code(LONGEST_OWN, 1, 40).version().value());
        let own = png_base64(LONGEST_OWN).expect("an image");
        assert_eq!(image_len(4), own.len());
        // The size that the docs name.
        assert_eq!(26_092, image_len(MAX_VERSION));
        let largest = base64(&png(&code("a", MAX_VERSION, MAX_VERSION)));
        assert_eq!(image_len(MAX_VERSION), largest.len());
        assert!(largest.len() <= MAX_IMAGE);
        // The longest text with an image needs the largest version.
        let mut text = String::from("https://example.com/");
        while png_base64(&text).is_some() {
            text.push('a');
            assert!(text.len() < 1000, "a text of 1000 bytes has an image");
        }
        let longest = &text[..text.len() - 1];
        assert_eq!(MAX_VERSION, code(longest, 1, 40).version().value());
        assert_eq!(None, png_base64(&"a".repeat(3000)));
    }

    /// The code of `text` with the error correction level medium, of a version from `min` to
    /// `max`.
    fn code(text: &str, min: u8, max: u8) -> QrCode {
        QrCode::encode_segments_advanced(
            &QrSegment::make_segments(text),
            QrCodeEcc::Medium,
            Version::new(min),
            Version::new(max),
            None,
            false,
        )
        .expect("a code")
    }
}
