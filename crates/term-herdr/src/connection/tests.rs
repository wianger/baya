//! The connection and attachment without an hc: frames written are read
//! from the writer's queue, replies and frames are handed in.

use core_ports::TermAttachment as _;

use super::*;
use crate::attach::HerdrAttachment;

/// Input goes to hc in frames of this many bytes.
const INPUT_FRAME: usize = 1 << 20;

/// What the connection wrote to hc, as hc reads it: each write's share
/// of the budget given back as it is read.
struct Written(mpsc::UnboundedReceiver<Write>);

impl Written {
    async fn recv(&mut self) -> Option<Vec<u8>> {
        self.0.recv().await.map(|(bytes, _)| bytes)
    }

    fn try_recv(&mut self) -> Result<Vec<u8>, mpsc::error::TryRecvError> {
        self.0.try_recv().map(|(bytes, _)| bytes)
    }
}

fn simulated() -> (Arc<Connection>, Written) {
    let (writer, written) = mpsc::unbounded_channel();
    let conn = Connection {
        writer,
        budget: Arc::new(tokio::sync::Semaphore::new(WRITE_BUDGET)),
        shared: Arc::default(),
        child: Mutex::new(None),
    };
    (Arc::new(conn), Written(written))
}

/// hc's reply to the first call: it opened channel 12.
const OPENED: &[u8] = br#"{"jsonrpc":"2.0","id":1,"result":{"channel":12}}"#;
/// A typing stream opened on the terminal made at 5.
const TYPING: &[u8] =
    br#"{"jsonrpc":"2.0","id":1,"result":{"channel":12,"terminal":{"created_ms":5}}}"#;
/// A typing stream opened on another terminal under the same number.
const ANOTHER: &[u8] =
    br#"{"jsonrpc":"2.0","id":1,"result":{"channel":12,"terminal":{"created_ms":6}}}"#;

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
fn asked(output: &mut Written) -> Vec<(u16, u16)> {
    std::iter::from_fn(|| output.try_recv().ok())
        .filter(|bytes| bytes[..4] == 12u32.to_le_bytes() && bytes[4] == kind::RESIZE)
        .map(|bytes| frame::parse_size(&bytes[9..]).expect("a size"))
        .collect()
}

/// An attachment of 80×24 whose typing stream is open at that size.
async fn typing() -> (HerdrAttachment, mpsc::UnboundedSender<Frame>, Written) {
    let (conn, mut output) = simulated();
    let (frames, rx) = mpsc::unbounded_channel();
    let mut attached = HerdrAttachment::new(
        Arc::clone(&conn),
        "t1".to_owned(),
        (11, rx),
        (80, 24),
        5,
        Duration::from_secs(10),
    );
    let (typed, ()) = tokio::join!(attached.input(b"x".to_vec()), async {
        output.recv().await.expect("the attach call");
        assert_eq!(reply(&conn.shared, TYPING).unwrap(), None);
    });
    typed.unwrap();
    output.try_recv().expect("the key");
    (attached, frames, output)
}

/// The typing stream finds another terminal under the number (hc started
/// again since): nothing is typed into it, and the attachment is done.
#[tokio::test]
async fn nothing_is_typed_into_another_terminal_under_the_number() {
    let (conn, mut output) = simulated();
    let (_frames, rx) = mpsc::unbounded_channel();
    let mut attached = HerdrAttachment::new(
        Arc::clone(&conn),
        "t1".to_owned(),
        (11, rx),
        (80, 24),
        5,
        Duration::from_secs(10),
    );
    let (typed, ()) = tokio::join!(attached.input(b"x".to_vec()), async {
        output.recv().await.expect("the attach call");
        assert_eq!(reply(&conn.shared, ANOTHER).unwrap(), None);
    });
    assert!(matches!(typed, Err(PortError::Refused(why)) if why.contains("another terminal")));
    // The stream it opened is closed, and no key went.
    let sent: Vec<Vec<u8>> = std::iter::from_fn(|| output.try_recv().ok()).collect();
    assert!(sent.iter().all(|bytes| bytes[4] == kind::CLOSE), "{sent:?}");
    assert!(attached.input(b"y".to_vec()).await.is_err());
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

#[tokio::test]
async fn input_waits_for_room_among_the_bytes_not_yet_written() {
    let (mut attached, _frames, mut output) = typing().await;
    let chunk = vec![b'x'; WRITE_BUDGET / 2];
    attached.input(chunk.clone()).await.unwrap();
    attached.input(chunk.clone()).await.unwrap();
    // hc reads nothing: a third waits.
    let third = tokio::time::timeout(Duration::from_millis(100), attached.input(chunk.clone()));
    assert!(third.await.is_err(), "input past the budget was queued");
    // hc reads the first (in frames of a megabyte): there is room again.
    for _ in 0..WRITE_BUDGET / 2 / INPUT_FRAME {
        output.recv().await.expect("the first");
    }
    tokio::time::timeout(Duration::from_secs(5), attached.input(chunk))
        .await
        .expect("room again")
        .unwrap();
}
