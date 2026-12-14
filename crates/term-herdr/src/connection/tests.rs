//! The connection and attachment without an hc: frames written are read
//! from the writer's queue, replies and frames are handed in.

use core_ports::TermAttachment as _;

use super::*;
use crate::attach::HerdrAttachment;

fn simulated() -> (Arc<Connection>, mpsc::UnboundedReceiver<Vec<u8>>) {
    let (writer, output) = mpsc::unbounded_channel();
    let conn = Connection {
        writer,
        shared: Arc::default(),
        child: Mutex::new(None),
    };
    (Arc::new(conn), output)
}

/// hc's reply to the first call: it opened channel 12.
const OPENED: &[u8] = br#"{"jsonrpc":"2.0","id":1,"result":{"channel":12}}"#;

fn opening(conn: &Arc<Connection>) -> tokio::task::JoinHandle<PortResult<(u32, Value)>> {
    let conn = Arc::clone(conn);
    tokio::spawn(async move {
        conn.open_channel(
            "terminal.attach",
            json!({}),
            Sink::Discard,
            Duration::from_secs(10),
        )
        .await
    })
}

#[tokio::test]
async fn an_open_given_up_before_its_reply_closes_the_stream_it_opens() {
    let (conn, mut output) = simulated();
    let open = opening(&conn);
    output.recv().await.expect("the call");
    open.abort();
    assert!(open.await.is_err_and(|e| e.is_cancelled()));
    assert_eq!(reply(&conn.shared, OPENED).unwrap(), Some(12));
    assert!(!lock(&conn.shared).channels.contains_key(&12));
}

#[tokio::test]
async fn an_open_given_up_after_its_reply_closes_the_stream_it_opened() {
    let (conn, mut output) = simulated();
    let rx = {
        // The reply lands before the caller is polled again.
        let (tx, rx) = oneshot::channel();
        lock(&conn.shared).next_id = 1;
        lock(&conn.shared).pending.insert(
            1,
            Pending {
                reply: tx,
                opens: Some(Sink::Discard),
            },
        );
        rx
    };
    assert_eq!(reply(&conn.shared, OPENED).unwrap(), None);
    assert!(lock(&conn.shared).channels.contains_key(&12));
    drop(Waiting {
        conn: &conn,
        id: 1,
        rx: Some(rx),
    });
    assert!(!lock(&conn.shared).channels.contains_key(&12));
    assert_eq!(
        output.try_recv().unwrap(),
        frame::encode(12, kind::CLOSE, &[])
    );
}

#[tokio::test]
async fn an_open_answered_keeps_its_stream() {
    let (conn, mut output) = simulated();
    let open = opening(&conn);
    output.recv().await.expect("the call");
    assert_eq!(reply(&conn.shared, OPENED).unwrap(), None);
    assert_eq!(open.await.unwrap().unwrap().0, 12);
    assert!(lock(&conn.shared).channels.contains_key(&12));
    assert!(output.try_recv().is_err());
}

fn resized(cols: u16, rows: u16) -> Frame {
    Frame {
        channel: 11,
        kind: kind::RESIZE,
        payload: frame::size(cols, rows),
    }
}

/// The sizes the typing stream asked for since last looked.
fn asked(output: &mut mpsc::UnboundedReceiver<Vec<u8>>) -> Vec<(u16, u16)> {
    std::iter::from_fn(|| output.try_recv().ok())
        .filter(|bytes| bytes[..4] == 12u32.to_le_bytes() && bytes[4] == kind::RESIZE)
        .map(|bytes| frame::parse_size(&bytes[9..]).expect("a size"))
        .collect()
}

/// An attachment of 80×24 whose typing stream is open at that size.
async fn typing() -> (
    HerdrAttachment,
    mpsc::UnboundedSender<Frame>,
    mpsc::UnboundedReceiver<Vec<u8>>,
) {
    let (conn, mut output) = simulated();
    let (frames, rx) = mpsc::unbounded_channel();
    let mut attached = HerdrAttachment::new(
        Arc::clone(&conn),
        "t1".to_owned(),
        11,
        rx,
        (80, 24),
        Duration::from_secs(10),
    );
    let (typed, ()) = tokio::join!(attached.input(b"x".to_vec()), async {
        output.recv().await.expect("the attach call");
        assert_eq!(reply(&conn.shared, OPENED).unwrap(), None);
    });
    typed.unwrap();
    output.try_recv().expect("the key");
    (attached, frames, output)
}

#[tokio::test]
async fn announcements_of_quick_takeovers_take_nothing_over_again() {
    let (mut attached, frames, mut output) = typing().await;
    attached.resize(90, 24).await.unwrap();
    attached.resize(100, 24).await.unwrap();
    assert_eq!(asked(&mut output), [(90, 24), (100, 24)]);
    for cols in [90, 100] {
        frames.send(resized(cols, 24)).unwrap();
        attached.next().await.unwrap().unwrap();
    }
    assert_eq!(asked(&mut output), []);
}

#[tokio::test]
async fn another_viewers_size_is_followed_once_ours_are_announced() {
    let (mut attached, frames, mut output) = typing().await;
    attached.resize(90, 24).await.unwrap();
    assert_eq!(asked(&mut output), [(90, 24)]);
    frames.send(resized(90, 24)).unwrap();
    attached.next().await.unwrap().unwrap();
    // Another viewer takes it over.
    frames.send(resized(120, 40)).unwrap();
    attached.next().await.unwrap().unwrap();
    assert_eq!(asked(&mut output), [(120, 40)]);
    // Typing now keeps that size: nothing is asked again.
    attached.input(b"y".to_vec()).await.unwrap();
    assert_eq!(asked(&mut output), []);
}

#[tokio::test]
async fn a_size_hc_chose_for_a_takeover_is_kept() {
    let (mut attached, frames, mut output) = typing().await;
    attached.resize(2000, 24).await.unwrap();
    assert_eq!(asked(&mut output), [(2000, 24)]);
    // hc held it to what it allows.
    frames.send(resized(1000, 24)).unwrap();
    attached.next().await.unwrap().unwrap();
    assert_eq!(asked(&mut output), [(1000, 24)]);
}

#[tokio::test]
async fn asking_again_for_the_size_asked_sends_nothing() {
    let (mut attached, _frames, mut output) = typing().await;
    attached.resize(90, 24).await.unwrap();
    attached.resize(90, 24).await.unwrap();
    assert_eq!(asked(&mut output), [(90, 24)]);
}
