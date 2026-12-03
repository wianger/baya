//! `PushClient` against an in-memory relay: one link at a time, redialed
//! when it breaks.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use core_ports::{PortError, PortResult, PushOutcome, PushPriority, PushSink as _, SealedPush};
use core_schema::ids::DeviceId;
use core_schema::push;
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
    links: Vec<Vec<push::SealedPush>>,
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
    fn call(
        &self,
        request: push::SealedPush,
    ) -> impl Future<Output = PortResult<PushOutcome>> + Send {
        std::future::ready(self.call_now(request))
    }

    fn is_closed(&self) -> bool {
        self.flags.closed.load(Ordering::SeqCst)
    }
}

impl FakeLink {
    fn call_now(&self, request: push::SealedPush) -> PortResult<PushOutcome> {
        if self.flags.closed.load(Ordering::SeqCst)
            || self.flags.silently_dead.load(Ordering::SeqCst)
        {
            return Err(PortError::Closed);
        }
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        let reply = if seen.dead_tokens.contains(&request.token) {
            PushOutcome::TokenInvalidated
        } else if request.token == "refused" {
            PushOutcome::Failed("the push service said no".to_owned())
        } else {
            PushOutcome::Delivered
        };
        seen.links[self.index].push(request);
        Ok(reply)
    }
}

fn push(token: &str) -> SealedPush {
    SealedPush {
        device: DeviceId::from_static("d1"),
        token: token.to_owned(),
        priority: PushPriority::Normal,
        ttl: Duration::from_millis(90_900),
        kid: [3; 8],
        ct: vec![9; 4],
    }
}

fn kinds(requests: &[push::SealedPush]) -> Vec<String> {
    requests
        .iter()
        .map(|p| format!("send {} {}s", p.token, p.ttl_secs))
        .collect()
}

#[tokio::test]
async fn one_link_carries_every_push() {
    let relay = FakeRelay::default();
    let client = PushClient::new(relay.clone());
    assert_eq!(relay.seen().links.len(), 0, "dialed on the first push");

    assert_eq!(
        client.send(push("a")).await.unwrap(),
        PushOutcome::Delivered
    );
    assert_eq!(
        client.send(push("b")).await.unwrap(),
        PushOutcome::Delivered
    );
    relay.seen().dead_tokens.push("c".to_owned());
    assert_eq!(
        client.send(push("c")).await.unwrap(),
        PushOutcome::TokenInvalidated
    );
    assert!(matches!(
        client.send(push("refused")).await,
        Ok(PushOutcome::Failed(_))
    ));

    let seen = relay.seen();
    assert_eq!(seen.links.len(), 1, "one dial for everything");
    assert_eq!(
        kinds(&seen.links[0]),
        ["send a 90s", "send b 90s", "send c 90s", "send refused 90s"]
    );
}

#[tokio::test]
async fn a_broken_link_is_replaced() {
    let relay = FakeRelay::default();
    let client = PushClient::new(relay.clone());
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
            vec!["send a 90s"],
            vec!["send b 90s"],
            vec!["send c 90s"],
            vec!["send e 90s"],
        ]
    );
}
