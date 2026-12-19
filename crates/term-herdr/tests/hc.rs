//! term-herdr against a real hc core, each test on a private one.

mod common;

use std::collections::BTreeMap;
use std::time::Duration;

use common::isolated::Isolated;
use core_ports::{
    AttachEnd, AttachEvent, PortError, RunSpec, TermAttachment as _, TermEvent, TermEvents as _,
    TermInfo, TerminalRuntime as _,
};
use term_herdr::HerdrRuntime;

const PATIENCE: Duration = Duration::from_secs(60);

/// `script` in the platform's shell.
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

fn spec(argv: Vec<String>, core: &Isolated) -> RunSpec {
    RunSpec {
        argv,
        cwd: core.root().to_string_lossy().into_owned(),
        env: BTreeMap::new(),
        labels: BTreeMap::new(),
        cols: 80,
        rows: 24,
    }
}

async fn patiently<T>(what: &str, f: impl Future<Output = T>) -> T {
    tokio::time::timeout(PATIENCE, f)
        .await
        .unwrap_or_else(|_| panic!("timed out: {what}"))
}

#[tokio::test(flavor = "multi_thread")]
async fn herdr_meets_the_runtime_contract() {
    let core = Isolated::start("contract");
    let runtime = HerdrRuntime::new(core.command.clone());
    let long_running = shell("sleep 600", "Start-Sleep 600");
    let cwd = core.root().to_string_lossy().into_owned();
    patiently(
        "contract",
        testkit::contract::terminal_runtime(&runtime, &long_running, &cwd),
    )
    .await;
}

/// More output than the first window of credit gets through: every frame
/// is credited as it is read.
#[tokio::test(flavor = "multi_thread")]
async fn output_flows_past_the_first_window() {
    const BYTES: usize = 3_000_000;
    let core = Isolated::start("credit");
    let runtime = HerdrRuntime::new(core.command.clone());
    let argv = shell(
        &format!("read x; head -c {BYTES} /dev/zero | tr '\\0' x; printf 'DONE'; sleep 600"),
        &format!(
            "$null = [Console]::ReadLine(); [Console]::Out.Write('x' * {BYTES}); \
             [Console]::Out.Write('DONE'); Start-Sleep 600"
        ),
    );
    let id = runtime.run(spec(argv, &core)).await.unwrap().id;
    let mut attached = runtime.attach(id, 0).await.unwrap();
    attached.input(b"go\r".to_vec()).await.unwrap();
    let mut seen = 0;
    let mut tail = Vec::new();
    patiently("all output", async {
        loop {
            match attached.next().await.unwrap() {
                Some(AttachEvent::Output(bytes) | AttachEvent::Repaint(bytes)) => {
                    seen += bytes.len();
                    tail.extend_from_slice(&bytes);
                    if tail.windows(4).any(|w| w == b"DONE") {
                        break;
                    }
                    let keep = tail.len().saturating_sub(3);
                    tail.drain(..keep);
                }
                Some(AttachEvent::Resized { .. }) => {}
                Some(AttachEvent::Ended(end)) => panic!("the stream ended early: {end:?}"),
                None => panic!("the stream ended early"),
            }
        }
    })
    .await;
    assert!(seen > BYTES, "{seen} bytes for {BYTES} printed");
    runtime.kill(id).await.unwrap();
}

/// What hc reports piecemeal arrives as whole records.
#[tokio::test(flavor = "multi_thread")]
async fn events_carry_whole_records() {
    let core = Isolated::start("events");
    let runtime = HerdrRuntime::new(core.command.clone());
    let mut events = runtime.events().await.unwrap();
    assert!(matches!(
        events.next().await.unwrap(),
        Some(TermEvent::Reset(_))
    ));
    let argv = shell(
        "read x; printf '\\033]0;named\\007'; sleep 600",
        "$null = [Console]::ReadLine(); \
         [Console]::Out.Write([char]27 + ']0;named' + [char]7); Start-Sleep 600",
    );
    let mut run = spec(argv, &core);
    run.labels.insert("k".to_owned(), "v".to_owned());
    let id = runtime.run(run).await.unwrap().id;
    let mut attached = runtime.attach(id, 0).await.unwrap();
    attached.input(b"go\r".to_vec()).await.unwrap();
    let wanted = |info: &TermInfo| info.id == id && info.title == "named";
    let titled = patiently("title", async {
        loop {
            if let Some(TermEvent::Upsert(info)) = events.next().await.unwrap()
                && wanted(&info)
            {
                return info;
            }
        }
    })
    .await;
    assert_eq!(titled.labels["k"], "v", "the rest of the record is kept");

    attached.resize(100, 30).await.unwrap();
    patiently("size", async {
        loop {
            if let Some(TermEvent::Upsert(info)) = events.next().await.unwrap()
                && info.id == id
                && (info.cols, info.rows) == (100, 30)
            {
                assert_eq!(info.title, "named");
                return;
            }
        }
    })
    .await;
    runtime.kill(id).await.unwrap();
}

/// What runs in a shell's foreground is told as it changes: the program
/// typed, then the shell again.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn the_foreground_program_follows_what_the_shell_runs() {
    let core = Isolated::start("foreground");
    let runtime = HerdrRuntime::new(core.command.clone());
    let mut events = runtime.events().await.unwrap();
    let info = runtime
        .run(spec(["sh".to_owned()].to_vec(), &core))
        .await
        .unwrap();
    assert!(info.pid.is_some(), "{info:?}");
    let id = info.id;
    let mut attached = runtime.attach(id, 0).await.unwrap();
    attached.input(b"sleep 600\r".to_vec()).await.unwrap();
    let sleeping = foreground_named(&mut events, id, "sleep").await;
    assert_eq!(sleeping.argv, ["sleep", "600"]);
    assert_eq!(sleeping.cwd, core.root().to_string_lossy());
    // The listing says the same.
    let listed = runtime.get(id).await.unwrap().foreground.unwrap();
    assert_eq!(listed.name, "sleep");
    attached.input(b"\x03".to_vec()).await.unwrap();
    foreground_named(&mut events, id, "sh").await;
    // A program whose directory cannot be read (as a sandboxed agent makes
    // itself): hc gives up on it, the process group still says who it is.
    let hidden = b"python3 -c 'import ctypes, time; ctypes.CDLL(None).prctl(4, 0, 0, 0, 0); time.sleep(600)'\r";
    attached.input(hidden.to_vec()).await.unwrap();
    let python = foreground_named(&mut events, id, "python3").await;
    assert_eq!(python.argv[0], "python3");
    attached.input(b"\x03".to_vec()).await.unwrap();
    foreground_named(&mut events, id, "sh").await;
    // A pipeline whose first program, the group's leader, is done at once.
    attached
        .input(b"true | sleep 600\r".to_vec())
        .await
        .unwrap();
    let rest = foreground_named(&mut events, id, "sleep").await;
    assert_eq!(rest.argv, ["sleep", "600"]);
    runtime.kill(id).await.unwrap();
}

/// The foreground of `id` once a program called `name` runs there.
#[cfg(unix)]
async fn foreground_named(
    events: &mut term_herdr::HerdrEvents,
    id: core_schema::ids::TermId,
    name: &str,
) -> core_ports::Foreground {
    patiently(name, async {
        loop {
            if let Some(TermEvent::Upsert(info)) = events.next().await.unwrap()
                && info.id == id
                && let Some(foreground) = info.foreground.filter(|f| f.name == name)
            {
                return foreground;
            }
        }
    })
    .await
}

/// A connection that ends (here: the core stopped) is replaced on the next
/// call, which starts the core again.
#[tokio::test(flavor = "multi_thread")]
async fn a_lost_connection_is_replaced() {
    let core = Isolated::start("reconnect");
    let runtime = HerdrRuntime::new(core.command.clone());
    let argv = shell("sleep 600", "Start-Sleep 600");
    let id = runtime.run(spec(argv, &core)).await.unwrap().id;
    let mut attached = runtime.attach(id, 0).await.unwrap();
    let mut events = runtime.events().await.unwrap();
    runtime.stop_server().await.unwrap();
    patiently("attachment ends", async {
        while attached.next().await.unwrap().is_some() {}
    })
    .await;
    patiently("events end", async {
        while events.next().await.unwrap().is_some() {}
    })
    .await;
    assert_eq!(attached.input(b"x".to_vec()).await, Err(PortError::Closed));
    // The stopped core finished its program; a new one remembers it.
    let after = patiently("reconnect", runtime.get(id)).await.unwrap();
    assert!(matches!(after.state, core_ports::TermState::Finished(_)));
}

/// hc writes terminal numbers past 19 with letters (`t1b` is 20): every
/// one is found again under the number it was given.
#[tokio::test(flavor = "multi_thread")]
async fn terminals_past_nineteen_keep_their_numbers() {
    let core = Isolated::start("many");
    let runtime = HerdrRuntime::new(core.command.clone());
    let mut ids = Vec::new();
    for _ in 0..22 {
        let argv = shell("exit 0", "exit 0");
        ids.push(runtime.run(spec(argv, &core)).await.unwrap().id);
    }
    let numbers: Vec<u32> = ids.iter().map(|id| id.0).collect();
    assert_eq!(numbers, (1..=22).collect::<Vec<_>>());
    for id in ids {
        assert_eq!(runtime.get(id).await.unwrap().id, id);
    }
    let listed = runtime.list().await.unwrap();
    assert_eq!(listed.len(), 22);
    assert_eq!(
        runtime.get(core_schema::ids::TermId(0)).await.err(),
        Some(PortError::NotFound)
    );
}

/// The next event that is output or a repaint, with which it was.
async fn next_bytes(attached: &mut term_herdr::HerdrAttachment) -> (bool, Vec<u8>) {
    loop {
        match attached.next().await.unwrap() {
            Some(AttachEvent::Repaint(bytes)) => return (true, bytes),
            Some(AttachEvent::Output(bytes)) => return (false, bytes),
            Some(AttachEvent::Resized { .. }) => {}
            Some(AttachEvent::Ended(end)) => panic!("the stream ended: {end:?}"),
            None => panic!("the stream ended"),
        }
    }
}

/// hc draws a viewer's screen again on attaching (bringing the history
/// asked for) and after a resize; those come as repaints, the program's
/// own output as output.
#[tokio::test(flavor = "multi_thread")]
async fn repaints_are_told_from_output() {
    let core = Isolated::start("repaint");
    let runtime = HerdrRuntime::new(core.command.clone());
    let argv = shell(
        "i=1; while [ $i -le 40 ]; do echo line $i; i=$((i+1)); done; read x; echo after; sleep 600",
        "1..40 | % { \"line $_\" }; $null = [Console]::ReadLine(); 'after'; Start-Sleep 600",
    );
    let id = runtime.run(spec(argv, &core)).await.unwrap().id;
    patiently("the lines", async {
        while !runtime.read(id, 0).await.unwrap().contains("line 40") {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    let mut attached = runtime.attach(id, 100).await.unwrap();
    let (repaint, bytes) = patiently("the first paint", next_bytes(&mut attached)).await;
    let text = String::from_utf8_lossy(&bytes);
    assert!(repaint, "the first paint came as output");
    // The history asked for came with it: line 1 has long left the screen.
    assert!(text.contains("line 1\r"), "{text:?}");

    attached.resize(70, 20).await.unwrap();
    let (repaint, _) = patiently("the paint after resizing", next_bytes(&mut attached)).await;
    assert!(repaint, "the paint after resizing came as output");

    attached.input(b"go\r".to_vec()).await.unwrap();
    let mut said = String::new();
    patiently("the program's output", async {
        while !said.contains("after") {
            let (repaint, bytes) = next_bytes(&mut attached).await;
            assert!(!repaint, "output came as a repaint");
            said.push_str(&String::from_utf8_lossy(&bytes));
        }
    })
    .await;
    runtime.kill(id).await.unwrap();
}

/// Two takeovers asked for before either is announced: the terminal ends at
/// the last and stays there.
#[tokio::test(flavor = "multi_thread")]
async fn quick_takeovers_settle_on_the_last() {
    let core = Isolated::start("takeovers");
    let runtime = HerdrRuntime::new(core.command.clone());
    let id = runtime
        .run(spec(shell("sleep 600", "Start-Sleep 600"), &core))
        .await
        .unwrap()
        .id;
    let mut attached = runtime.attach(id, 0).await.unwrap();
    assert!(matches!(
        patiently("the first size", attached.next()).await.unwrap(),
        Some(AttachEvent::Resized { cols: 80, .. })
    ));
    // Both asked for, the announcements left unread.
    for cols in [90, 100] {
        attached.resize(cols, 24).await.unwrap();
        patiently("the takeover", async {
            while runtime.get(id).await.unwrap().cols != cols {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
    }
    let mut announced = vec![];
    while let Ok(event) = tokio::time::timeout(Duration::from_millis(500), attached.next()).await {
        match event.unwrap() {
            Some(AttachEvent::Resized { cols, .. }) => announced.push(cols),
            Some(_) => {}
            None => break,
        }
        assert!(announced.len() <= 2, "announced {announced:?}");
    }
    assert_eq!(announced, [90, 100]);
    assert_eq!(runtime.get(id).await.unwrap().cols, 100);
    drop(attached);
    runtime.kill(id).await.unwrap();
}

/// A terminal whose program exits ends its viewers' streams after the
/// last of its output, saying how it exited; then there is nothing.
#[tokio::test(flavor = "multi_thread")]
async fn an_exit_ends_the_stream_after_the_last_output() {
    let core = Isolated::start("exit");
    let runtime = HerdrRuntime::new(core.command.clone());
    let argv = shell(
        "read x; printf 'LAST'; exit 13",
        "$null = [Console]::ReadLine(); [Console]::Out.Write('LAST'); exit 13",
    );
    let id = runtime.run(spec(argv, &core)).await.unwrap().id;
    let mut attached = runtime.attach(id, 0).await.unwrap();
    assert_eq!(
        attached.created_ms(),
        runtime.get(id).await.unwrap().created_ms
    );
    attached.input(b"go\r".to_vec()).await.unwrap();
    let mut tail = Vec::new();
    let end = patiently("the end", async {
        loop {
            match attached.next().await.unwrap() {
                Some(AttachEvent::Output(bytes) | AttachEvent::Repaint(bytes)) => {
                    tail.extend_from_slice(&bytes);
                }
                Some(AttachEvent::Resized { .. }) => {}
                Some(AttachEvent::Ended(end)) => return end,
                None => panic!("ended without saying how"),
            }
        }
    })
    .await;
    assert!(tail.windows(4).any(|w| w == b"LAST"));
    assert!(
        matches!(&end, AttachEnd::Exited(exit) if exit.code == Some(13)),
        "{end:?}"
    );
    assert_eq!(attached.next().await.unwrap(), None);
}

/// What was typed and flushed reaches the program though this process's
/// connection to hc goes straight after: hc has it.
#[tokio::test(flavor = "multi_thread")]
async fn what_is_flushed_outlives_the_connection() {
    let core = Isolated::start("flush");
    let runtime = HerdrRuntime::new(core.command.clone());
    let argv = shell(
        "while read l; do [ \"$l\" = END ] && break; done; printf DONE > done.txt",
        "while ([Console]::ReadLine() -ne 'END') {}; [IO.File]::WriteAllText('done.txt', 'DONE')",
    );
    let id = runtime.run(spec(argv, &core)).await.unwrap().id;
    let mut attached = runtime.attach(id, 0).await.unwrap();
    let mut typed: Vec<u8> = (0..3000)
        .flat_map(|n| format!("line {n:04}\r").into_bytes())
        .collect();
    typed.extend_from_slice(b"END\r");
    attached.input(typed).await.unwrap();
    attached.flush(PATIENCE).await.unwrap();
    // Gone at once: the connection, and the hc that carried it.
    drop(attached);
    drop(runtime);
    let done = core.root().join("done.txt");
    patiently("the program to read it all", async {
        while std::fs::read(&done).ok().as_deref() != Some(b"DONE".as_slice()) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
}
