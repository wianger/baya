//! Content the agent sends, as the schema keeps it. Payloads (images,
//! audio, embedded files) become blobs (design §3): the mappers hash them
//! here and hand them to the runtime, which stores them before it persists
//! anything that refers to them.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use core_schema::event::{BlockContent, ImageRef, MediaRef, Resource, ResourceBody, ResourceLink};
use core_schema::ids::BlobHash;

/// Embedded text above this size is stored as a blob (design §3).
pub const INLINE_LIMIT: usize = 4 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewBlob {
    pub hash: BlobHash,
    pub bytes: Vec<u8>,
    pub mime: String,
}

/// Blobs a mapping produced, waiting to be stored.
#[derive(Debug, Default)]
pub struct Blobs {
    pending: Vec<NewBlob>,
}

impl Blobs {
    pub fn put(&mut self, bytes: Vec<u8>, mime: &str) -> BlobHash {
        let hash = BlobHash(*blake3::hash(&bytes).as_bytes());
        if !self.pending.iter().any(|b| b.hash == hash) {
            self.pending.push(NewBlob {
                hash,
                bytes,
                mime: mime.to_owned(),
            });
        }
        hash
    }

    pub fn take(&mut self) -> Vec<NewBlob> {
        std::mem::take(&mut self.pending)
    }
}

/// Why content could not be kept: the mapper reports it as a gap.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unmapped(pub String);

/// The fields both protocol versions share for each kind of content.
#[derive(Debug)]
pub enum Wire<'a> {
    Text(&'a str),
    Image {
        data: &'a str,
        mime: &'a str,
        uri: Option<&'a str>,
    },
    Audio {
        data: &'a str,
        mime: &'a str,
    },
    ResourceLink(ResourceLink),
    TextResource {
        uri: &'a str,
        mime: Option<&'a str>,
        text: &'a str,
    },
    BlobResource {
        uri: &'a str,
        mime: Option<&'a str>,
        blob: &'a str,
    },
    Skill(&'a str),
}

/// # Errors
/// Payloads that are not base64.
pub fn content(wire: Wire<'_>, blobs: &mut Blobs) -> Result<BlockContent, Unmapped> {
    Ok(match wire {
        Wire::Text(text) => BlockContent::Text(text.to_owned()),
        Wire::Image { data, mime, uri } => {
            let bytes = decode(data, "image")?;
            let pixels = imagesize::blob_size(&bytes)
                .ok()
                .and_then(|s| Some((u32::try_from(s.width).ok()?, u32::try_from(s.height).ok()?)));
            let size = bytes.len() as u64;
            BlockContent::Image(ImageRef {
                blob: blobs.put(bytes, mime),
                size,
                mime: mime.to_owned(),
                pixels,
                uri: uri.map(str::to_owned),
            })
        }
        Wire::Audio { data, mime } => {
            let bytes = decode(data, "audio")?;
            let size = bytes.len() as u64;
            BlockContent::Audio(MediaRef {
                blob: blobs.put(bytes, mime),
                size,
                mime: mime.to_owned(),
            })
        }
        Wire::ResourceLink(link) => BlockContent::ResourceLink(link),
        Wire::TextResource { uri, mime, text } => BlockContent::Resource(Resource {
            uri: uri.to_owned(),
            name: None,
            mime: mime.map(str::to_owned),
            body: if text.len() > INLINE_LIMIT {
                ResourceBody::Blob {
                    hash: blobs.put(text.as_bytes().to_vec(), mime.unwrap_or("text/plain")),
                    size: text.len() as u64,
                }
            } else {
                ResourceBody::Text(text.to_owned())
            },
        }),
        Wire::BlobResource { uri, mime, blob } => {
            let bytes = decode(blob, "resource")?;
            let size = bytes.len() as u64;
            BlockContent::Resource(Resource {
                uri: uri.to_owned(),
                name: None,
                mime: mime.map(str::to_owned),
                body: ResourceBody::Blob {
                    hash: blobs.put(bytes, mime.unwrap_or("application/octet-stream")),
                    size,
                },
            })
        }
        Wire::Skill(name) => BlockContent::Skill(name.to_owned()),
    })
}

/// # Errors
/// `data` is not base64.
pub fn decode(data: &str, what: &str) -> Result<Vec<u8>, Unmapped> {
    STANDARD
        .decode(data)
        .map_err(|e| Unmapped(format!("{what} payload is not base64: {e}")))
}

#[must_use]
pub fn encode(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

/// Cost in millionths, the schema's exact unit.
#[must_use]
pub fn micros(amount: f64) -> i64 {
    // Rounded: the agent's float is itself a rounded decimal.
    #[expect(
        clippy::cast_possible_truncation,
        reason = "saturating float to int is the intent"
    )]
    let micros = (amount * 1_000_000.0).round() as i64;
    micros
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payloads_become_measured_blobs() {
        // A 1×2 PNG.
        let png = [
            0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, b'I', b'H', b'D', b'R', 0,
            0, 0, 1, 0, 0, 0, 2, 8, 6, 0, 0, 0, 0x99, 0x81, 0xb6, 0x27,
        ];
        let mut blobs = Blobs::default();
        let image = content(
            Wire::Image {
                data: &encode(&png),
                mime: "image/png",
                uri: None,
            },
            &mut blobs,
        )
        .unwrap();
        let BlockContent::Image(image) = image else {
            panic!()
        };
        assert_eq!(image.pixels, Some((1, 2)));
        assert_eq!(image.size, png.len() as u64);
        let stored = blobs.take();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].hash, image.blob);
        assert_eq!(stored[0].bytes, png);
        assert!(
            content(
                Wire::Audio {
                    data: "%%",
                    mime: "audio/wav"
                },
                &mut blobs
            )
            .is_err()
        );
    }

    #[test]
    fn only_large_text_resources_become_blobs() {
        let mut blobs = Blobs::default();
        let small = content(
            Wire::TextResource {
                uri: "file:///a",
                mime: None,
                text: "x",
            },
            &mut blobs,
        )
        .unwrap();
        assert!(matches!(
            small,
            BlockContent::Resource(Resource {
                body: ResourceBody::Text(_),
                ..
            })
        ));
        let big = "y".repeat(INLINE_LIMIT + 1);
        let large = content(
            Wire::TextResource {
                uri: "file:///b",
                mime: None,
                text: &big,
            },
            &mut blobs,
        )
        .unwrap();
        assert!(matches!(
            large,
            BlockContent::Resource(Resource {
                body: ResourceBody::Blob { .. },
                ..
            })
        ));
        assert_eq!(blobs.take().len(), 1);
    }

    #[test]
    fn cost_rounds_to_micros() {
        assert_eq!(micros(0.123_456_7), 123_457);
        assert_eq!(micros(1.0), 1_000_000);
    }
}
