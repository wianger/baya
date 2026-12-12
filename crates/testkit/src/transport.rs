use std::sync::{Arc, Mutex};
use std::time::Duration;

use core_ports::{
    Channel, CloseReason, Duplex, FrameSink, FrameSource, LinkEnd, PathInfo, PortError, PortResult,
    SplitDuplex, Transport,
};
use core_schema::ids::DeviceId;
use core_schema::net::LinkKind;
use futures::FutureExt as _;
use futures::channel::oneshot;
use futures::future::Shared;

use crate::duplex::{MemDuplex, MemSink, MemSource, duplex_pair};

/// How an in-memory link ended, seen from nowhere in particular.
#[derive(Clone, Copy, Debug)]
enum End {
    /// Side 0 or 1 closed it.
    Closed {
        by: usize,
        reason: CloseReason,
    },
    Lost,
}

type Ended = Shared<oneshot::Receiver<End>>;

#[derive(Debug)]
struct Link {
    end: Mutex<Option<oneshot::Sender<End>>>,
    ended: Ended,
    path: Mutex<[PathInfo; 2]>,
    /// The pace last asked for, by either side.
    pace: Mutex<Option<Duration>>,
}

impl Link {
    fn finish(&self, end: End) {
        if let Some(tx) = self.end.lock().unwrap().take() {
            let _ = tx.send(end);
        }
    }

    fn is_over(&self) -> bool {
        self.ended.peek().is_some()
    }
}

/// One side of an in-memory link between two devices: a stream for each
/// channel of its [`LinkKind`], set up together and ended together.
#[derive(Debug)]
pub struct MemTransport {
    side: usize,
    remote: DeviceId,
    kind: LinkKind,
    link: Arc<Link>,
    streams: Mutex<[Option<MemLinkStream>; 4]>,
}

fn index(channel: Channel) -> usize {
    Channel::ALL
        .iter()
        .position(|c| *c == channel)
        .expect("every channel is in ALL")
}

impl MemTransport {
    /// A link of `kind` between `a` and `b`: the first value is `a`'s side.
    #[must_use]
    pub fn pair(a: DeviceId, b: DeviceId, kind: LinkKind) -> (Self, Self) {
        let (tx, rx) = oneshot::channel();
        let link = Arc::new(Link {
            end: Mutex::new(Some(tx)),
            ended: rx.shared(),
            path: Mutex::new(std::array::from_fn(|_| PathInfo {
                kind: None,
                rtt: None,
            })),
            pace: Mutex::new(None),
        });
        let mut ours: [Option<MemLinkStream>; 4] = Default::default();
        let mut theirs: [Option<MemLinkStream>; 4] = Default::default();
        for &channel in kind.channels() {
            let (x, y) = duplex_pair();
            let wrap = |inner: MemDuplex| {
                let (sink, source) = inner.split();
                MemLinkStream {
                    sink: MemLinkSink {
                        inner: sink,
                        link: Arc::clone(&link),
                    },
                    source: MemLinkSource {
                        inner: source,
                        ended: link.ended.clone(),
                    },
                }
            };
            ours[index(channel)] = Some(wrap(x));
            theirs[index(channel)] = Some(wrap(y));
        }
        (
            Self {
                side: 0,
                remote: b,
                kind,
                link: Arc::clone(&link),
                streams: Mutex::new(ours),
            },
            Self {
                side: 1,
                remote: a,
                kind,
                link,
                streams: Mutex::new(theirs),
            },
        )
    }

    /// Changes the path this side reports.
    ///
    /// # Panics
    /// If the internal lock is poisoned.
    pub fn set_path(&self, path: PathInfo) {
        self.link.path.lock().unwrap()[self.side] = path;
    }

    /// The pace last asked for by either side; there is no heartbeat to
    /// keep it.
    ///
    /// # Panics
    /// If the internal lock is poisoned.
    #[must_use]
    pub fn paced(&self) -> Option<Duration> {
        *self.link.pace.lock().unwrap()
    }

    /// Ends the link as a network failure would: both sides see
    /// [`LinkEnd::Lost`].
    pub fn lose(&self) {
        self.link.finish(End::Lost);
    }
}

impl Transport for MemTransport {
    type Stream = MemLinkStream;

    fn remote(&self) -> DeviceId {
        self.remote
    }

    fn take(&self, channel: Channel) -> PortResult<MemLinkStream> {
        if !self.kind.has(channel) {
            return Err(PortError::Refused(format!(
                "a {:?} link has no {channel:?}",
                self.kind
            )));
        }
        self.streams.lock().unwrap()[index(channel)]
            .take()
            .ok_or_else(|| PortError::Refused(format!("{channel:?} was taken already")))
    }

    fn path(&self) -> PathInfo {
        self.link.path.lock().unwrap()[self.side].clone()
    }

    fn pace(&self, every: Option<Duration>) {
        *self.link.pace.lock().unwrap() = every;
    }

    fn close(&self, reason: CloseReason) {
        self.link.finish(End::Closed {
            by: self.side,
            reason,
        });
    }

    async fn ended(&self) -> LinkEnd {
        match self.link.ended.clone().await {
            Ok(End::Closed { by, reason }) if by == self.side => LinkEnd::Closed(reason),
            Ok(End::Closed { reason, .. }) => LinkEnd::ClosedByPeer(reason),
            Ok(End::Lost) | Err(_) => LinkEnd::Lost,
        }
    }
}

impl Drop for MemTransport {
    fn drop(&mut self) {
        self.close(CloseReason::Normal);
    }
}

/// One of a [`MemTransport`]'s streams.
#[derive(Debug)]
pub struct MemLinkStream {
    sink: MemLinkSink,
    source: MemLinkSource,
}

#[derive(Debug)]
pub struct MemLinkSink {
    inner: MemSink,
    link: Arc<Link>,
}

#[derive(Debug)]
pub struct MemLinkSource {
    inner: MemSource,
    ended: Ended,
}

impl FrameSink for MemLinkSink {
    async fn send(&mut self, frame: Vec<u8>) -> PortResult<()> {
        if self.link.is_over() {
            return Err(PortError::Closed);
        }
        self.inner.send(frame).await
    }

    async fn finish(&mut self) -> PortResult<()> {
        if self.link.is_over() {
            return Err(PortError::Closed);
        }
        self.inner.finish().await
    }
}

impl FrameSource for MemLinkSource {
    async fn recv(&mut self) -> PortResult<Option<Vec<u8>>> {
        if self.ended.peek().is_some() {
            return Err(PortError::Closed);
        }
        futures::select_biased! {
            _ = self.ended.clone().fuse() => Err(PortError::Closed),
            frame = self.inner.recv().fuse() => frame,
        }
    }
}

impl Duplex for MemLinkStream {
    async fn send(&mut self, frame: Vec<u8>) -> PortResult<()> {
        self.sink.send(frame).await
    }

    async fn recv(&mut self) -> PortResult<Option<Vec<u8>>> {
        self.source.recv().await
    }

    async fn finish(&mut self) -> PortResult<()> {
        self.sink.finish().await
    }
}

impl SplitDuplex for MemLinkStream {
    type Sink = MemLinkSink;
    type Source = MemLinkSource;

    fn split(self) -> (MemLinkSink, MemLinkSource) {
        (self.sink, self.source)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_ports::PathKind;
    use futures::executor::block_on;

    fn ids() -> (DeviceId, DeviceId) {
        (DeviceId::from_static("d1"), DeviceId::from_static("d2"))
    }

    #[test]
    fn mem_transport_meets_the_contract() {
        block_on(async {
            let (a, b) = ids();
            let (phone, host) = MemTransport::pair(a, b, LinkKind::ClientHost);
            crate::contract::transport(&phone, &host, a, b).await;
        });
    }

    #[test]
    fn a_hosts_link_has_control_alone() {
        let (a, b) = ids();
        let (one, other) = MemTransport::pair(a, b, LinkKind::HostHost);
        for side in [&one, &other] {
            assert!(side.take(Channel::Control).is_ok());
            assert!(matches!(
                side.take(Channel::Live),
                Err(PortError::Refused(_))
            ));
        }
    }

    #[test]
    fn a_lost_link_is_lost_on_both_sides() {
        block_on(async {
            let (a, b) = ids();
            let (phone, host) = MemTransport::pair(a, b, LinkKind::ClientHost);
            host.set_path(PathInfo {
                kind: Some(PathKind::Direct),
                rtt: None,
            });
            assert_eq!(host.path().kind, Some(PathKind::Direct));
            assert_eq!(phone.path().kind, None);
            let mut live = phone.take(Channel::Live).unwrap();
            host.lose();
            assert_eq!(phone.ended().await, LinkEnd::Lost);
            assert_eq!(host.ended().await, LinkEnd::Lost);
            assert_eq!(live.recv().await, Err(PortError::Closed));
        });
    }
}
