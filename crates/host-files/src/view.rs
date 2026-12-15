//! A file as a viewer reads it: a window of a text file's lines, an image
//! whole (one whose header says its size: its type is what the header
//! says), or a description of anything else. Read through a callback a
//! piece at a time, so a slow reader holds the reading back and one that
//! went away stops it.

use std::io::{self, Read};
use std::path::Path;

use crate::read::{Kind, mime_of};

/// What a file turned out to be.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Viewed {
    /// Text: the pieces are lines `first_line` on, `cut` short of its end.
    Text { first_line: u32, cut: bool },
    /// An image: the pieces are all of it.
    Image { mime: &'static str },
    /// Anything else, or an image too large: no pieces.
    Binary { mime: Option<&'static str> },
}

/// How much is read and sent at a time.
pub const PIECE: usize = 1 << 20;

/// How much of the start is looked at to tell text from binary.
const SNIFF: usize = 8 << 10;

/// The lines kept before a line asked for, when the window starts past
/// the file's start; fewer when they would take more than a third of it.
const BEFORE: usize = 200;

/// The limits a viewer reads within.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// The most of a text sent.
    pub text: usize,
    /// The largest image sent whole.
    pub image: u64,
}

/// Whoever reads a file: handed each piece, and asked between reads
/// whether it still wants the rest, so finding a line far into a file
/// stops as soon as no one waits for it.
pub trait Reader {
    /// Takes a piece; false: the reading stops.
    fn piece(&mut self, piece: &[u8]) -> bool;
    /// Whether the reading goes on.
    fn wanted(&self) -> bool;
}

/// A reader of `piece` that wants the rest while `wanted` says so.
pub fn reader(piece: impl FnMut(&[u8]) -> bool, wanted: impl Fn() -> bool) -> impl Reader {
    struct Watching<P, W>(P, W);
    impl<P: FnMut(&[u8]) -> bool, W: Fn() -> bool> Reader for Watching<P, W> {
        fn piece(&mut self, piece: &[u8]) -> bool {
            (self.0)(piece)
        }
        fn wanted(&self) -> bool {
            (self.1)()
        }
    }
    Watching(piece, wanted)
}

/// The error a read ends with once its reader no longer wants it.
#[derive(Debug)]
struct Unwanted;

impl std::fmt::Display for Unwanted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("no one wants it any more")
    }
}

impl std::error::Error for Unwanted {}

/// A source that stops once its reader no longer wants it.
struct Watched<'a, R, W> {
    source: R,
    reader: &'a W,
}

impl<R: Read, W: Reader> Read for Watched<'_, R, W> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if !self.reader.wanted() {
            return Err(io::Error::other(Unwanted));
        }
        self.source.read(buf)
    }
}

/// Reads what `open` opens (opened again when the line `around` lies
/// past the first window, so a pipe works as a file does), named `name`,
/// handing each piece to `reader`; `None` once it refused one or no
/// longer wanted the rest.
///
/// # Errors
/// It cannot be opened or read.
pub fn view<R: Read>(
    mut open: impl FnMut() -> io::Result<R>,
    name: &str,
    limits: Limits,
    around: Option<u32>,
    mut reader: impl Reader,
) -> io::Result<Option<Viewed>> {
    match read_view(&mut open, name, limits, around, &mut reader) {
        Err(e)
            if e.get_ref()
                .is_some_and(<dyn std::error::Error + Send + Sync>::is::<Unwanted>) =>
        {
            Ok(None)
        }
        other => other,
    }
}

fn read_view<R: Read, W: Reader>(
    open: &mut impl FnMut() -> io::Result<R>,
    name: &str,
    limits: Limits,
    around: Option<u32>,
    reader: &mut W,
) -> io::Result<Option<Viewed>> {
    let mime = mime_of(name);
    // Said of a binary only when it says more than "not text".
    let binary = Viewed::Binary {
        mime: mime.filter(|m| !m.starts_with("text/")),
    };
    let mut window = Vec::new();
    if let Some(mime) = mime.filter(|m| m.starts_with("image/") && *m != "image/svg+xml") {
        Watched {
            source: open()?,
            reader: &*reader,
        }
        .take(limits.image + 1)
        .read_to_end(&mut window)?;
        if window.len() as u64 > limits.image {
            return Ok(Some(Viewed::Binary { mime: Some(mime) }));
        }
        let Some((mime, ..)) = crate::dims::image_header(&window) else {
            return Ok(Some(Viewed::Binary { mime: Some(mime) }));
        };
        for piece in window.chunks(PIECE) {
            if !reader.piece(piece) {
                return Ok(None);
            }
        }
        return Ok(Some(Viewed::Image { mime }));
    }
    Watched {
        source: open()?,
        reader: &*reader,
    }
    .take(limits.text as u64 + 1)
    .read_to_end(&mut window)?;
    if window[..window.len().min(SNIFF)].contains(&0) {
        return Ok(Some(binary));
    }
    let wanted = around.map_or(0, |a| a.max(1) as usize);
    let lines_in = |bytes: &[u8]| bytes.split(|b| *b == b'\n').count() - 1;
    // The line asked for ends within the window: the window is the file's
    // start, and the line where its line ends.
    let reached = window.len() <= limits.text || lines_in(&window[..limits.text]) >= wanted;
    let (first_line, target) = if reached {
        let target = window
            .iter()
            .enumerate()
            .filter(|(_, b)| **b == b'\n')
            .nth(wanted.saturating_sub(2))
            .map_or(0, |(i, _)| if wanted > 1 { i + 1 } else { 0 });
        (1, target)
    } else {
        let Some(at) = start_for(
            Watched {
                source: open()?,
                reader: &*reader,
            },
            wanted,
            limits.text,
        )?
        else {
            // The file has fewer lines than that: its start it is.
            return Ok(send_text(window, (1, 0), limits, reader));
        };
        let mut source = Watched {
            source: open()?,
            reader: &*reader,
        };
        io::copy(&mut (&mut source).take(at.start), &mut io::sink())?;
        window.clear();
        source
            .take(limits.text as u64 + 1)
            .read_to_end(&mut window)?;
        if window[..window.len().min(SNIFF)].contains(&0) {
            return Ok(Some(binary));
        }
        (at.line, at.target)
    };
    Ok(
        send_text(window, (first_line, target), limits, reader).map(|v| match v {
            Viewed::Text { .. } | Viewed::Image { .. } => v,
            Viewed::Binary { .. } => binary,
        }),
    )
}

/// Where a window holding a line starts.
struct WindowAt {
    /// Its first byte in the file: a line's start.
    start: u64,
    /// That line's number.
    line: u32,
    /// Where in it the line asked for starts.
    target: usize,
}

/// Where the window holding line `wanted` starts: a line start, up to
/// [`BEFORE`] lines before it but within a third of the window; `None`
/// when the file ends first.
fn start_for(mut source: impl Read, wanted: usize, window: usize) -> io::Result<Option<WindowAt>> {
    let mut starts = std::collections::VecDeque::with_capacity(BEFORE + 1);
    starts.push_back(0u64);
    let mut line = 1usize;
    let mut at = 0u64;
    let mut buf = vec![0; 64 << 10];
    while line < wanted {
        let n = source.read(&mut buf)?;
        if n == 0 {
            return Ok(None);
        }
        for (i, b) in buf[..n].iter().enumerate() {
            if *b == b'\n' {
                line += 1;
                starts.push_back(at + i as u64 + 1);
                if starts.len() > BEFORE + 1 {
                    starts.pop_front();
                }
                if line == wanted {
                    break;
                }
            }
        }
        at += n as u64;
    }
    let target = *starts.back().expect("one at least");
    let earliest = starts.len() - 1;
    let (back, start) = starts
        .iter()
        .enumerate()
        .find(|(_, s)| target - **s <= (window / 3) as u64)
        .map_or((earliest, target), |(i, s)| (i, *s));
    let first = line - (starts.len() - 1 - back);
    Ok(Some(WindowAt {
        start,
        line: u32::try_from(first).unwrap_or(u32::MAX),
        target: usize::try_from(target - start).unwrap_or(usize::MAX),
    }))
}

/// Sends `window` as text from line `first_line`, the line asked for
/// starting at its byte `target`: cut at the limit where its last whole
/// line ends, unless that would leave out the line asked for (or every
/// line), which is then cut where a character ends; binary after all if
/// it is not UTF-8.
fn send_text(
    mut window: Vec<u8>,
    (first_line, target): (u32, usize),
    limits: Limits,
    reader: &mut impl Reader,
) -> Option<Viewed> {
    let cut = window.len() > limits.text;
    if cut {
        window.truncate(limits.text);
        match window.iter().rposition(|b| *b == b'\n') {
            Some(end) if end >= target => window.truncate(end + 1),
            _ => {
                let valid = match std::str::from_utf8(&window) {
                    Ok(_) => window.len(),
                    Err(e) if e.error_len().is_none() => e.valid_up_to(),
                    Err(_) => return Some(Viewed::Binary { mime: None }),
                };
                window.truncate(valid);
            }
        }
    }
    if std::str::from_utf8(&window).is_err() {
        return Some(Viewed::Binary { mime: None });
    }
    for piece in window.chunks(PIECE) {
        if !reader.piece(piece) {
            return None;
        }
    }
    Some(Viewed::Text { first_line, cut })
}

/// A file of the host read by [`view`], and whether it changed while it
/// was: its size and modification time differ after from before.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileRead {
    pub viewed: Viewed,
    pub size: u64,
    pub changed: bool,
}

/// Reads the host's file `path` for a viewer; `None` once its reader
/// refused a piece or no longer wanted the rest.
///
/// # Errors
/// It is not there, is a directory, a device, a socket or a pipe (never
/// opened: reading one may not end), or cannot be read.
pub fn view_file(
    path: &Path,
    limits: Limits,
    around: Option<u32>,
    reader: impl Reader,
) -> io::Result<Option<FileRead>> {
    let stamp = |path: &Path| std::fs::metadata(path).map(|m| (m.len(), m.modified().ok()));
    match crate::read::kind(path)? {
        Kind::File { .. } => {}
        Kind::Dir => return Err(io::Error::other("it is a folder")),
        Kind::Other => {
            return Err(io::Error::other(
                "it is a device, socket or pipe, which is never read",
            ));
        }
    }
    let before = stamp(path)?;
    let name = path
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let Some(viewed) = view(|| std::fs::File::open(path), &name, limits, around, reader)? else {
        return Ok(None);
    };
    let after = stamp(path)?;
    Ok(Some(FileRead {
        viewed,
        size: after.0,
        changed: after != before,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SMALL: Limits = Limits {
        text: 64,
        image: 16,
    };

    fn read(bytes: &[u8], name: &str, around: Option<u32>) -> (Option<Viewed>, Vec<u8>) {
        let mut got = Vec::new();
        let viewed = view(
            || Ok(bytes),
            name,
            SMALL,
            around,
            reader(
                |piece| {
                    got.extend_from_slice(piece);
                    true
                },
                || true,
            ),
        )
        .unwrap();
        (viewed, got)
    }

    fn numbered(lines: usize) -> Vec<u8> {
        use std::fmt::Write as _;
        let mut text = String::new();
        for i in 1..=lines {
            let _ = writeln!(text, "line {i:03}");
        }
        text.into_bytes()
    }

    #[test]
    fn a_small_text_comes_whole() {
        let (viewed, got) = read(b"a\nb\n", "x.rs", None);
        assert_eq!(
            viewed,
            Some(Viewed::Text {
                first_line: 1,
                cut: false
            })
        );
        assert_eq!(got, b"a\nb\n");
        let (empty, none) = read(b"", "empty", None);
        assert_eq!(
            empty,
            Some(Viewed::Text {
                first_line: 1,
                cut: false
            })
        );
        assert_eq!(none, b"");
    }

    #[test]
    fn a_long_text_is_cut_where_a_line_ends() {
        // Nine bytes a line: seven fit in 64.
        let (viewed, got) = read(&numbered(20), "x.txt", None);
        assert_eq!(
            viewed,
            Some(Viewed::Text {
                first_line: 1,
                cut: true
            })
        );
        assert_eq!(got, &numbered(7)[..]);
    }

    #[test]
    fn a_line_past_the_window_is_read_around() {
        let all = numbered(100);
        let (viewed, got) = read(&all, "x.txt", Some(50));
        // A third of 64 is 21 bytes: two lines before the one asked for.
        assert_eq!(
            viewed,
            Some(Viewed::Text {
                first_line: 48,
                cut: true
            })
        );
        assert!(
            got.starts_with(b"line 048\nline 049\nline 050\n"),
            "{}",
            String::from_utf8_lossy(&got)
        );
        // Within the first window: from the start.
        assert_eq!(
            read(&all, "x.txt", Some(3)).0,
            Some(Viewed::Text {
                first_line: 1,
                cut: true
            })
        );
        // Past the end: from the start.
        assert_eq!(
            read(&all, "x.txt", Some(500)).0,
            Some(Viewed::Text {
                first_line: 1,
                cut: true
            })
        );
    }

    #[test]
    fn a_cut_never_splits_a_character() {
        let long = format!("a{}", "é".repeat(40));
        let (viewed, got) = read(long.as_bytes(), "x.txt", None);
        assert_eq!(
            viewed,
            Some(Viewed::Text {
                first_line: 1,
                cut: true
            })
        );
        assert_eq!(got.len(), 63);
        assert!(std::str::from_utf8(&got).is_ok());
    }

    #[test]
    fn binaries_are_described_and_images_sent() {
        assert_eq!(
            read(b"\x7fELF\0\0", "a.out", None),
            (Some(Viewed::Binary { mime: None }), Vec::new())
        );
        assert_eq!(
            read(b"\xff\xfe", "x.txt", None).0,
            Some(Viewed::Binary { mime: None })
        );
        let gif = b"GIF89a\x01\x00\x01\x00";
        let (image, bytes) = read(gif, "a.gif", None);
        assert_eq!(image, Some(Viewed::Image { mime: "image/gif" }));
        assert_eq!(bytes, gif);
        // Named for one type, it is the type its header says.
        assert_eq!(
            read(gif, "a.png", None).0,
            Some(Viewed::Image { mime: "image/gif" })
        );
        // A header that says no size: no image.
        assert_eq!(
            read(b"\x89PNG", "a.png", None),
            (
                Some(Viewed::Binary {
                    mime: Some("image/png")
                }),
                Vec::new()
            )
        );
        let large = vec![0; 17];
        assert_eq!(
            read(&large, "a.png", None),
            (
                Some(Viewed::Binary {
                    mime: Some("image/png")
                }),
                Vec::new()
            )
        );
        assert_eq!(
            read(b"%PDF\0", "a.pdf", None).0,
            Some(Viewed::Binary {
                mime: Some("application/pdf")
            })
        );
    }

    #[test]
    fn a_refused_piece_stops_the_reading() {
        let viewed = view(
            || Ok(&b"text"[..]),
            "x",
            SMALL,
            None,
            reader(|_| false, || true),
        )
        .unwrap();
        assert_eq!(viewed, None);
    }

    #[test]
    fn a_long_line_asked_for_is_shown_not_only_the_lines_before_it() {
        let text = format!("one\ntwo\n{}\nfour\n", "a".repeat(80));
        let (viewed, got) = read(text.as_bytes(), "f", Some(3));
        let got = String::from_utf8(got).unwrap();
        assert!(got.starts_with("one\ntwo\naaaa"), "{got:?}");
        assert_eq!(got.len(), 64);
        assert_eq!(
            viewed,
            Some(Viewed::Text {
                first_line: 1,
                cut: true
            })
        );
        // Asked for from the start, the same line, cut where a character ends.
        let (_, got) = read(text.as_bytes(), "f", Some(1));
        assert_eq!(String::from_utf8(got).unwrap(), "one\ntwo\n");
    }

    /// A long text read a little at a time, counting the reads.
    struct Counted<'a> {
        left: usize,
        reads: &'a std::cell::Cell<usize>,
    }

    impl Read for Counted<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.reads.set(self.reads.get() + 1);
            let n = buf.len().min(self.left).min(16);
            buf[..n].fill(b'\n');
            self.left -= n;
            Ok(n)
        }
    }

    #[test]
    fn a_reader_that_wants_no_more_stops_the_search_for_its_line() {
        let reads = std::cell::Cell::new(0);
        let open = || {
            Ok(Counted {
                left: 1 << 20,
                reads: &reads,
            })
        };
        let wanted = std::cell::Cell::new(true);
        let watcher = reader(
            |_| true,
            || {
                // Wanted for the first window and a little of the search.
                let more = reads.get() < 20;
                wanted.set(more);
                more
            },
        );
        let viewed = view(open, "f", SMALL, Some(900_000), watcher).unwrap();
        assert_eq!(viewed, None);
        assert!(!wanted.get());
        assert!(reads.get() <= 21, "{} reads", reads.get());
    }

    #[test]
    fn folders_and_missing_files_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        assert!(view_file(dir.path(), SMALL, None, reader(|_| true, || true)).is_err());
        assert!(
            view_file(
                &dir.path().join("gone"),
                SMALL,
                None,
                reader(|_| true, || true)
            )
            .is_err()
        );
        let file = dir.path().join("a.txt");
        std::fs::write(&file, "hi\n").unwrap();
        let read = view_file(&file, SMALL, None, reader(|_| true, || true))
            .unwrap()
            .unwrap();
        assert_eq!((read.size, read.changed), (3, false));
    }
}
