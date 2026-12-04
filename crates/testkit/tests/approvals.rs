//! Approvals reach every device, and the first decision wins (design §6,
//! P6 acceptance): cockpitd in this process, a real worker whose agent
//! asks, two phones on in-memory links.
//!
//! Needs the binaries: run through `cargo xtask e2e`.

mod support;

use std::time::Duration;

use cockpitd::daemon::Report;
use core_schema::control::{Notice, PendingApproval, Reply, Request};
use core_schema::event::Decision;
use support::phone::{Phone, reported, start_daemon};
use support::{Client, Logs, fake, session, start_worker};

fn approval(notice: &Notice) -> Option<PendingApproval> {
    match notice {
        Notice::Approval(a) => Some(a.clone()),
        _ => None,
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn one_decision_wins_and_the_other_device_lets_go() {
    let dir = support::scratch();
    let root = dir.path();
    let _logs = Logs(root.to_owned());
    let cwd = tempfile::tempdir().unwrap();
    let (host, peers, mut seen) = start_daemon(root).await;
    peers.roster(
        [1, 2].map(Phone::known).into(),
        std::collections::BTreeMap::new(),
    );

    let mut a = Phone::connect(1, host, &peers).await;
    let mut b = Phone::connect(2, host, &peers).await;

    let s = session(7);
    let _worker = start_worker(root, cwd.path(), s, &fake("v2", "ask"));
    let mut client = Client::connect(root, s).await;
    reported(&mut seen, &Report::Live(s)).await;

    // Asked: both phones are told.
    client.prompt(1).await;
    let (request_id, fence_epoch) = client.asked().await;
    let on_a = a.notice(approval).await;
    let on_b = b.notice(approval).await;
    assert_eq!(on_a, on_b);
    assert_eq!(
        (on_a.host, on_a.session, on_a.request_id),
        (host, s, request_id)
    );

    // Both decide at once: exactly one decision takes effect.
    let resolve = |decision: &str| Request::Resolve {
        session: s,
        request_id,
        fence_epoch,
        decision: Decision::Selected(decision.to_owned()),
    };
    let id_a = a.send(resolve("allow")).await;
    let id_b = b.send(resolve("allow")).await;
    let (reply_a, reply_b) = (a.reply(id_a).await, b.reply(id_b).await);
    let mut replies = [reply_a.clone(), reply_b.clone()];
    replies.sort_by_key(|r| format!("{r:?}"));
    assert_eq!(
        replies,
        [Reply::Resolved, Reply::Stale],
        "{reply_a:?} {reply_b:?}"
    );
    let (winner, loser) = if reply_a == Reply::Resolved {
        (&mut a, &mut b)
    } else {
        (&mut b, &mut a)
    };

    // The other device is told to let go.
    let cancelled = loser
        .notice(|n| match n {
            Notice::Cancel { host, request_id } => Some((*host, *request_id)),
            _ => None,
        })
        .await;
    assert_eq!(cancelled, (host, request_id));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !winner
            .notices
            .iter()
            .any(|n| matches!(n, Notice::Cancel { .. })),
        "the winner was told to cancel"
    );
}
