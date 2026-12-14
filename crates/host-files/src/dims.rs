//! What an image's header says it is: its type and size, read from its
//! first bytes. A file whose header cannot be read is not shown as an
//! image, whatever its name says.

/// The type and size `bytes` begin an image of, for the four types a
/// viewer shows.
#[must_use]
pub(crate) fn image_header(bytes: &[u8]) -> Option<(&'static str, u32, u32)> {
    let (mime, (w, h)) = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        ("image/png", png(bytes)?)
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        ("image/gif", (le16(bytes, 6)?, le16(bytes, 8)?))
    } else if bytes.starts_with(b"\xff\xd8") {
        ("image/jpeg", jpeg(bytes)?)
    } else if bytes.get(..4) == Some(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        ("image/webp", webp(bytes)?)
    } else {
        return None;
    };
    (w > 0 && h > 0).then_some((mime, w, h))
}

fn be16(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from(u16::from_be_bytes(
        b.get(at..at + 2)?.try_into().ok()?,
    )))
}

fn le16(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from(u16::from_le_bytes(
        b.get(at..at + 2)?.try_into().ok()?,
    )))
}

fn le24(b: &[u8], at: usize) -> Option<u32> {
    let p = b.get(at..at + 3)?;
    Some(u32::from(p[0]) | u32::from(p[1]) << 8 | u32::from(p[2]) << 16)
}

fn png(b: &[u8]) -> Option<(u32, u32)> {
    if b.get(12..16)? != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes(b.get(16..20)?.try_into().ok()?);
    let h = u32::from_be_bytes(b.get(20..24)?.try_into().ok()?);
    Some((w, h))
}

/// The size its first frame header says, past the segments before it.
fn jpeg(b: &[u8]) -> Option<(u32, u32)> {
    let mut at = 2;
    loop {
        if *b.get(at)? != 0xff {
            return None;
        }
        // Fill bytes, then the marker.
        while *b.get(at)? == 0xff {
            at += 1;
        }
        let marker = *b.get(at)?;
        at += 1;
        match marker {
            // Markers that stand alone.
            0x01 | 0xd0..=0xd7 => {}
            // Start of frame (not DHT, JPG or DAC): its height, then width.
            0xc0..=0xcf if !matches!(marker, 0xc4 | 0xc8 | 0xcc) => {
                return Some((be16(b, at + 5)?, be16(b, at + 3)?));
            }
            // Start of scan or end of image before any frame header.
            0xda | 0xd9 => return None,
            _ => at += usize::try_from(be16(b, at)?).ok()?,
        }
    }
}

fn webp(b: &[u8]) -> Option<(u32, u32)> {
    match b.get(12..16)? {
        b"VP8 " => {
            if b.get(23..26)? != b"\x9d\x01\x2a" {
                return None;
            }
            Some((le16(b, 26)? & 0x3fff, le16(b, 28)? & 0x3fff))
        }
        b"VP8L" => {
            if *b.get(20)? != 0x2f {
                return None;
            }
            let bits = u32::from_le_bytes(b.get(21..25)?.try_into().ok()?);
            Some(((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1))
        }
        b"VP8X" => Some((le24(b, 24)? + 1, le24(b, 27)? + 1)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_type_says_its_size() {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        png.extend_from_slice(&[0, 0, 1, 44, 0, 0, 0, 200]);
        assert_eq!(image_header(&png), Some(("image/png", 300, 200)));
        assert_eq!(
            image_header(b"GIF89a\x10\x00\x08\x00"),
            Some(("image/gif", 16, 8))
        );
        // SOI, an APP0 of 4 bytes, then SOF0: precision, height 6, width 9.
        let jpeg = b"\xff\xd8\xff\xe0\x00\x04ab\xff\xc0\x00\x11\x08\x00\x06\x00\x09";
        assert_eq!(image_header(jpeg), Some(("image/jpeg", 9, 6)));
        let mut vp8x = b"RIFF\0\0\0\0WEBPVP8X\0\0\0\0\0\0\0\0".to_vec();
        vp8x.extend_from_slice(&[99, 0, 0, 49, 0, 0]);
        assert_eq!(image_header(&vp8x), Some(("image/webp", 100, 50)));
        let mut lossless = b"RIFF\0\0\0\0WEBPVP8L\0\0\0\0\x2f".to_vec();
        lossless.extend_from_slice(&(15u32 | (7 << 14)).to_le_bytes());
        assert_eq!(image_header(&lossless), Some(("image/webp", 16, 8)));
    }

    #[test]
    fn what_cannot_be_read_is_no_image() {
        assert_eq!(image_header(b"\x89PNG"), None);
        assert_eq!(image_header(b"\xff\xd8\xff\xda"), None);
        assert_eq!(image_header(b"GIF89a\0\0\x08\0"), None);
        assert_eq!(image_header(b"hello"), None);
    }
}
