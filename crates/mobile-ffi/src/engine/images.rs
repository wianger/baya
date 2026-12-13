//! Terminal images for the views (design §5, §9).
//!
//! - Each view says which images it wants, those in view first; the
//!   engine gives each one decoded, or says it failed.
//! - Fetched over Bulk, [`PER_TERM`] at a time for a terminal and
//!   [`AT_ONCE`] for the phone, every terminal's images in view before
//!   any near it. A fetch no view wants any more (flung far) is
//!   cancelled; an image several views want is fetched once.
//! - Decoded off the engine's task, to fit the view's long side; kept,
//!   decoded, within [`DECODED`], the least recently given going first.
//! - What a host said is gone, for a terminal, is not asked again; what
//!   failed otherwise is asked again once a view wants it anew.
//! - The original, for the image viewer, is fetched apart and not kept.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::Arc;

use core_schema::bulk::{BulkBody, BulkUp, ImageRefused, MAX_TERM_IMAGE};
use core_schema::ids::{DeviceId, ImageKey, TermId};
use term_render::image::{Bitmap, decode};

use super::{Dialer, Msg, State, Update, log};

/// Images fetched at once for one terminal.
pub(crate) const PER_TERM: usize = 2;
/// Images fetched at once for the phone.
pub(crate) const AT_ONCE: usize = 4;
/// What decoded images may take.
pub(crate) const DECODED: usize = 96 << 20;
/// How many gone images are remembered.
const GONE_KEPT: usize = 4096;
/// The most a PNG may take: a PNG is at most a little larger than the
/// pixels it holds.
const MAX_PNG: u64 = MAX_TERM_IMAGE + MAX_TERM_IMAGE / 8;

/// What the engine is asked of images, or tells itself.
pub(crate) enum ImageMsg {
    Want {
        host: DeviceId,
        term: TermId,
        keys: Vec<ImageKey>,
        long_side: u32,
    },
    Read {
        host: DeviceId,
        term: TermId,
        key: ImageKey,
        ticket: u64,
    },
    Decoded {
        host: DeviceId,
        term: TermId,
        key: ImageKey,
        result: Result<Arc<Bitmap>, String>,
    },
}

/// What a view wants.
#[derive(Default)]
struct Wanted {
    keys: Vec<ImageKey>,
    long_side: u32,
    /// Given (or said to have failed) since the view last wanted them.
    given: HashSet<ImageKey>,
}

/// A fetch under way.
pub(crate) struct Fetching {
    term: TermId,
    key: ImageKey,
    png: Vec<u8>,
    /// For the image viewer: the ticket its bytes answer.
    original: Option<u64>,
}

#[derive(Default)]
pub(crate) struct Images {
    wanted: BTreeMap<(DeviceId, TermId), Wanted>,
    fetching: BTreeMap<(DeviceId, u32), Fetching>,
    decoding: HashSet<ImageKey>,
    decoded: HashMap<ImageKey, (Arc<Bitmap>, u64)>,
    bytes: usize,
    tick: u64,
    gone: HashSet<(DeviceId, TermId, ImageKey)>,
    gone_order: VecDeque<(DeviceId, TermId, ImageKey)>,
}

impl Images {
    /// Whether Bulk request `id` of `host` is an image's.
    pub(crate) fn take(&mut self, host: DeviceId, id: u32) -> Option<Fetching> {
        self.fetching.remove(&(host, id))
    }

    /// Stops waiting for the original asked with `ticket`: its request.
    pub(crate) fn original(&mut self, ticket: u64) -> Option<(DeviceId, u32)> {
        let id = *self
            .fetching
            .iter()
            .find(|(_, f)| f.original == Some(ticket))?
            .0;
        self.fetching.remove(&id);
        Some(id)
    }

    fn decoded(&mut self, key: ImageKey) -> Option<Arc<Bitmap>> {
        self.tick += 1;
        let tick = self.tick;
        self.decoded.get_mut(&key).map(|(bitmap, used)| {
            *used = tick;
            bitmap.clone()
        })
    }

    fn keep(&mut self, key: ImageKey, bitmap: Arc<Bitmap>) {
        self.tick += 1;
        self.bytes += bitmap.bytes();
        if let Some((old, _)) = self.decoded.insert(key, (bitmap, self.tick)) {
            self.bytes -= old.bytes();
        }
        if self.bytes <= DECODED {
            return;
        }
        let mut by_age: Vec<(u64, ImageKey)> =
            self.decoded.iter().map(|(k, (_, t))| (*t, *k)).collect();
        by_age.sort_unstable();
        for (_, key) in by_age {
            if self.bytes <= DECODED {
                break;
            }
            if let Some((gone, _)) = self.decoded.remove(&key) {
                self.bytes -= gone.bytes();
            }
        }
    }

    fn gone(&mut self, which: (DeviceId, TermId, ImageKey)) {
        if self.gone.insert(which) {
            self.gone_order.push_back(which);
            if self.gone_order.len() > GONE_KEPT
                && let Some(old) = self.gone_order.pop_front()
            {
                self.gone.remove(&old);
            }
        }
    }

    /// Whether `key` is on its way to the views already.
    fn coming(&self, key: ImageKey) -> bool {
        self.decoding.contains(&key)
            || self
                .fetching
                .values()
                .any(|f| f.key == key && f.original.is_none())
    }
}

impl<D: Dialer> State<D> {
    pub(super) fn image_msg(&mut self, msg: ImageMsg) {
        match msg {
            ImageMsg::Want {
                host,
                term,
                keys,
                long_side,
            } => self.want_images((host, term), keys, long_side),
            ImageMsg::Read {
                host,
                term,
                key,
                ticket,
            } => self.fetch_image(host, term, key, Some(ticket)),
            ImageMsg::Decoded {
                host,
                term,
                key,
                result,
            } => self.decoded((host, term, key), result),
        }
    }

    /// The view of `term` wants `keys` now, decoded to fit `long_side`.
    fn want_images(
        &mut self,
        (host, term): (DeviceId, TermId),
        keys: Vec<ImageKey>,
        long_side: u32,
    ) {
        let wanted = self.images.wanted.entry((host, term)).or_default();
        let still: HashSet<ImageKey> = keys.iter().copied().collect();
        wanted.given.retain(|k| still.contains(k));
        wanted.keys = keys;
        wanted.long_side = long_side;
        self.drop_unwanted();
        self.pump_images();
    }

    /// `term` is no longer shown.
    pub(super) fn unwant_images(&mut self, host: DeviceId, term: TermId) {
        self.images.wanted.remove(&(host, term));
        self.drop_unwanted();
        self.pump_images();
    }

    /// Cancels the fetches no view wants any more.
    fn drop_unwanted(&mut self) {
        let images = &self.images;
        let unwanted: Vec<(DeviceId, u32)> = images
            .fetching
            .iter()
            .filter(|(_, f)| f.original.is_none())
            .filter(|(_, f)| !images.wanted.values().any(|w| w.keys.contains(&f.key)))
            .map(|(id, _)| *id)
            .collect();
        for (host, id) in unwanted {
            self.images.fetching.remove(&(host, id));
            self.cancel_bulk(host, id);
        }
    }

    /// Gives views what is at hand, and starts the fetches there is room
    /// for: every view's first wanted, then every view's second, and so on.
    pub(super) fn pump_images(&mut self) {
        let mut told = Vec::new();
        let mut start = Vec::new();
        let deepest = self.images.wanted.values().map(|w| w.keys.len()).max();
        for rank in 0..deepest.unwrap_or(0) {
            let views: Vec<(DeviceId, TermId)> = self.images.wanted.keys().copied().collect();
            for (host, term) in views {
                let Some(wanted) = self.images.wanted.get(&(host, term)) else {
                    continue;
                };
                let Some(&key) = wanted.keys.get(rank) else {
                    continue;
                };
                if wanted.given.contains(&key) {
                    continue;
                }
                let image = if self.images.gone.contains(&(host, term, key)) {
                    Some(None)
                } else {
                    self.images.decoded(key).map(Some)
                };
                if let Some(image) = image {
                    if let Some(w) = self.images.wanted.get_mut(&(host, term)) {
                        w.given.insert(key);
                    }
                    told.push(Update::Image {
                        host,
                        term,
                        key,
                        image,
                    });
                    continue;
                }
                let images = &self.images;
                let busy = images.fetching.len() + start.len() >= AT_ONCE
                    || images
                        .fetching
                        .values()
                        .filter(|f| f.term == term && f.original.is_none())
                        .count()
                        + start.iter().filter(|(_, t, _)| *t == term).count()
                        >= PER_TERM;
                if !busy && !images.coming(key) && !start.iter().any(|(_, _, k)| *k == key) {
                    start.push((host, term, key));
                }
            }
        }
        for update in told {
            self.tell(update);
        }
        for (host, term, key) in start {
            self.fetch_image(host, term, key, None);
        }
    }

    /// Asks `host` for image `key` of `term`.
    fn fetch_image(&mut self, host: DeviceId, term: TermId, key: ImageKey, original: Option<u64>) {
        let id = self.bulk_id();
        let sent = self
            .link(host)
            .is_some_and(|l| l.bulk.send(BulkUp::TermImage { id, term, key }).is_ok());
        if sent {
            let png = Vec::new();
            self.images.fetching.insert(
                (host, id),
                Fetching {
                    term,
                    key,
                    png,
                    original,
                },
            );
        } else if let Some(ticket) = original {
            self.tell(Update::ImageRead {
                ticket,
                result: Err(format!("{host} is not linked")),
            });
        }
    }

    /// A piece of an image, its end, or why it will not come.
    pub(super) fn image_answered(
        &mut self,
        (host, id): (DeviceId, u32),
        mut fetching: Fetching,
        body: BulkBody,
    ) {
        let failed = match body {
            BulkBody::Chunk(chunk) => {
                if (fetching.png.len() + chunk.len()) as u64 > MAX_PNG {
                    self.cancel_bulk(host, id);
                    format!("the host sent more than {MAX_PNG} bytes")
                } else {
                    fetching.png.extend_from_slice(&chunk);
                    self.images.fetching.insert((host, id), fetching);
                    return;
                }
            }
            BulkBody::ImageEnd => return self.fetched(host, fetching),
            BulkBody::ImageRefused(refused) => {
                if fetching.original.is_none() {
                    self.images.gone((host, fetching.term, fetching.key));
                }
                match refused {
                    ImageRefused::Gone => "the terminal no longer has it".to_owned(),
                    ImageRefused::TooLarge => "it is too large to send".to_owned(),
                }
            }
            BulkBody::Failed(why) => why,
            other => {
                log(&format!("{host} answered an image with {other:?}"));
                "the host answered something else".to_owned()
            }
        };
        match fetching.original {
            Some(ticket) => self.tell(Update::ImageRead {
                ticket,
                result: Err(failed),
            }),
            None => self.image_failed(host, fetching.term, fetching.key),
        }
        self.pump_images();
    }

    /// An image came whole: the original goes to the viewer, any other is
    /// decoded.
    fn fetched(&mut self, host: DeviceId, fetching: Fetching) {
        if let Some(ticket) = fetching.original {
            return self.tell(Update::ImageRead {
                ticket,
                result: Ok(fetching.png),
            });
        }
        let key = fetching.key;
        let long_side = self
            .images
            .wanted
            .iter()
            .filter(|(_, w)| w.keys.contains(&key))
            .map(|(_, w)| w.long_side)
            .max()
            .unwrap_or(0);
        self.images.decoding.insert(key);
        let msgs = self.msgs.clone();
        let (term, png) = (fetching.term, fetching.png);
        tokio::task::spawn_blocking(move || {
            let result = decode(&png, long_side)
                .map(Arc::new)
                .map_err(|e| e.to_string());
            let _ = msgs.send(Msg::Images(ImageMsg::Decoded {
                host,
                term,
                key,
                result,
            }));
        });
        self.pump_images();
    }

    /// Image `key`, fetched for `term`, decoded or not.
    fn decoded(
        &mut self,
        (host, term, key): (DeviceId, TermId, ImageKey),
        result: Result<Arc<Bitmap>, String>,
    ) {
        self.images.decoding.remove(&key);
        match result {
            Ok(bitmap) => self.images.keep(key, bitmap),
            Err(why) => {
                log(&format!(
                    "an image of terminal {} cannot be drawn: {why}",
                    term.0
                ));
                self.images.gone((host, term, key));
                self.image_failed(host, term, key);
            }
        }
        self.pump_images();
    }

    /// Tells the view of `term` that `key` failed, if it wants it.
    fn image_failed(&mut self, host: DeviceId, term: TermId, key: ImageKey) {
        let Some(wanted) = self.images.wanted.get_mut(&(host, term)) else {
            return;
        };
        if wanted.keys.contains(&key) && wanted.given.insert(key) {
            self.tell(Update::Image {
                host,
                term,
                key,
                image: None,
            });
        }
    }

    /// The link to `host` went: its fetches end, the viewer's failing.
    pub(super) fn images_unlinked(&mut self, host: DeviceId) {
        let ended: Vec<(DeviceId, u32)> = self
            .images
            .fetching
            .keys()
            .filter(|(h, _)| *h == host)
            .copied()
            .collect();
        for id in ended {
            if let Some(Fetching {
                original: Some(ticket),
                ..
            }) = self.images.fetching.remove(&id)
            {
                self.tell(Update::ImageRead {
                    ticket,
                    result: Err("the link to the host ended".to_owned()),
                });
            }
        }
    }
}
