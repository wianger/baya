//! A real hc terminal seen through term-herdr and term-vt: the engine fed
//! from an attachment shows what hc itself reads off the screen, through
//! output, a resize the attachment asked for and one another viewer made.

#[path = "../../term-herdr/tests/common/isolated.rs"]
mod isolated;

use std::collections::BTreeMap;
use std::time::Duration;

use core_ports::{AttachEvent, RunSpec, TermAttachment as _, TerminalRuntime as _, VtEngine as _};
use core_schema::ids::TermId;
use isolated::Isolated;
use term_herdr::{HerdrAttachment, HerdrRuntime};
use term_vt::GhosttyEngine;
use testkit::contract::row_text;

/// Output is over once the stream has been quiet this long.
const QUIET: Duration = Duration::from_millis(300);
const PATIENCE: Duration = Duration::from_secs(60);

struct Viewer {
    attached: HerdrAttachment,
    vt: GhosttyEngine,
    /// Output bytes fed so far.
    fed: usize,
}

impl Viewer {
    /// Feeds the engine until the stream goes quiet.
    async fn settle(&mut self) {
        while let Ok(event) = tokio::time::timeout(QUIET, self.attached.next()).await {
            match event.unwrap() {
                Some(AttachEvent::Output(bytes)) => {
                    self.fed += bytes.len();
                    self.vt.feed(&bytes);
                }
                Some(AttachEvent::Repaint(bytes)) => {
                    self.fed += bytes.len();
                    self.vt.repaint(&bytes);
                }
                Some(AttachEvent::Resized { cols, rows }) => self.vt.resize(cols, rows),
                Some(AttachEvent::Ended(end)) => panic!("the stream ended: {end:?}"),
                None => panic!("the stream ended"),
            }
        }
    }

    fn lines(&mut self) -> Vec<String> {
        let snapshot = self.vt.snapshot();
        trimmed(snapshot.lines.iter().map(row_text))
    }
}

/// Lines without trailing blanks, and no blank lines at the end.
fn trimmed(lines: impl Iterator<Item = String>) -> Vec<String> {
    let mut lines: Vec<String> = lines.map(|l| l.trim_end().to_owned()).collect();
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines
}

/// `line` as the engine sends it: a Kitty placeholder cell (U+10EEEE and
/// the combining marks that number it) is blank.
fn placeholders_blank(line: &str) -> String {
    let mut out = String::new();
    let mut in_placeholder = false;
    for c in line.chars() {
        if c == '\u{10EEEE}' {
            out.push(' ');
            in_placeholder = true;
        } else if !(in_placeholder && ('\u{300}'..='\u{36F}').contains(&c)) {
            out.push(c);
            in_placeholder = false;
        }
    }
    out
}

/// Settles, then compares with hc's own reading; output racing the read
/// gets a few more chances.
///
/// `terminal.read` is not the grid: it leaves out blank rows at the bottom
/// and fills the screenful from history instead. So it is read with
/// history, and the engine's screen must be how that text ends.
async fn agrees(viewer: &mut Viewer, runtime: &HerdrRuntime, id: TermId, what: &str) {
    let mut last = None;
    for _ in 0..10 {
        viewer.settle().await;
        let text = runtime.read(id, 100).await.unwrap();
        let read = trimmed(text.lines().map(placeholders_blank));
        let engine = viewer.lines();
        if !engine.is_empty() && read.ends_with(&engine) {
            return;
        }
        last = Some((engine, read));
    }
    let (engine, read) = last.expect("compared");
    panic!("{what}: the engine shows\n{engine:#?}\nwhich does not end hc's reading\n{read:#?}");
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

#[tokio::test(flavor = "multi_thread")]
async fn the_engine_shows_what_hc_reads() {
    let core = Isolated::start("vt");
    let runtime = HerdrRuntime::new(core.command.clone());
    // Styles, wide characters, a combining mark, scrolling, and a prompt
    // that waits: each line typed is echoed back.
    let argv = shell(
        "printf '\\033[1;31mred\\033[0m 中文 e\\314\\201 \\033[7minverse\\033[0m\\r\\n'; \
         i=0; while [ $i -lt 30 ]; do i=$((i+1)); printf 'line %s\\r\\n' $i; done; \
         while read l; do printf 'got %s\\r\\n' \"$l\"; done",
        "[Console]::OutputEncoding = [Text.Encoding]::UTF8; $e = [char]27; \
         [Console]::Out.Write(\"$e[1;31mred$e[0m 中文 e$([char]0x301) $e[7minverse$e[0m`r`n\"); \
         1..30 | % { [Console]::Out.Write(\"line $_`r`n\") }; \
         while ($true) { $l = [Console]::ReadLine(); [Console]::Out.Write(\"got $l`r`n\") }",
    );
    let info = runtime
        .run(RunSpec {
            argv,
            cwd: core.root().to_string_lossy().into_owned(),
            env: BTreeMap::new(),
            labels: BTreeMap::new(),
            cols: 40,
            rows: 10,
        })
        .await
        .unwrap();
    let id = info.id;
    let mut viewer = Viewer {
        attached: runtime.attach(id, 0).await.unwrap(),
        // Whatever size it starts at, hc announces the real one first.
        vt: GhosttyEngine::new(id, 1, 1, term_vt::Config::new(term_herdr::PROFILE)),
        fed: 0,
    };

    tokio::time::timeout(PATIENCE, async {
        agrees(&mut viewer, &runtime, id, "first paint").await;

        viewer.attached.input(b"typed\r".to_vec()).await.unwrap();
        agrees(&mut viewer, &runtime, id, "after input").await;
        assert!(viewer.lines().contains(&"got typed".to_owned()));

        viewer.attached.resize(24, 6).await.unwrap();
        agrees(&mut viewer, &runtime, id, "narrowed by this viewer").await;
        let snapshot = viewer.vt.snapshot();
        assert_eq!((snapshot.cols, snapshot.rows), (24, 6));

        // Another viewer typing at its own size takes the size over.
        let mut other = runtime.attach(id, 0).await.unwrap();
        other.resize(60, 14).await.unwrap();
        other.input(b"other\r".to_vec()).await.unwrap();
        agrees(&mut viewer, &runtime, id, "widened by another viewer").await;
        assert!(viewer.lines().contains(&"got other".to_owned()));
        let snapshot = viewer.vt.snapshot();
        assert_eq!((snapshot.cols, snapshot.rows), (60, 14));
    })
    .await
    .expect("hc answered in time");
    runtime.kill(id).await.unwrap();
}

/// A viewer that stops reading while megabytes go by: hc holds the stream
/// at the credit it was given, drops the backlog and repaints, and the
/// engine ends up exactly where hc's screen is.
#[tokio::test(flavor = "multi_thread")]
async fn a_viewer_that_falls_behind_catches_up() {
    let core = Isolated::start("lag");
    let runtime = HerdrRuntime::new(core.command.clone());
    let argv = shell(
        "read x; seq 1 1000000 | sed 's/$/\\r/'; printf 'DONE\\r\\n'; sleep 600",
        "$null = [Console]::ReadLine(); \
         [Console]::Out.Write(((1..1000000) -join \"`r`n\") + \"`r`nDONE`r`n\"); Start-Sleep 600",
    );
    let id = runtime
        .run(RunSpec {
            argv,
            cwd: core.root().to_string_lossy().into_owned(),
            env: BTreeMap::new(),
            labels: BTreeMap::new(),
            cols: 30,
            rows: 8,
        })
        .await
        .unwrap()
        .id;
    let mut viewer = Viewer {
        attached: runtime.attach(id, 0).await.unwrap(),
        // No history: this is about the repaint, and a Debug build of
        // Ghostty checks its whole page list for every row it adds.
        vt: GhosttyEngine::new(
            id,
            1,
            1,
            term_vt::Config {
                scrollback: 0,
                ..term_vt::Config::new(term_herdr::PROFILE)
            },
        ),
        fed: 0,
    };
    viewer.attached.input(b"go\r".to_vec()).await.unwrap();
    tokio::time::timeout(PATIENCE, async {
        // Not reading until the program is done.
        loop {
            let text = runtime.read(id, 0).await.unwrap();
            if text.lines().any(|l| l.trim_end() == "DONE") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        agrees(&mut viewer, &runtime, id, "after falling behind").await;
        assert!(viewer.lines().contains(&"DONE".to_owned()));
        // About 7 MB were printed; a repaint replaced most of them.
        assert!(viewer.fed < 5 << 20, "{} bytes: no repaint", viewer.fed);
    })
    .await
    .expect("hc answered in time");
    runtime.kill(id).await.unwrap();
}

/// Kitty images through hc: the output of a program carries them to the
/// engine as it is written. hc's repaint (here after another viewer's
/// resize) erases the screen: a direct placement on it goes, one drawn
/// by placeholder cells comes back with the cells hc repaints.
#[tokio::test(flavor = "multi_thread")]
async fn images_cross_hc_and_placeholders_survive_its_repaint() {
    let core = Isolated::start("img");
    let runtime = HerdrRuntime::new(core.command.clone());
    let argv = shell(
        "read x; \
         printf '\\033_Ga=T,i=1,f=24,s=1,v=1,c=2,r=1,q=2;gICA\\033\\\\direct\\r\\n'; \
         printf '\\033_Ga=T,U=1,i=2,f=24,s=1,v=1,c=2,r=1,q=2;gICA\\033\\\\'; \
         printf '\\033[38;5;2m\\364\\216\\273\\256\\314\\205\\314\\205\\364\\216\\273\\256\\033[0m\\r\\n'; \
         printf 'DONE\\r\\n'; sleep 600",
        "[Console]::OutputEncoding = [Text.Encoding]::UTF8; $e = [char]27; \
         $p = [char]::ConvertFromUtf32(0x10EEEE); $d = [string][char]0x305; \
         $null = [Console]::ReadLine(); \
         [Console]::Out.Write(\"${e}_Ga=T,i=1,f=24,s=1,v=1,c=2,r=1,q=2;gICA$e\\direct`r`n\"); \
         [Console]::Out.Write(\"${e}_Ga=T,U=1,i=2,f=24,s=1,v=1,c=2,r=1,q=2;gICA$e\\\"); \
         [Console]::Out.Write(\"$e[38;5;2m$p$d$d$p$e[0m`r`nDONE`r`n\"); Start-Sleep 600",
    );
    let id = runtime
        .run(RunSpec {
            argv,
            cwd: core.root().to_string_lossy().into_owned(),
            env: BTreeMap::new(),
            labels: BTreeMap::new(),
            cols: 30,
            rows: 8,
        })
        .await
        .unwrap()
        .id;
    let mut viewer = Viewer {
        attached: runtime.attach(id, 0).await.unwrap(),
        vt: GhosttyEngine::new(id, 1, 1, term_vt::Config::new(term_herdr::PROFILE)),
        fed: 0,
    };
    tokio::time::timeout(PATIENCE, async {
        viewer.settle().await;
        viewer.attached.input(b"go\r".to_vec()).await.unwrap();
        agrees(&mut viewer, &runtime, id, "images written").await;
        assert!(viewer.lines().contains(&"DONE".to_owned()));
        let layers: Vec<_> = viewer
            .vt
            .snapshot()
            .images
            .iter()
            .map(|i| (i.layer, i.clip.cols, i.clip.rows))
            .collect();
        assert_eq!(
            layers,
            [
                (core_schema::term::ImageLayer::BelowText, 2, 1),
                (core_schema::term::ImageLayer::AboveText, 2, 1),
            ]
        );

        let mut other = runtime.attach(id, 0).await.unwrap();
        other.resize(40, 10).await.unwrap();
        agrees(&mut viewer, &runtime, id, "repainted").await;
        let images = viewer.vt.snapshot().images;
        assert_eq!(images.len(), 1, "{images:?}");
        assert_eq!(images[0].layer, core_schema::term::ImageLayer::BelowText);
    })
    .await
    .expect("hc answered in time");
    runtime.kill(id).await.unwrap();
}

/// hc's reading of a screen `cols` wide, as rows: each line it joined
/// cut again at the width (its text here is one cell a character).
#[cfg(unix)]
fn rewrapped(read: &str, cols: usize) -> Vec<String> {
    let mut rows = Vec::new();
    for line in read.lines().map(placeholders_blank) {
        let chars: Vec<char> = line.trim_end().chars().collect();
        if chars.is_empty() {
            rows.push(String::new());
        }
        for row in chars.chunks(cols) {
            rows.push(row.iter().collect());
        }
    }
    trimmed(rows.into_iter())
}

/// Attached again and narrowed, an interactive bash shows its long prompt
/// partly twice: hc rewraps it onto two rows, then readline redraws it
/// from the row the cursor is on as if it were the first. hc's own screen
/// shows the same, so the desk shows it as it is (nothing deduplicated);
/// the engine always shows hc's rows, at the same size and narrowed.
///
/// Only rows: hc's repaint sends a wrapped row as a hard line break, so
/// after one the engine cannot tell rows hc wrapped from lines.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_shell_attached_again_shows_what_hc_shows() {
    let core = Isolated::start("again");
    let runtime = HerdrRuntime::new(core.command.clone());
    let mut env = BTreeMap::new();
    env.insert(
        "PS1".to_owned(),
        "PROMPT-long-enough-to-wrap-at-forty-columns/work> ".to_owned(),
    );
    let id = runtime
        .run(RunSpec {
            argv: ["bash", "--norc", "--noprofile", "-i"]
                .map(str::to_owned)
                .to_vec(),
            cwd: core.root().to_string_lossy().into_owned(),
            env,
            labels: BTreeMap::new(),
            cols: 80,
            rows: 24,
        })
        .await
        .unwrap()
        .id;
    let attach = |size: Option<(u16, u16)>| {
        let runtime = &runtime;
        async move {
            let mut viewer = Viewer {
                attached: runtime.attach(id, 100).await.unwrap(),
                vt: GhosttyEngine::new(id, 1, 1, term_vt::Config::new(term_herdr::PROFILE)),
                fed: 0,
            };
            viewer.settle().await;
            if let Some((cols, rows)) = size {
                viewer.attached.resize(cols, rows).await.unwrap();
                viewer.settle().await;
            }
            viewer
        }
    };
    tokio::time::timeout(PATIENCE, async {
        let mut first = attach(Some((80, 24))).await;
        first
            .attached
            .input(b"echo hi\rhalf typed".to_vec())
            .await
            .unwrap();
        first.settle().await;
        drop(first);
        for (what, size) in [("the same size", None), ("narrowed", Some((40, 20)))] {
            let mut viewer = attach(size).await;
            let mut last = None;
            for _ in 0..10 {
                let cols = usize::from(viewer.vt.snapshot().cols);
                let read = rewrapped(&runtime.read(id, 0).await.unwrap(), cols);
                let shown = viewer.lines();
                if read == shown {
                    last = None;
                    break;
                }
                last = Some((shown, read));
                viewer.settle().await;
            }
            assert!(
                last.is_none(),
                "{what}: the engine and hc differ: {last:#?}"
            );
            if size.is_some() {
                let shown = viewer.lines();
                let halves = shown
                    .iter()
                    .filter(|l| l.starts_with("PROMPT-long"))
                    .count();
                assert_eq!(halves, 3, "bash's redraw, as hc shows it: {shown:#?}");
            }
        }
    })
    .await
    .expect("hc answered in time");
    runtime.kill(id).await.unwrap();
}
