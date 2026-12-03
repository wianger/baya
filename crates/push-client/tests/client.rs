//! `PushClient` against an in-memory relay: one link at a time, redialed
//! when it breaks, and the relay kept up to date with the CRL.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use core_ports::{PortError, PortResult, PushOutcome, PushPriority, PushSink as _, SealedPush};
use core_schema::ids::DeviceId;
use core_schema::push::{PushReply, PushRequest};
use push_client::{PushClient, Relay, RelayLink};

/// A link's state, as the test controls it.
#[derive(Clone, Default)]
struct Flags {
    closed: Arc<AtomicBool>,
    /// Dead without knowing it: calls fail, yet it does not say closed.
    silently_dead: Arc<AtomicBool>,
}

/// What the relay saw, per link.
#[derive(Default)]
struct Seen {
    links: Vec<Vec<PushRequest>>,
    flags: Vec<Flags>,
    /// The next dial fails.
    refuse_dial: bool,
    /// Tokens the push service no longer knows.
    dead_tokens: Vec<String>,
}

#[derive(Clone, Default)]
struct FakeRelay(Arc<Mutex<Seen>>);

#[derive(Clone)]
struct FakeLink {
    seen: Arc<Mutex<Seen>>,
    index: usize,
    flags: Flags,
}

impl FakeRelay {
    fn seen(&self) -> std::sync::MutexGuard<'_, Seen> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The flags of the `index`th link handed out.
    fn link(&self, index: usize) -> Flags {
        self.seen().flags[index].clone()
    }
}

impl Relay for FakeRelay {
    type Link = FakeLink;

    fn dial(&self) -> impl Future<Output = PortResult<FakeLink>> + Send {
        std::future::ready(self.dial_now())
    }
}

impl FakeRelay {
    fn dial_now(&self) -> PortResult<FakeLink> {
        let mut seen = self.seen();
        if std::mem::take(&mut seen.refuse_dial) {
            return Err(PortError::Timeout);
        }
        seen.links.push(Vec::new());
        let flags = Flags::default();
        seen.flags.push(flags.clone());
        Ok(FakeLink {
            seen: self.0.clone(),
            index: seen.links.len() - 1,
            flags,
        })
    }
}

impl RelayLink for FakeLink {
    fn call(&self, request: PushRequest) -> impl Future<Output = PortResult<PushReply>> + Send {
        std::future::ready(self.call_now(request))
    }

    fn is_closed(&self) -> bool {
        self.flags.closed.load(Ordering::SeqCst)
    }
}

impl FakeLink {
    fn call_now(&self, request: PushRequest) -> PortResult<PushReply> {
        if self.flags.closed.load(Ordering::SeqCst)
            || self.flags.silently_dead.load(Ordering::SeqCst)
        {
            return Err(PortError::Closed);
        }
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        let reply = match &request {
            PushRequest::Send(push) if seen.dead_tokens.contains(&push.token) => {
                PushReply::Sent(PushOutcome::TokenInvalidated)
            }
            PushRequest::Send(push) if push.token == "refused" => {
                PushReply::Refused("the push service said no".to_owned())
            }
            PushRequest::Send(_) => PushReply::Sent(PushOutcome::Delivered),
            PushRequest::Crl { .. } => PushReply::Merged,
        };
        seen.links[self.index].push(request);
        Ok(reply)
    }
}

fn push(token: &str) -> SealedPush {
    SealedPush {
        device: DeviceId([1; 32]),
        token: token.to_owned(),
        priority: PushPriority::Normal,
        ttl: Duration::from_millis(90_900),
        kid: [3; 8],
        ct: vec![9; 4],
    }
}

fn crl(n: u8) -> PushRequest {
    PushRequest::Crl {
        crl: vec![n],
        issuers: vec![vec![n, n]],
    }
}

fn kinds(requests: &[PushRequest]) -> Vec<String> {
    requests
        .iter()
        .map(|r| match r {
            PushRequest::Send(p) => format!("send {} {}s", p.token, p.ttl_secs),
            PushRequest::Crl { crl, .. } => format!("crl {}", crl[0]),
        })
        .collect()
}

#[tokio::test]
async fn one_link_carries_pushes_and_the_newest_crl() {
    let relay = FakeRelay::default();
    let client = PushClient::new(relay.clone());

    // Known before any link: nothing to send yet.
    client.crl_changed(vec![1], vec![vec![1, 1]]).await.unwrap();
    assert_eq!(relay.seen().links.len(), 0);

    assert_eq!(
        client.send(push("a")).await.unwrap(),
        PushOutcome::Delivered
    );
    assert_eq!(
        client.send(push("b")).await.unwrap(),
        PushOutcome::Delivered
    );
    // An open link hears of a new list at once.
    client.crl_changed(vec![2], vec![vec![2, 2]]).await.unwrap();
    relay.seen().dead_tokens.push("c".to_owned());
    assert_eq!(
        client.send(push("c")).await.unwrap(),
        PushOutcome::TokenInvalidated
    );
    assert!(matches!(
        client.send(push("refused")).await,
        Err(PortError::Refused(_))
    ));

    let seen = relay.seen();
    assert_eq!(seen.links.len(), 1, "one dial for everything");
    assert_eq!(
        kinds(&seen.links[0]),
        [
            "crl 1",
            "send a 90s",
            "send b 90s",
            "crl 2",
            "send c 90s",
            "send refused 90s"
        ]
    );
    assert_eq!(seen.links[0][0], crl(1));
}

#[tokio::test]
async fn a_broken_link_is_replaced_and_told_the_crl_again() {
    let relay = FakeRelay::default();
    let client = PushClient::new(relay.clone());
    client.crl_changed(vec![5], vec![vec![5, 5]]).await.unwrap();
    client.send(push("a")).await.unwrap();

    // Closed, and known to be: the next push dials.
    relay.link(0).closed.store(true, Ordering::SeqCst);
    client.send(push("b")).await.unwrap();

    // Dead without anyone knowing: the push fails once on it, then goes
    // out on a new link.
    relay.link(1).silently_dead.store(true, Ordering::SeqCst);
    client.send(push("c")).await.unwrap();

    // The relay cannot be reached: the push fails, the next one dials.
    relay.link(2).closed.store(true, Ordering::SeqCst);
    relay.seen().refuse_dial = true;
    assert_eq!(client.send(push("d")).await, Err(PortError::Timeout));
    client.send(push("e")).await.unwrap();

    let seen = relay.seen();
    let links: Vec<Vec<String>> = seen.links.iter().map(|l| kinds(l)).collect();
    assert_eq!(
        links,
        [
            vec!["crl 5", "send a 90s"],
            vec!["crl 5", "send b 90s"],
            vec!["crl 5", "send c 90s"],
            vec!["crl 5", "send e 90s"],
        ]
    );
}
