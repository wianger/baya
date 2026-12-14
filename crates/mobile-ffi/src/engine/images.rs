//! Terminal images for the views (design §5, §9).
//!
//! - Each view says which images it wants, those in view first; the
//!   engine gives each one decoded, or says it failed.
//! - Fetched over Bulk, [`PER_TERM`] at a time for a terminal and
//!   [`AT_ONCE`] for the phone, every terminal's images in view before
//!   any near it. A fetch no view wants any more (flung far) is
//!   cancelled; an image several views want is fetched once.
//! - What fetching and decoding an image will take (its PNG at most, and
//!   its bitmap) is reserved before it is asked for, within [`IN_FLIGHT`]:
//!   past that no more is asked until some is done, the most wanted first
//!   (an image larger than that alone goes alone). An image no view wants
//!   once it came is not decoded.
//! - Decoded off the engine's task, to fit the view's long side; kept,
//!   decoded, within [`DECODED`], the least recently given going first.
//! - What a host said is gone, for a terminal, is said to have failed and
//!   not asked again for [`GONE_FOR`], nor until its link is made again
//!   (the terminal may draw the same pixels again); then it is asked
//!   again while a view wants it. One too large, or that cannot be
//!   decoded, is not asked again. What failed otherwise is asked again
//!   once a view wants it anew.
//! - The original, for the image viewer, is fetched apart and not kept.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use tokio::time::Instant;

use core_schema::bulk::{BulkBody, BulkUp, ImageRefused, MAX_IMAGE_PNG, image_png_bound};
use core_schema::ids::{DeviceId, ImageKey, TermId};
use term_render::image::{Bitmap, Wanted, decode, decoded_bytes};

use super::{Dialer, Msg, State, Update, log};

/// Images fetched at once for one terminal.
pub(crate) const PER_TERM: usize = 2;
/// Images fetched at once for the phone.
pub(crate) const AT_ONCE: usize = 4;
/// What decoded images may take.
pub(crate) const DECODED: usize = 96 << 20;
/// How many images that will not come are remembered.
const GONE_KEPT: usize = 4096;
/// How long an image a host said is gone is not asked again.
pub(crate) const GONE_FOR: Duration = Duration::from_secs(20);
/// What images being fetched and decoded may take, all told.
pub(crate) const IN_FLIGHT: u64 = 96 << 20;

/// What the engine is asked of images, or tells itself.
pub(crate) enum ImageMsg {
    Want {
        host: DeviceId,
        term: TermId,
        wanted: Vec<Wanted>,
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
    /// What was gone for a while may be asked again.
    Retry,
}

/// What a view wants.
#[derive(Default)]
struct View {
    keys: Vec<Wanted>,
    long_side: u32,
    /// Given (or said to have failed, not to be asked again) since the
    /// view last wanted them.
    given: HashSet<ImageKey>,
    /// Said to have failed while gone for a while: asked again once it
    /// may be there, and not said to have failed again meanwhile.
    absent: HashSet<ImageKey>,
}

/// A fetch under way.
pub(crate) struct Fetching {
    term: TermId,
    key: ImageKey,
    png: Vec<u8>,
    /// The most its PNG may take.
    bound: u64,
    /// What it holds of [`IN_FLIGHT`] until it is decoded or let go.
    reserved: u64,
    /// For the image viewer: the ticket its bytes answer.
    original: Option<u64>,
}

#[derive(Default)]
pub(crate) struct Images {
    wanted: BTreeMap<(DeviceId, TermId), View>,
    fetching: BTreeMap<(DeviceId, u32), Fetching>,
    /// Images being decoded, and what each holds of [`IN_FLIGHT`].
    decoding: HashMap<ImageKey, u64>,
    /// What fetches and decodes hold now.
    in_flight: u64,
    decoded: HashMap<ImageKey, (Arc<Bitmap>, u64)>,
    bytes: usize,
    tick: u64,
    /// Images that will not come: until when (`None`: for good).
    gone: HashMap<(DeviceId, TermId, ImageKey), Option<Instant>>,
    gone_order: VecDeque<(DeviceId, TermId, ImageKey)>,
}

impl Images {
    /// Whether Bulk request `id` of `host` is an image's.
    pub(crate) fn take(&mut self, host: DeviceId, id: u32) -> Option<Fetching> {
        self.fetching.remove(&(host, id))
    }

    /// Whether a view wants `key`.
    fn wants(&self, key: ImageKey) -> bool {
        self.wanted
            .values()
            .any(|w| w.keys.iter().any(|k| k.key == key))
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

    /// `which` will not come, until `until` (`None`: for good).
    fn gone(&mut self, which: (DeviceId, TermId, ImageKey), until: Option<Instant>) {
        if self.gone.insert(which, until).is_none() {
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
        self.decoding.contains_key(&key)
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
                wanted,
                long_side,
            } => self.want_images((host, term), wanted, long_side),
            ImageMsg::Read {
                host,
                term,
                key,
                ticket,
            } => self.fetch_image(host, term, key, Some(ticket), (MAX_IMAGE_PNG, 0)),
            ImageMsg::Decoded {
                host,
                term,
                key,
                result,
            } => self.decoded((host, term, key), result),
            ImageMsg::Retry => self.pump_images(),
        }
    }

    /// The view of `term` wants `keys` now, decoded to fit `long_side`.
    fn want_images(&mut self, (host, term): (DeviceId, TermId), keys: Vec<Wanted>, long_side: u32) {
        let wanted = self.images.wanted.entry((host, term)).or_default();
        let still: HashSet<ImageKey> = keys.iter().map(|w| w.key).collect();
        wanted.given.retain(|k| still.contains(k));
        wanted.absent.retain(|k| still.contains(k));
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
            .filter(|(_, f)| !images.wants(f.key))
            .map(|(id, _)| *id)
            .collect();
        for (host, id) in unwanted {
            if let Some(f) = self.images.fetching.remove(&(host, id)) {
                self.images.in_flight -= f.reserved;
            }
            self.cancel_bulk(host, id);
        }
    }

    /// Gives views what is at hand, and starts the fetches there is room
    /// for: every view's first wanted, then every view's second, and so on.
    pub(super) fn pump_images(&mut self) {
        let mut told = Vec::new();
        let mut start: Vec<(DeviceId, TermId, Wanted, u64)> = Vec::new();
        let mut full = false;
        let now = Instant::now();
        let deepest = self.images.wanted.values().map(|w| w.keys.len()).max();
        for rank in 0..deepest.unwrap_or(0) {
            let views: Vec<(DeviceId, TermId)> = self.images.wanted.keys().copied().collect();
            for (host, term) in views {
                let Some(wanted) = self.images.wanted.get(&(host, term)) else {
                    continue;
                };
                let Some(&want) = wanted.keys.get(rank) else {
                    continue;
                };
                let key = want.key;
                let long_side = wanted.long_side;
                if wanted.given.contains(&key) {
                    continue;
                }
                let image = match self.images.gone.get(&(host, term, key)) {
                    Some(None) => Some(None),
                    // Gone for a while: said once, then waited on.
                    Some(Some(until)) if now < *until => {
                        if let Some(w) = self.images.wanted.get_mut(&(host, term))
                            && w.absent.insert(key)
                        {
                            told.push(Update::Image {
                                host,
                                term,
                                key,
                                image: None,
                            });
                        }
                        continue;
                    }
                    _ => self.images.decoded(key).map(Some),
                };
                if let Some(image) = image {
                    if let Some(w) = self.images.wanted.get_mut(&(host, term)) {
                        w.given.insert(key);
                        w.absent.remove(&key);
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
                        + start.iter().filter(|(_, t, ..)| *t == term).count()
                        >= PER_TERM;
                if busy
                    || full
                    || images.coming(key)
                    || start.iter().any(|(_, _, w, _)| w.key == key)
                {
                    continue;
                }
                let cost = image_png_bound(want.width, want.height)
                    + decoded_bytes(want.width, want.height, long_side);
                let held = images.in_flight + start.iter().map(|s| s.3).sum::<u64>();
                // Past the budget, nothing less wanted goes ahead of it.
                if held > 0 && held + cost > IN_FLIGHT {
                    full = true;
                    continue;
                }
                start.push((host, term, want, cost));
            }
        }
        for update in told {
            self.tell(update);
        }
        for (host, term, want, cost) in start {
            let bound = image_png_bound(want.width, want.height);
            self.fetch_image(host, term, want.key, None, (bound, cost));
        }
    }

    /// Asks `host` for image `key` of `term`, whose PNG may take `bound`,
    /// holding `reserved` of [`IN_FLIGHT`] meanwhile.
    fn fetch_image(
        &mut self,
        host: DeviceId,
        term: TermId,
        key: ImageKey,
        original: Option<u64>,
        (bound, reserved): (u64, u64),
    ) {
        let id = self.bulk_id();
        let sent = self
            .link(host)
            .is_some_and(|l| l.bulk.send(BulkUp::TermImage { id, term, key }).is_ok());
        if sent {
            self.images.in_flight += reserved;
            self.images.fetching.insert(
                (host, id),
                Fetching {
                    term,
                    key,
                    png: Vec::new(),
                    bound,
                    reserved,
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
                if (fetching.png.len() + chunk.len()) as u64 > fetching.bound {
                    self.cancel_bulk(host, id);
                    format!("the host sent more than {} bytes", fetching.bound)
                } else {
                    fetching.png.extend_from_slice(&chunk);
                    self.images.fetching.insert((host, id), fetching);
                    return;
                }
            }
            BulkBody::ImageEnd => return self.fetched(host, fetching),
            BulkBody::ImageRefused(refused) => {
                if fetching.original.is_none() {
                    let until = match refused {
                        ImageRefused::Gone => {
                            self.retry_images_in(GONE_FOR);
                            Some(Instant::now() + GONE_FOR)
                        }
                        ImageRefused::TooLarge => None,
                    };
                    self.images.gone((host, fetching.term, fetching.key), until);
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
        self.images.in_flight -= fetching.reserved;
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
            .values()
            .filter(|w| w.keys.iter().any(|k| k.key == key))
            .map(|w| w.long_side)
            .max();
        // Flung past meanwhile: not decoded for nothing.
        let Some(long_side) = long_side else {
            self.images.in_flight -= fetching.reserved;
            return self.pump_images();
        };
        self.images.decoding.insert(key, fetching.reserved);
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
        if let Some(reserved) = self.images.decoding.remove(&key) {
            self.images.in_flight -= reserved;
        }
        match result {
            Ok(bitmap) => self.images.keep(key, bitmap),
            Err(why) => {
                log(&format!(
                    "an image of terminal {} cannot be drawn: {why}",
                    term.0
                ));
                self.images.gone((host, term, key), None);
                self.image_failed(host, term, key);
            }
        }
        self.pump_images();
    }

    /// Pumps the images again in `after`, from now.
    fn retry_images_in(&self, after: Duration) {
        let msgs = self.msgs.clone();
        let at = Instant::now() + after;
        tokio::spawn(async move {
            tokio::time::sleep_until(at).await;
            let _ = msgs.send(Msg::Images(ImageMsg::Retry));
        });
    }

    /// Tells the view of `term` that `key` failed, if it wants it: for
    /// good, unless it is gone for a while.
    fn image_failed(&mut self, host: DeviceId, term: TermId, key: ImageKey) {
        let for_a_while = matches!(self.images.gone.get(&(host, term, key)), Some(Some(_)));
        let Some(wanted) = self.images.wanted.get_mut(&(host, term)) else {
            return;
        };
        let first = if for_a_while {
            wanted.absent.insert(key)
        } else {
            wanted.given.insert(key)
        };
        if wanted.keys.iter().any(|w| w.key == key) && first {
            self.tell(Update::Image {
                host,
                term,
                key,
                image: None,
            });
        }
    }

    /// The link to `host` went: its fetches end, the viewer's failing; what
    /// it said was gone may be there once it is back.
    pub(super) fn images_unlinked(&mut self, host: DeviceId) {
        let images = &mut self.images;
        images
            .gone
            .retain(|(h, ..), until| *h != host || until.is_none());
        let gone = &images.gone;
        images.gone_order.retain(|w| gone.contains_key(w));
        let ended: Vec<(DeviceId, u32)> = self
            .images
            .fetching
            .keys()
            .filter(|(h, _)| *h == host)
            .copied()
            .collect();
        for id in ended {
            let Some(fetching) = self.images.fetching.remove(&id) else {
                continue;
            };
            self.images.in_flight -= fetching.reserved;
            if let Some(ticket) = fetching.original {
                self.tell(Update::ImageRead {
                    ticket,
                    result: Err("the link to the host ended".to_owned()),
                });
            }
        }
    }
}
