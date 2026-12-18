//! A phone's data plane (design §4, §5, P7): collied in this process with
//! its front, workers it starts, the fake agent, and a private hc core.
//!
//! - Ch1 tails a session from the phone's cursor: what the log holds, the
//!   catch-up point, then each event as it happens, until the worker goes.
//! - Bulk pages through the log and moves blobs both ways, in chunks.
//! - Ch2 lists, runs, shares, types into, resizes and kills a terminal;
//!   what the phone draws from its frames is what the program wrote.
//! - A phone that breaks a channel's protocol loses its whole link.
//!
//! Needs the binaries and hc: run through `cargo xtask e2e`.

mod support;

#[path = "../../term-herdr/tests/common/isolated.rs"]
mod isolated;

use collied::daemon::Handle;
use core_ports::{Channel, LinkEnd};
use core_reducer::{TermOutcome, Terminal};
use core_schema::bulk::{BulkBody, BulkDown, BulkUp, CHUNK, ImageRefused};
use core_schema::collab::Liveness;
use core_schema::control::{NewSession, Place, Reply, Request, SessionCommand};
use core_schema::event::Persisted;
use core_schema::ids::{BlobHash, DeviceId, PromptId, Seq, SessionId, TermId};
use core_schema::live::{LiveBody, LiveDown, LiveUp};
use core_schema::net::CloseReason;
use core_schema::term::{MAX_PAGE_ROWS, RowsRefused, TermDown, TermEntry, TermUp};
use isolated::Isolated;
use support::phone::{
    Phone, Stream, configure_echo, ended, start_daemon, start_daemon_with, until,
};
use support::{Logs, text};
use testkit::contract::row_text;

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn a_phone_tails_pages_and_moves_blobs() {
    let dir = support::scratch();
    let root = dir.path().join("data");
    configure_echo(&root);
    let _logs = Logs(root.clone());
    let cwd = tempfile::tempdir().unwrap();
    let (host, peers, _seen) = start_daemon(&root).await;
    let mut phone = Phone::connect(1, host, &peers).await;
    let Reply::Created { session } = phone
        .ask(Request::Create(NewSession {
            session: testkit::new_session(),
            agent: "echo".to_owned(),
            place: Place::Directory {
                path: cwd.path().to_str().unwrap().to_owned(),
            },
            mode: None,
            prompt: text("hello"),
            prompt_id: PromptId([1; 16]),
            shell: None,
        }))
        .await
    else {
        panic!("the session did not start");
    };
    let first = until(&mut phone, session, ended(1)).await;

    // The log up to now, then the catch-up point.
    let mut live = phone.channel(Channel::Live);
    live.send(&LiveUp::Watch {
        session,
        after: Seq(0),
        watch: 7,
    })
    .await;
    let mut tailed = Vec::new();
    let caught_up = live
        .until(|down: LiveDown| match down {
            LiveDown::Frame(frame) => {
                // Each frame says which watch it is for.
                assert_eq!((frame.session, frame.watch), (session, 7));
                if let LiveBody::Event(event) = frame.body {
                    tailed.push(event.updated_seq);
                }
                None
            }
            LiveDown::CaughtUp {
                session: s,
                watch,
                seq,
            } => {
                assert_eq!((s, watch), (session, 7));
                Some(seq)
            }
            LiveDown::Ended { ending, .. } => panic!("the watch ended: {ending:?}"),
        })
        .await;
    assert!(caught_up >= first.max_seq, "{caught_up:?} {first:?}");
    assert!(!tailed.is_empty() && tailed.iter().all(|s| *s <= caught_up));

    // Then each event as it happens.
    let reply = phone
        .ask(Request::Command {
            session,
            command: SessionCommand::Prompt {
                id: PromptId([2; 16]),
                content: text("needle"),
            },
        })
        .await;
    assert!(
        matches!(reply, Reply::Turn { queued: false, .. }),
        "{reply:?}"
    );
    live.until(|down: LiveDown| match down {
        LiveDown::Frame(frame) => match frame.body {
            LiveBody::Event(e) if e.updated_seq > caught_up => Some(()),
            _ => None,
        },
        other => panic!("{other:?}"),
    })
    .await;
    let second = until(&mut phone, session, ended(2)).await;

    let mut bulk = phone.channel(Channel::Bulk);
    pages(&mut bulk, session, second.max_seq).await;
    blobs(&mut bulk).await;
    blobs_take_turns(&mut bulk, session).await;

    watch_ends(&mut phone, &mut live, session).await;

    // A chunk of no upload breaks Bulk's protocol: the link goes.
    let breaker = Phone::connect(2, host, &peers).await;
    breaker
        .channel(Channel::Bulk)
        .send(&BulkUp::PutChunk {
            id: 9,
            bytes: vec![1],
        })
        .await;
    assert_eq!(
        breaker.ended().await,
        LinkEnd::ClosedByPeer(CloseReason::Protocol)
    );
}

/// The worker goes, and so does the watch; a dead session cannot be
/// watched.
async fn watch_ends(phone: &mut Phone, live: &mut Stream, session: SessionId) {
    phone
        .ask(Request::Command {
            session,
            command: SessionCommand::Shutdown,
        })
        .await;
    live.until(|down: LiveDown| match down {
        LiveDown::Ended { session: s, .. } if s == session => Some(()),
        _ => None,
    })
    .await;
    until(phone, session, |s| s.liveness == Liveness::Dead).await;
    live.send(&LiveUp::Watch {
        session,
        after: Seq(0),
        watch: 8,
    })
    .await;
    let LiveDown::Ended { ending, watch, .. } = live.recv().await else {
        panic!("a dead session was watched");
    };
    assert_eq!((ending, watch), (core_schema::live::Ending::Stopped, 8));
}

/// Pages through `session`'s log: small pages that say more follow, the
/// whole log in order, and a refusal for a session that is not there.
async fn pages(bulk: &mut Stream, session: SessionId, max_seq: Seq) {
    let mut events: Vec<Persisted> = Vec::new();
    let mut after = Seq(0);
    for id in 1.. {
        bulk.send(&BulkUp::Sync {
            id,
            session,
            after,
            limit: 2,
        })
        .await;
        let BulkDown {
            id: got,
            body: BulkBody::Page { events: page, more },
        } = bulk.recv().await
        else {
            panic!("no page");
        };
        assert_eq!(got, id);
        assert!(page.len() <= 2);
        assert!(page.iter().all(|e| e.updated_seq > after));
        if let Some(last) = page.last() {
            after = last.updated_seq;
        }
        events.extend(page);
        if !more {
            break;
        }
    }
    assert!(events.len() > 2, "{events:?}");
    assert!(
        events
            .windows(2)
            .all(|w| w[0].updated_seq < w[1].updated_seq)
    );
    assert_eq!(after, max_seq);

    bulk.send(&BulkUp::Sync {
        id: 0,
        session: SessionId([7; 16]),
        after: Seq(0),
        limit: 10,
    })
    .await;
    let BulkDown {
        body: BulkBody::Failed(why),
        ..
    } = bulk.recv().await
    else {
        panic!("a missing session was paged");
    };
    assert!(why.contains("no such session"), "{why}");
}

/// Stores a blob of more than one chunk, reads it back in chunks, and is
/// refused it at the wrong size.
async fn blobs(bulk: &mut Stream) {
    let bytes: Vec<u8> = (0..CHUNK + 5)
        .map(|i| u8::try_from(i % 251).unwrap())
        .collect();
    bulk.send(&BulkUp::Put {
        id: 1,
        mime: "application/octet-stream".to_owned(),
        size: bytes.len() as u64,
    })
    .await;
    for chunk in bytes.chunks(CHUNK) {
        bulk.send(&BulkUp::PutChunk {
            id: 1,
            bytes: chunk.to_vec(),
        })
        .await;
    }
    let hash = BlobHash(*blake3::hash(&bytes).as_bytes());
    assert_eq!(
        bulk.recv::<BulkDown>().await,
        BulkDown {
            id: 1,
            body: BulkBody::Stored(hash)
        }
    );

    bulk.send(&BulkUp::Blob {
        id: 2,
        hash,
        size: bytes.len() as u64,
    })
    .await;
    let mut read = Vec::new();
    let mut chunks = 0;
    loop {
        let down: BulkDown = bulk.recv().await;
        assert_eq!(down.id, 2);
        match down.body {
            BulkBody::Chunk(chunk) => {
                assert!(chunk.len() <= CHUNK);
                chunks += 1;
                read.extend(chunk);
            }
            BulkBody::BlobEnd => break,
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(chunks, 2);
    assert!(read == bytes, "the blob came back different");

    bulk.send(&BulkUp::Blob {
        id: 3,
        hash,
        size: 10,
    })
    .await;
    assert!(matches!(
        bulk.recv::<BulkDown>().await.body,
        BulkBody::Failed(_)
    ));
}

/// Stores a blob of three chunks.
async fn three_chunks(bulk: &mut Stream) -> (BlobHash, u64) {
    let bytes = vec![7u8; 2 * CHUNK + 1];
    bulk.send(&BulkUp::Put {
        id: 10,
        mime: "application/octet-stream".to_owned(),
        size: bytes.len() as u64,
    })
    .await;
    for chunk in bytes.chunks(CHUNK) {
        bulk.send(&BulkUp::PutChunk {
            id: 10,
            bytes: chunk.to_vec(),
        })
        .await;
    }
    let BulkBody::Stored(hash) = bulk.recv::<BulkDown>().await.body else {
        panic!("the blob was not stored");
    };
    (hash, bytes.len() as u64)
}

/// A page asked for while blobs go out is answered, also past the blobs
/// that go at once; a cancelled blob sends nothing more, on its way or
/// waiting. (Which comes first, the page or a blob's end, is up to their
/// reads: neither waits for the other, as collied's own tests show.)
async fn blobs_take_turns(bulk: &mut Stream, session: SessionId) {
    let (hash, size) = three_chunks(bulk).await;
    let sync = |id| BulkUp::Sync {
        id,
        session,
        after: Seq(0),
        limit: 1,
    };
    bulk.send(&BulkUp::Blob { id: 11, hash, size }).await;
    bulk.send(&sync(12)).await;
    let mut ends = Vec::new();
    while ends.len() < 2 {
        let down: BulkDown = bulk.recv().await;
        match down.body {
            BulkBody::Chunk(_) => assert_eq!(down.id, 11),
            BulkBody::BlobEnd | BulkBody::Page { .. } => ends.push(down.id),
            other => panic!("{other:?}"),
        }
    }
    ends.sort_unstable();
    assert_eq!(ends, [11, 12]);

    bulk.send(&BulkUp::Blob { id: 13, hash, size }).await;
    bulk.send(&BulkUp::Cancel { id: 13 }).await;
    bulk.send(&sync(14)).await;
    loop {
        let down: BulkDown = bulk.recv().await;
        match down.body {
            BulkBody::Chunk(_) if down.id == 13 => {}
            BulkBody::Page { .. } if down.id == 14 => break,
            other => panic!("{}: {other:?}", down.id),
        }
    }
    // Nothing more of it: the next answer is the next request's.
    bulk.send(&sync(15)).await;
    assert_eq!(bulk.recv::<BulkDown>().await.id, 15);

    // More blobs than go at once: a page is still answered, and a blob
    // still waiting for its turn can be cancelled.
    for id in 20..26 {
        bulk.send(&BulkUp::Blob { id, hash, size }).await;
    }
    bulk.send(&BulkUp::Cancel { id: 25 }).await;
    bulk.send(&sync(30)).await;
    let mut ended = Vec::new();
    let mut paged = false;
    while ended.len() < 5 || !paged {
        let down: BulkDown = bulk.recv().await;
        match down.body {
            BulkBody::Chunk(_) => assert_ne!(down.id, 25, "a cancelled blob was sent"),
            BulkBody::BlobEnd => ended.push(down.id),
            BulkBody::Page { .. } if down.id == 30 => paged = true,
            other => panic!("{}: {other:?}", down.id),
        }
    }
    ended.sort_unstable();
    assert_eq!(ended, [20, 21, 22, 23, 24]);
    bulk.send(&sync(31)).await;
    assert_eq!(bulk.recv::<BulkDown>().await.id, 31, "blob 25 was sent");
}

fn shell(unix: &str, windows: &str) -> Vec<String> {
    if cfg!(windows) {
        [
            "powershell",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            windows,
        ]
        .map(str::to_owned)
        .to_vec()
    } else {
        ["sh", "-c", unix].map(str::to_owned).to_vec()
    }
}

/// A phone's Ch2, remembering the last terminal list it heard.
struct Ch2 {
    stream: Stream,
    terms: Option<Vec<TermEntry>>,
}

impl Ch2 {
    fn of(phone: &Phone) -> Self {
        Self {
            stream: phone.channel(Channel::Terminal),
            terms: None,
        }
    }

    async fn send(&mut self, up: &TermUp) {
        self.stream.send(up).await;
    }

    async fn next(&mut self) -> TermDown {
        let down = self.stream.recv().await;
        match &down {
            TermDown::Terms(terms) => self.terms = Some(terms.clone()),
            TermDown::Unavailable { why } => panic!("terminals unavailable: {why}"),
            _ => {}
        }
        down
    }

    /// The next frame `pick` takes.
    async fn until<U>(&mut self, mut pick: impl FnMut(TermDown) -> Option<U>) -> U {
        loop {
            if let Some(found) = pick(self.next().await) {
                return found;
            }
        }
    }

    /// The list as soon as `wanted` accepts it.
    async fn listed(&mut self, wanted: impl Fn(&[TermEntry]) -> bool) -> Vec<TermEntry> {
        loop {
            if let Some(terms) = &self.terms
                && wanted(terms)
            {
                return terms.clone();
            }
            self.next().await;
        }
    }
}

/// What a phone draws of one terminal, attached as watch `watch`.
struct Drawn {
    term: TermId,
    watch: u64,
    screen: Terminal,
}

impl Drawn {
    fn new(term: TermId, watch: u64) -> Self {
        Self {
            term,
            watch,
            screen: Terminal::default(),
        }
    }

    /// Applies frames until the screen is as `wanted` likes it.
    async fn until(&mut self, ch2: &mut Ch2, wanted: impl Fn(&[String]) -> bool) -> Vec<String> {
        loop {
            let lines = self.lines();
            if wanted(&lines) {
                return lines;
            }
            match ch2.next().await {
                TermDown::Frame { watch, frame } if watch == self.watch => {
                    let screen = std::mem::take(&mut self.screen);
                    let (screen, outcome) = screen.apply(frame);
                    assert!(
                        matches!(outcome, TermOutcome::Applied | TermOutcome::Held),
                        "{outcome:?}"
                    );
                    self.screen = screen;
                }
                TermDown::Detached { term, watch, why }
                    if term == self.term && watch == self.watch =>
                {
                    panic!("detached: {why}; the screen showed {lines:#?}")
                }
                _ => {}
            }
        }
    }

    /// Applies frames until a line reads `line`.
    async fn shows(&mut self, ch2: &mut Ch2, line: &str) {
        self.until(ch2, |l| l.iter().any(|l| l == line)).await;
    }

    fn lines(&self) -> Vec<String> {
        self.screen.screen().map_or_else(Vec::new, |s| {
            s.lines
                .iter()
                .map(|r| row_text(r).trim_end().to_owned())
                .collect()
        })
    }

    fn size(&self) -> Option<(u16, u16)> {
        self.screen.screen().map(|s| (s.cols, s.rows))
    }
}

/// An image a program draws comes in a frame, named by its key, and is
/// fetched over Bulk as a PNG; one no terminal has, or asked of another
/// terminal, is gone.
async fn images(drawn: &mut Drawn, ch2: &mut Ch2, bulk: &mut Stream, term: TermId) {
    ch2.send(&TermUp::Input {
        term,
        watch: drawn.watch,
        bytes: b"img\r".to_vec(),
    })
    .await;
    drawn.shows(ch2, "got img").await;
    let image = drawn.screen.screen().unwrap().images[0];
    assert_eq!((image.image_width, image.image_height), (2, 1));
    let fetch = async |bulk: &mut Stream, id, term, key| {
        bulk.send(&BulkUp::TermImage { id, term, key }).await;
        let mut png = Vec::new();
        loop {
            let down: BulkDown = bulk.recv().await;
            assert_eq!(down.id, id);
            match down.body {
                BulkBody::Chunk(bytes) => png.extend(bytes),
                BulkBody::ImageEnd => return Ok(png),
                BulkBody::ImageRefused(refused) => return Err(refused),
                other => panic!("{other:?}"),
            }
        }
    };
    let png = fetch(bulk, 7, term, image.key).await.unwrap();
    let mut decoder = png::Decoder::new(std::io::Cursor::new(png))
        .read_info()
        .unwrap();
    let mut pixels = vec![0; decoder.output_buffer_size().unwrap()];
    decoder.next_frame(&mut pixels).unwrap();
    assert_eq!(pixels, [0x80, 0x80, 0x80, 0xff, 0xff, 0xff]);

    let nothing = core_schema::ids::ImageKey([0; 32]);
    assert_eq!(fetch(bulk, 8, term, nothing).await, Err(ImageRefused::Gone));
    let other = TermId(term.0.wrapping_add(1));
    assert_eq!(
        fetch(bulk, 9, other, image.key).await,
        Err(ImageRefused::Gone)
    );
}

/// What scrolls off the screen is the host's history, read page by page
/// over Bulk; rows numbered in a past generation are refused.
async fn history(drawn: &mut Drawn, ch2: &mut Ch2, bulk: &mut Stream, term: TermId) {
    // One at a time: sent at once, the tty's echoes could all come before
    // the program's answers, which would then still be on the screen.
    for i in 0..12 {
        ch2.send(&TermUp::Input {
            term,
            watch: drawn.watch,
            bytes: format!("h{i}\r").into_bytes(),
        })
        .await;
        drawn.shows(ch2, &format!("got h{i}")).await;
    }
    let history = drawn.screen.screen().unwrap().history;
    assert!(history.top > history.first, "{history:?}");
    bulk.send(&BulkUp::Rows {
        id: 1,
        term,
        generation: history.generation,
        from: history.first,
        count: MAX_PAGE_ROWS,
    })
    .await;
    let down: BulkDown = bulk.recv().await;
    assert_eq!(down.id, 1);
    let BulkBody::Rows(page) = down.body else {
        panic!("{:?}", down.body);
    };
    assert_eq!(page.from, history.first);
    let texts: Vec<String> = page
        .rows
        .iter()
        .map(|r| row_text(r).trim_end().to_owned())
        .collect();
    for line in ["ready 中文", "got typed", "got h0"] {
        assert!(texts.iter().any(|t| t == line), "{line} not in {texts:#?}");
    }

    bulk.send(&BulkUp::Rows {
        id: 2,
        term,
        generation: history.generation.wrapping_sub(1),
        from: history.first,
        count: 1,
    })
    .await;
    let down: BulkDown = bulk.recv().await;
    assert!(
        matches!(down.body, BulkBody::RowsRefused(RowsRefused::Stale(now)) if now.generation == history.generation),
        "{down:?}"
    );
}

/// Attached as watch 1, then again as watch 2: what was typed for the
/// first is not taken, and only the second's frames come after; then a
/// snapshot at the terminal's size, and what it writes.
async fn attach(ch2: &mut Ch2, term: TermId) -> Drawn {
    ch2.send(&TermUp::Attach { term, watch: 1 }).await;
    ch2.send(&TermUp::Attach { term, watch: 2 }).await;
    ch2.send(&TermUp::Input {
        term,
        watch: 1,
        bytes: b"stale\r".to_vec(),
    })
    .await;
    let mut drawn = Drawn::new(term, 2);
    drawn.shows(ch2, "ready 中文").await;
    assert_eq!(drawn.size(), Some((40, 10)));
    ch2.send(&TermUp::Input {
        term,
        watch: 2,
        bytes: b"typed\r".to_vec(),
    })
    .await;
    let lines = drawn
        .until(ch2, |l| l.iter().any(|l| l == "got typed"))
        .await;
    assert!(
        !lines.iter().any(|l| l.contains("stale")),
        "a replaced watch typed: {lines:#?}"
    );
    drawn
}

/// A second phone shares the screen as it stands, and its resize reaches
/// both; once it detached, its input is refused, not typed.
async fn share(drawn: &mut Drawn, ch2: &mut Ch2, host: DeviceId, peers: &Handle) {
    let term = drawn.term;
    let other = Phone::connect(2, host, peers).await;
    let mut ch2b = Ch2::of(&other);
    // Numbered by that phone: the same number as the first's is no
    // matter.
    ch2b.send(&TermUp::Attach { term, watch: 1 }).await;
    let mut seen = Drawn::new(term, 1);
    seen.shows(&mut ch2b, "got typed").await;
    ch2b.send(&TermUp::Resize {
        term,
        watch: 1,
        cols: 30,
        rows: 8,
    })
    .await;
    for (drawn, ch2) in [(&mut *drawn, &mut *ch2), (&mut seen, &mut ch2b)] {
        drawn.until(ch2, |l| l.len() == 8).await;
        assert_eq!(drawn.size(), Some((30, 8)));
    }

    ch2b.send(&TermUp::Detach { term, watch: 1 }).await;
    ch2b.send(&TermUp::Input {
        term,
        watch: 1,
        bytes: b"lost\r".to_vec(),
    })
    .await;
    ch2b.until(|down: TermDown| match down {
        TermDown::Detached {
            term: t, watch: 1, ..
        } if t == term => Some(()),
        _ => None,
    })
    .await;
    ch2.send(&TermUp::Input {
        term,
        watch: drawn.watch,
        bytes: b"after\r".to_vec(),
    })
    .await;
    let lines = drawn
        .until(ch2, |l| l.iter().any(|l| l == "got after"))
        .await;
    assert!(
        !lines.iter().any(|l| l.contains("lost")),
        "a detached phone typed: {lines:#?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn phones_run_share_and_kill_a_terminal() {
    let core = Isolated::start("front");
    let dir = support::scratch();
    let root = dir.path().join("data");
    std::fs::create_dir_all(&root).unwrap();
    let _logs = Logs(root.clone());
    let (host, peers, _seen) = start_daemon_with(&root, core.command.clone(), None).await;
    let phone = Phone::connect(1, host, &peers).await;
    let mut ch2 = Ch2::of(&phone);

    ch2.send(&TermUp::List).await;
    ch2.listed(<[TermEntry]>::is_empty).await;
    // `img` draws a 2×1 picture: grey, then white.
    let argv = shell(
        "printf 'ready 中文\\r\\n'; while read l; do \
         if [ \"$l\" = img ]; then printf '\\033_Ga=T,i=5,f=24,s=2,v=1,C=1,q=2;gICA////\\033\\\\'; fi; \
         printf 'got %s\\r\\n' \"$l\"; done",
        "[Console]::OutputEncoding = [Text.Encoding]::UTF8; $e = [char]27; \
         [Console]::Out.Write(\"ready 中文`r`n\"); \
         while ($true) { $l = [Console]::ReadLine(); \
         if ($l -eq 'img') { [Console]::Out.Write(\"${e}_Ga=T,i=5,f=24,s=2,v=1,C=1,q=2;gICA////$e\\\") }; \
         [Console]::Out.Write(\"got $l`r`n\") }",
    );
    ch2.send(&TermUp::Run {
        id: 1,
        cwd: core.root().to_string_lossy().into_owned(),
        argv,
        cols: 40,
        rows: 10,
    })
    .await;
    let term = ch2
        .until(|down: TermDown| match down {
            TermDown::Ran { id: 1, result } => Some(result.expect("it ran")),
            _ => None,
        })
        .await;
    let entry = ch2.listed(|t| t.iter().any(|e| e.id == term)).await;
    assert_eq!(entry.len(), 1);
    assert_eq!((entry[0].cols, entry[0].rows), (40, 10));

    // Attached: a snapshot at the terminal's size, then what it writes.
    let mut drawn = attach(&mut ch2, term).await;
    share(&mut drawn, &mut ch2, host, &peers).await;
    let mut bulk = phone.channel(Channel::Bulk);
    history(&mut drawn, &mut ch2, &mut bulk, term).await;
    images(&mut drawn, &mut ch2, &mut bulk, term).await;

    // Killed: the viewer hears it ended, the list says how.
    ch2.send(&TermUp::Kill { id: 2, term }).await;
    let (mut killed, mut detached) = (false, false);
    ch2.until(|down: TermDown| {
        match down {
            TermDown::Killed { id: 2, result } => killed = result.map(|()| true).expect("killed"),
            TermDown::Detached {
                term: t, watch: 2, ..
            } if t == term => detached = true,
            _ => {}
        }
        (killed && detached).then_some(())
    })
    .await;
    // Killed again: the runtime says why not, and the link stays.
    ch2.send(&TermUp::Kill {
        id: 3,
        term: TermId(u32::MAX),
    })
    .await;
    let refused = ch2
        .until(|down: TermDown| match down {
            TermDown::Killed { id: 3, result } => Some(result),
            _ => None,
        })
        .await;
    assert!(refused.is_err(), "an unknown terminal was killed");
    ch2.listed(|t| t.iter().any(|e| e.id == term && e.ended.is_some()))
        .await;

    // A size past the limit breaks Ch2's protocol: the link goes.
    ch2.send(&TermUp::Resize {
        term,
        watch: 2,
        cols: 0,
        rows: 8,
    })
    .await;
    assert_eq!(
        phone.ended().await,
        LinkEnd::ClosedByPeer(CloseReason::Protocol)
    );
}

/// A picker's queries find the session's files, ignored ones left out,
/// and see files made since once a turn has ended; a prompt mentioning
/// what is not there is refused.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn a_picker_finds_a_sessions_files() {
    use core_schema::control::FileHit;
    use core_schema::prompt::{FileRef, Part};

    let dir = support::scratch();
    let root = dir.path().join("data");
    configure_echo(&root);
    let _logs = Logs(root.clone());
    let cwd = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(cwd.path().join("src")).unwrap();
    std::fs::create_dir_all(cwd.path().join("target")).unwrap();
    std::fs::write(cwd.path().join(".gitignore"), "target/\n").unwrap();
    std::fs::write(cwd.path().join("src/lib.rs"), "").unwrap();
    std::fs::write(cwd.path().join("target/lib.rlib"), "").unwrap();
    let (host, peers, _seen) = start_daemon(&root).await;
    let mut phone = Phone::connect(1, host, &peers).await;
    let Reply::Created { session } = phone
        .ask(Request::Create(NewSession {
            session: testkit::new_session(),
            agent: "echo".to_owned(),
            place: Place::Directory {
                path: cwd.path().to_str().unwrap().to_owned(),
            },
            mode: None,
            prompt: text("hello"),
            prompt_id: PromptId([1; 16]),
            shell: None,
        }))
        .await
    else {
        panic!("the session did not start");
    };
    until(&mut phone, session, ended(1)).await;

    let find = |query: &str| Request::Files {
        session,
        query: query.to_owned(),
        limit: 10,
    };
    let Reply::Files(found) = phone.ask(find("lib")).await else {
        panic!("no files");
    };
    assert!(found.complete);
    assert_eq!(found.roots.len(), 1);
    assert_eq!(
        found.hits,
        [FileHit {
            root: 0,
            path: "src/lib.rs".to_owned(),
            dir: false,
            matched: vec![4, 5, 6],
        }]
    );

    // Made now: found once a turn has ended.
    std::fs::write(cwd.path().join("src/later.rs"), "").unwrap();
    let missing = phone
        .ask(Request::Command {
            session,
            command: SessionCommand::Prompt {
                id: PromptId([2; 16]),
                content: vec![Part::Mention(FileRef::Workspace {
                    root: 0,
                    path: "src/gone.rs".to_owned(),
                })],
            },
        })
        .await;
    assert!(
        matches!(&missing, Reply::Refused(r) if r.detail.contains("@src/gone.rs")),
        "{missing:?}"
    );
    let reply = phone
        .ask(Request::Command {
            session,
            command: SessionCommand::Prompt {
                id: PromptId([3; 16]),
                content: vec![Part::Mention(FileRef::Workspace {
                    root: 0,
                    path: "src/later.rs".to_owned(),
                })],
            },
        })
        .await;
    assert!(matches!(reply, Reply::Turn { .. }), "{reply:?}");
    until(&mut phone, session, ended(2)).await;
    let Reply::Files(found) = phone.ask(find("later")).await else {
        panic!("no files");
    };
    assert_eq!(found.hits.len(), 1);
    assert_eq!(found.hits[0].path, "src/later.rs");

    let Reply::Refused(_) = phone
        .ask(Request::Files {
            session: SessionId([9; 16]),
            query: "x".to_owned(),
            limit: 10,
        })
        .await
    else {
        panic!("an unknown session's files");
    };
}

/// A phone sees this data directory's terminals and the user's own, each
/// companion with its session; another data directory's never.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the binaries: run `cargo xtask e2e`"]
async fn phones_see_whose_each_terminal_is_and_never_another_roots() {
    use core_ports::{RunSpec, TerminalRuntime as _, labels};
    use core_schema::term::{TermAssociation, TermRole};

    let core = Isolated::start("scope");
    let dir = support::scratch();
    let root = dir.path().join("data");
    std::fs::create_dir_all(&root).unwrap();
    let _logs = Logs(root.clone());
    let (host, peers, _seen) = start_daemon_with(&root, core.command.clone(), None).await;
    let hc = term_herdr::HerdrRuntime::new(core.command.clone());
    let ours = root.to_string_lossy().into_owned();
    let session = SessionId([4; 16]);
    let run = |labels| {
        hc.run(RunSpec {
            argv: Vec::new(),
            cwd: dir.path().to_string_lossy().into_owned(),
            env: std::collections::BTreeMap::new(),
            labels,
            cols: 80,
            rows: 24,
        })
    };
    let companion = run(labels::companion(&ours, session, "t1"))
        .await
        .unwrap()
        .id;
    let by_hand = run(labels::by_hand(&ours, "h")).await.unwrap().id;
    let users = run(std::collections::BTreeMap::new()).await.unwrap().id;
    let elsewhere = run(labels::companion("/elsewhere", session, "t2"))
        .await
        .unwrap()
        .id;

    let phone = Phone::connect(1, host, &peers).await;
    let mut ch2 = Ch2::of(&phone);
    ch2.send(&TermUp::List).await;
    let listed = ch2.listed(|terms| terms.len() >= 3).await;
    let whose: Vec<_> = listed
        .iter()
        .map(|t| (t.id, t.association.clone()))
        .collect();
    assert_eq!(
        whose,
        [
            (
                companion,
                Some(TermAssociation {
                    session,
                    role: TermRole::Companion,
                    shell: Some("t1".to_owned())
                })
            ),
            (by_hand, None),
            (users, None),
        ]
    );
    assert!(!listed.iter().any(|t| t.id == elsewhere));

    // Followed no more, then again: the list comes afresh, at once.
    ch2.send(&TermUp::Unlist).await;
    ch2.terms = None;
    ch2.send(&TermUp::List).await;
    assert_eq!(ch2.listed(|_| true).await.len(), listed.len());
}
