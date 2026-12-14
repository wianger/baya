//! Terminal images on their way to clients (design §5).
//!
//! - Engines hand over the pixels of every image they key, as they were
//!   then ([`VtEngine::captured`]): the store keeps them, so a fetch
//!   racing the image's removal from its terminal still finds it.
//! - A fetch is served from the store, PNG-encoded once (fast settings, off
//!   the VT threads, [`ENCODING`] at a time); what the store let go is read
//!   from the terminal again, while it has it; otherwise it is
//!   [`ImageRefused::Gone`].
//! - The store holds [`BUDGET`] of pixels and PNGs, the least recently used
//!   going first, but nothing used in the last [`KEEP`] while under twice
//!   the budget. An image is fetched for the terminal it was drawn in.
//!
//! [`VtEngine::captured`]: core_ports::VtEngine::captured

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use core_ports::{PixelFormat, TermPixels};
use core_schema::bulk::{ImageRefused, image_fits};
use core_schema::ids::{ImageKey, TermId};
use tokio::sync::Semaphore;

/// The pixels and PNGs held, together.
pub const BUDGET: usize = 64 << 20;
/// How long an image used is kept whatever the budget says (below twice it).
pub const KEEP: Duration = Duration::from_secs(10);
/// PNGs encoded at once, host-wide.
const ENCODING: usize = 2;

/// The host's terminal images.
#[derive(Debug)]
pub struct Images {
    store: Mutex<Store>,
    encoding: Semaphore,
}

#[derive(Debug, Default)]
struct Store {
    entries: HashMap<ImageKey, Entry>,
    bytes: usize,
}

#[derive(Debug)]
struct Entry {
    /// The terminals that drew it.
    terms: BTreeSet<TermId>,
    held: Held,
    used: Instant,
}

#[derive(Clone, Debug)]
enum Held {
    Pixels(TermPixels),
    Png(Arc<[u8]>),
}

impl Held {
    fn bytes(&self) -> usize {
        match self {
            Self::Pixels(p) => p.pixels.len(),
            Self::Png(png) => png.len(),
        }
    }
}

impl Default for Images {
    fn default() -> Self {
        Self {
            store: Mutex::default(),
            encoding: Semaphore::new(ENCODING),
        }
    }
}

impl Images {
    fn store(&self) -> std::sync::MutexGuard<'_, Store> {
        self.store.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes in what `term`'s engine keyed.
    pub fn captured(&self, term: TermId, key: ImageKey, pixels: TermPixels) {
        let now = Instant::now();
        let mut store = self.store();
        if let Some(entry) = store.entries.get_mut(&key) {
            entry.terms.insert(term);
            entry.used = now;
            return;
        }
        store.bytes += pixels.pixels.len();
        store.entries.insert(
            key,
            Entry {
                terms: BTreeSet::from([term]),
                held: Held::Pixels(pixels),
                used: now,
            },
        );
        store.evict(now);
    }

    /// What is held of `key` drawn in `term`.
    fn held(&self, term: TermId, key: ImageKey) -> Option<Held> {
        let mut store = self.store();
        let entry = store.entries.get_mut(&key)?;
        if !entry.terms.contains(&term) {
            return None;
        }
        entry.used = Instant::now();
        Some(entry.held.clone())
    }

    /// Holds `key` as its PNG from now on.
    fn encoded(&self, key: ImageKey, png: &Arc<[u8]>) {
        let mut store = self.store();
        let Some(entry) = store.entries.get_mut(&key) else {
            return;
        };
        let was = entry.held.bytes();
        entry.held = Held::Png(png.clone());
        store.bytes = store.bytes - was + png.len();
    }

    /// `key` as drawn in `term`, as a PNG: from the store, or from what
    /// `read` finds in the terminal now.
    ///
    /// # Errors
    /// Neither has it, or it is too large to send.
    ///
    /// # Panics
    /// When encoding the PNG panics, which a size Ghostty took cannot make
    /// it do.
    pub async fn png<F>(
        &self,
        term: TermId,
        key: ImageKey,
        read: F,
    ) -> Result<Arc<[u8]>, ImageRefused>
    where
        F: Future<Output = Option<TermPixels>>,
    {
        let pixels = match self.held(term, key) {
            Some(Held::Png(png)) => return Ok(png),
            Some(Held::Pixels(pixels)) => pixels,
            None => {
                let pixels = read.await.ok_or(ImageRefused::Gone)?;
                self.captured(term, key, pixels.clone());
                pixels
            }
        };
        if !image_fits(pixels.width, pixels.height) {
            return Err(ImageRefused::TooLarge);
        }
        let _turn = self
            .encoding
            .acquire()
            .await
            .expect("the semaphore is never closed");
        let png: Arc<[u8]> = tokio::task::spawn_blocking(move || encode(&pixels))
            .await
            .expect("encoding a PNG does not panic")
            .into();
        self.encoded(key, &png);
        Ok(png)
    }
}

impl Store {
    /// Lets the least recently used go while over the budget, sparing what
    /// was used in the last [`KEEP`] until twice the budget.
    fn evict(&mut self, now: Instant) {
        if self.bytes <= BUDGET {
            return;
        }
        let mut by_age: Vec<(Instant, ImageKey)> =
            self.entries.iter().map(|(k, e)| (e.used, *k)).collect();
        by_age.sort_unstable();
        for (used, key) in by_age {
            if self.bytes <= BUDGET {
                break;
            }
            if now.duration_since(used) < KEEP && self.bytes <= 2 * BUDGET {
                break;
            }
            if let Some(gone) = self.entries.remove(&key) {
                self.bytes -= gone.held.bytes();
            }
        }
    }
}

/// `pixels` as a PNG, quickly: what is sent is decoded once on the phone,
/// and the network is the slower part only for large images.
fn encode(pixels: &TermPixels) -> Vec<u8> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, pixels.width, pixels.height);
    encoder.set_color(match pixels.format {
        PixelFormat::Gray => png::ColorType::Grayscale,
        PixelFormat::GrayAlpha => png::ColorType::GrayscaleAlpha,
        PixelFormat::Rgb => png::ColorType::Rgb,
        PixelFormat::Rgba => png::ColorType::Rgba,
    });
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    encoder.set_filter(png::Filter::Sub);
    let mut writer = encoder
        .write_header()
        .expect("a header of a size Ghostty accepted is written");
    writer
        .write_image_data(&pixels.pixels)
        .expect("pixels of the size the header says are written");
    writer.finish().expect("a PNG in memory is finished");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixels(len: usize, grey: u8) -> TermPixels {
        TermPixels {
            width: u32::try_from(len / 3).unwrap(),
            height: 1,
            format: PixelFormat::Rgb,
            pixels: vec![grey; len].into(),
        }
    }

    fn key(n: u8) -> ImageKey {
        ImageKey([n; 32])
    }

    #[tokio::test]
    async fn a_held_image_is_encoded_once_and_only_for_its_terminal() {
        let images = Images::default();
        images.captured(TermId(1), key(1), pixels(30, 0x80));
        let png = images.png(TermId(1), key(1), async { None }).await.unwrap();
        let decoded = png::Decoder::new(std::io::Cursor::new(png.to_vec()))
            .read_info()
            .unwrap();
        assert_eq!(decoded.info().size(), (10, 1));
        // Held as its PNG now.
        let again = images
            .png(TermId(1), key(1), async { panic!("read again") })
            .await
            .unwrap();
        assert!(Arc::ptr_eq(&png, &again));
        // Another terminal reads its own.
        assert_eq!(
            images.png(TermId(2), key(1), async { None }).await,
            Err(ImageRefused::Gone)
        );
    }

    #[tokio::test]
    async fn what_was_let_go_is_read_from_the_terminal() {
        let images = Images::default();
        let png = images
            .png(TermId(3), key(2), async { Some(pixels(6, 1)) })
            .await
            .unwrap();
        assert!(!png.is_empty());
        // A row past the shared limit, as a phone would refuse it too.
        let huge = TermPixels {
            width: 4096,
            height: 4097,
            format: PixelFormat::Gray,
            pixels: vec![0; 4096 * 4097].into(),
        };
        assert_eq!(
            images.png(TermId(3), key(3), async { Some(huge) }).await,
            Err(ImageRefused::TooLarge)
        );
    }

    #[test]
    fn the_least_recently_used_go_first_but_not_the_fresh() {
        let images = Images::default();
        let third = BUDGET / 3 + 3 - (BUDGET / 3) % 3;
        for n in 0..3 {
            images.captured(TermId(1), key(n), pixels(third, n));
        }
        // Over the budget, but everything is fresh and under twice it.
        assert_eq!(images.store().entries.len(), 3);
        let old = Instant::now().checked_sub(KEEP * 2).unwrap();
        images.store().entries.get_mut(&key(0)).unwrap().used = old;
        images.captured(TermId(1), key(9), pixels(3, 9));
        let store = images.store();
        assert!(!store.entries.contains_key(&key(0)), "the old one stayed");
        assert_eq!(store.entries.len(), 3);
        assert!(store.bytes <= BUDGET);
    }
}
