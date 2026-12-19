use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};

use core_ports::{
    AttachEnd, AttachEvent, PortError, PortResult, RunSpec, TermAttachment, TermEvent, TermEvents,
    TermExit, TermInfo, TermProfile, TermState, TermWait, TerminalRuntime, VtEngine,
};
use core_schema::ids::{StyleId, TermId};
use core_schema::term::{
    Cell, CellPx, CellWidth, ChangedRow, Color, Cursor, CursorShape, History, MAX_PAGE_ROWS, Row,
    RowId, RowsRefused, Run, Style, StyleEntry, TermDiff, TermFrame, TermModes, TermRows,
    TermSnapshot, Underline,
};
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use futures::channel::oneshot;
use futures::future::Shared;
use futures::{FutureExt as _, StreamExt as _};

#[derive(Debug)]
struct FakeTerm {
    info: TermInfo,
    attachments: Vec<UnboundedSender<AttachEvent>>,
    input: Vec<u8>,
    sent: Vec<String>,
    keys: Vec<String>,
    screen: String,
    waiters: Vec<oneshot::Sender<TermWait>>,
}

#[derive(Debug, Default)]
struct State {
    next_id: u32,
    terms: BTreeMap<TermId, FakeTerm>,
    subscribers: Vec<UnboundedSender<TermEvent>>,
    /// Attaches that wait until the test lets them go on.
    held: BTreeMap<TermId, Shared<oneshot::Receiver<()>>>,
    /// Input to these terminals, through attachments made up to the
    /// numbered one, waits for its sender.
    inputs_held: BTreeMap<TermId, (u64, Shared<oneshot::Receiver<()>>)>,
    /// Attachments made so far.
    attachments_made: u64,
    /// Input to these terminals stays in its attachment until flushed:
    /// an attachment dropped first loses it.
    buffered: std::collections::BTreeSet<TermId>,
    /// Attaches still to be refused.
    refusals: BTreeMap<TermId, usize>,
    /// Listings still to fail.
    list_failures: VecDeque<PortError>,
    /// What the next runs do, in order, before running as asked.
    run_faults: VecDeque<RunFault>,
    /// Every run asked for, in order.
    runs: Vec<RunSpec>,
}

impl FakeTerminalRuntime {
    /// Starts a terminal as `spec` says.
    fn started(&self, spec: RunSpec) -> TermInfo {
        let mut state = self.state();

        state.next_id += 1;
        let info = TermInfo {
            id: TermId(state.next_id),
            // Made in order, never at the same time.
            created_ms: 1_700_000_000_000 + u64::from(state.next_id),
            name: None,
            argv: spec.argv,
            cwd: spec.cwd,
            title: String::new(),
            labels: spec.labels,
            cols: spec.cols,
            rows: spec.rows,
            status: None,
            state: TermState::Live,
            pid: None,
            foreground: None,
        };
        state.terms.insert(
            info.id,
            FakeTerm {
                info: info.clone(),
                attachments: Vec::new(),
                input: Vec::new(),
                sent: Vec::new(),
                keys: Vec::new(),
                screen: String::new(),
                waiters: Vec::new(),
            },
        );
        state.changed(info.id);
        info
    }
}

/// What a run of the fake does instead of answering at once.
#[derive(Debug)]
pub enum RunFault {
    /// Refused with this error, nothing started.
    Fail(PortError),
    /// Started, but the answer is lost: [`PortError::Timeout`].
    LoseReply,
    /// Not answered until the test lets it go on.
    Hold(Shared<oneshot::Receiver<()>>),
}

impl State {
    fn term(&mut self, id: TermId) -> PortResult<&mut FakeTerm> {
        self.terms.get_mut(&id).ok_or(PortError::NotFound)
    }

    fn live(&mut self, id: TermId) -> PortResult<&mut FakeTerm> {
        let term = self.term(id)?;
        match term.info.state {
            TermState::Live => Ok(term),
            TermState::Finished(_) => Err(PortError::Refused(format!("{id:?} has finished"))),
        }
    }

    fn publish(&mut self, event: &TermEvent) {
        self.subscribers
            .retain(|s| s.unbounded_send(event.clone()).is_ok());
    }

    fn changed(&mut self, id: TermId) {
        if let Some(term) = self.terms.get(&id) {
            let event = TermEvent::Upsert(Box::new(term.info.clone()));
            self.publish(&event);
        }
    }
}

/// What the fake's terminals are like: as herdr's (`term_herdr::PROFILE`),
/// for which they stand in.
pub const PROFILE: TermProfile = TermProfile {
    cell_px: CellPx {
        width: 10,
        height: 20,
    },
    grapheme_clusters: true,
};

/// Terminals whose programs the test plays: [`FakeTerminalRuntime::emit`]
/// writes their output, [`FakeTerminalRuntime::exit`] ends them.
#[derive(Clone, Debug, Default)]
pub struct FakeTerminalRuntime(Arc<Mutex<State>>);

impl FakeTerminalRuntime {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().expect("fake runtime lock")
    }

    /// The next listing fails with `error`, after any failures already set.
    pub fn fail_list(&self, error: PortError) {
        self.state().list_failures.push_back(error);
    }

    /// The next run does as `fault` says.
    pub fn fault_run(&self, fault: RunFault) {
        self.state().run_faults.push_back(fault);
    }

    /// The next run waits until the returned sender is used or dropped.
    #[must_use]
    pub fn hold_run(&self) -> oneshot::Sender<()> {
        let (go, wait) = oneshot::channel();
        self.fault_run(RunFault::Hold(wait.shared()));
        go
    }

    /// Every run asked for so far.
    #[must_use]
    pub fn runs(&self) -> Vec<RunSpec> {
        self.state().runs.clone()
    }

    /// Ends every attachment to `id`, the terminal running on (as when
    /// the runtime's connection drops).
    ///
    /// # Panics
    /// If the terminal does not exist.
    pub fn detach(&self, id: TermId) {
        for a in self
            .state()
            .term(id)
            .expect("the terminal exists")
            .attachments
            .drain(..)
        {
            let _ = a.unbounded_send(AttachEvent::Ended(AttachEnd::Lost(
                "the connection ended".to_owned(),
            )));
        }
    }

    /// Holds every attach of `id` until what this returns is sent to or
    /// dropped.
    #[must_use]
    pub fn hold_attach(&self, id: TermId) -> oneshot::Sender<()> {
        let (go, held) = oneshot::channel();
        self.state().held.insert(id, held.shared());
        go
    }

    /// Holds every input to `id` until what this returns is sent to or
    /// dropped.
    #[must_use]
    pub fn hold_input(&self, id: TermId) -> oneshot::Sender<()> {
        self.hold_input_of(id, u64::MAX)
    }

    /// Holds input to `id` through the attachments made so far only:
    /// one made later types at once.
    #[must_use]
    pub fn hold_input_of_those_made(&self, id: TermId) -> oneshot::Sender<()> {
        let made = self.state().attachments_made;
        self.hold_input_of(id, made)
    }

    fn hold_input_of(&self, id: TermId, upto: u64) -> oneshot::Sender<()> {
        let (go, held) = oneshot::channel();
        self.state().inputs_held.insert(id, (upto, held.shared()));
        go
    }

    /// Keeps what is typed into `id` in its attachment until it is
    /// flushed, as a process's buffers do: an attachment dropped unflushed
    /// loses it.
    pub fn buffer_input(&self, id: TermId) {
        self.state().buffered.insert(id);
    }

    /// Refuses the next `times` attaches of `id`.
    pub fn refuse_attach(&self, id: TermId, times: usize) {
        self.state().refusals.insert(id, times);
    }

    /// Writes program output to every attachment.
    ///
    /// # Panics
    /// If the terminal does not exist.
    pub fn emit(&self, id: TermId, bytes: &[u8]) {
        let mut state = self.state();
        let term = state.terms.get_mut(&id).expect("unknown terminal");
        term.attachments.retain(|a| {
            a.unbounded_send(AttachEvent::Output(bytes.to_vec()))
                .is_ok()
        });
    }

    /// Sets what [`TerminalRuntime::read`] returns.
    ///
    /// # Panics
    /// If the terminal does not exist.
    pub fn set_screen(&self, id: TermId, text: &str) {
        let mut state = self.state();
        let term = state.terms.get_mut(&id).expect("unknown terminal");
        text.clone_into(&mut term.screen);
    }

    /// Bytes typed through attachments so far.
    ///
    /// # Panics
    /// If the terminal does not exist.
    #[must_use]
    pub fn take_input(&self, id: TermId) -> Vec<u8> {
        std::mem::take(
            &mut self
                .state()
                .terms
                .get_mut(&id)
                .expect("unknown terminal")
                .input,
        )
    }

    /// Texts sent and keys pressed so far.
    ///
    /// # Panics
    /// If the terminal does not exist.
    #[must_use]
    pub fn take_sent(&self, id: TermId) -> (Vec<String>, Vec<String>) {
        let mut state = self.state();
        let term = state.terms.get_mut(&id).expect("unknown terminal");
        (
            std::mem::take(&mut term.sent),
            std::mem::take(&mut term.keys),
        )
    }

    /// Ends the program.
    ///
    /// # Panics
    /// If the terminal does not exist.
    pub fn exit(&self, id: TermId, exit: TermExit) {
        let mut state = self.state();
        let term = state.terms.get_mut(&id).expect("unknown terminal");
        for a in term.attachments.drain(..) {
            let _ = a.unbounded_send(AttachEvent::Ended(AttachEnd::Exited(exit.clone())));
        }
        for waiter in term.waiters.drain(..) {
            let _ = waiter.send(TermWait::Exited(exit.clone()));
        }
        term.info.state = TermState::Finished(exit);
        term.info.pid = None;
        term.info.foreground = None;
        state.changed(id);
    }

    /// Sets what runs in the terminal's foreground, as hc reports it.
    ///
    /// # Panics
    /// If the terminal does not exist.
    pub fn set_foreground(&self, id: TermId, foreground: Option<core_ports::Foreground>) {
        let mut state = self.state();
        let term = state.terms.get_mut(&id).expect("unknown terminal");
        term.info.foreground = foreground;
        state.changed(id);
    }
}

/// A viewer of a [`FakeTerminalRuntime`] terminal.
#[derive(Debug)]
pub struct FakeAttachment {
    runtime: FakeTerminalRuntime,
    id: TermId,
    created_ms: u64,
    events: UnboundedReceiver<AttachEvent>,
    /// Typed and not yet flushed, when its terminal buffers input.
    pending: Vec<u8>,
    /// Which attachment of the runtime's it is, counting from 1.
    made: u64,
}

impl TermAttachment for FakeAttachment {
    fn created_ms(&self) -> u64 {
        self.created_ms
    }

    async fn next(&mut self) -> PortResult<Option<AttachEvent>> {
        Ok(self.events.next().await)
    }

    async fn input(&mut self, bytes: Vec<u8>) -> PortResult<()> {
        let held = self.runtime.state().inputs_held.get(&self.id).cloned();
        if let Some((upto, held)) = held
            && self.made <= upto
        {
            let _ = held.await;
        }
        let mut state = self.runtime.state();
        let buffered = state.buffered.contains(&self.id);
        let term = state.live(self.id)?;
        if buffered {
            self.pending.extend(bytes);
        } else {
            term.input.extend(bytes);
        }
        Ok(())
    }

    async fn flush(&mut self, _within: std::time::Duration) -> PortResult<()> {
        let mut state = self.runtime.state();
        let pending = std::mem::take(&mut self.pending);
        state.live(self.id)?.input.extend(pending);
        Ok(())
    }

    async fn resize(&mut self, cols: u16, rows: u16) -> PortResult<()> {
        let mut state = self.runtime.state();
        let term = state.live(self.id)?;
        term.info.cols = cols;
        term.info.rows = rows;
        term.attachments.retain(|a| {
            a.unbounded_send(AttachEvent::Resized { cols, rows })
                .is_ok()
        });
        state.changed(self.id);
        Ok(())
    }
}

/// Changes to [`FakeTerminalRuntime`] terminals.
#[derive(Debug)]
pub struct FakeTermEvents(UnboundedReceiver<TermEvent>);

impl TermEvents for FakeTermEvents {
    async fn next(&mut self) -> PortResult<Option<TermEvent>> {
        Ok(self.0.next().await)
    }
}

impl TerminalRuntime for FakeTerminalRuntime {
    type Attachment = FakeAttachment;
    type Events = FakeTermEvents;

    fn profile(&self) -> TermProfile {
        PROFILE
    }

    async fn list(&self) -> PortResult<Vec<TermInfo>> {
        let mut state = self.state();
        if let Some(error) = state.list_failures.pop_front() {
            return Err(error);
        }
        Ok(state.terms.values().map(|t| t.info.clone()).collect())
    }

    async fn run(&self, spec: RunSpec) -> PortResult<TermInfo> {
        if spec.cols == 0 || spec.rows == 0 {
            return Err(PortError::Refused("empty size".to_owned()));
        }
        let fault = {
            let mut state = self.state();
            state.runs.push(spec.clone());
            state.run_faults.pop_front()
        };
        let lose = match fault {
            None => false,
            Some(RunFault::Fail(e)) => return Err(e),
            Some(RunFault::LoseReply) => true,
            Some(RunFault::Hold(wait)) => {
                let _ = wait.await;
                false
            }
        };
        let info = self.started(spec);
        if lose {
            return Err(PortError::Timeout);
        }
        Ok(info)
    }

    async fn get(&self, id: TermId) -> PortResult<TermInfo> {
        Ok(self.state().term(id)?.info.clone())
    }

    /// The fake keeps no history: `history` brings nothing.
    async fn attach(&self, id: TermId, _history: u32) -> PortResult<FakeAttachment> {
        let held = {
            let mut state = self.state();
            if let Some(left) = state.refusals.get_mut(&id).filter(|n| **n > 0) {
                *left -= 1;
                return Err(PortError::Refused("attach refused".to_owned()));
            }
            state.held.get(&id).cloned()
        };
        if let Some(held) = held {
            let _ = held.await;
        }
        let mut state = self.state();
        let term = state.live(id)?;
        let (tx, rx) = unbounded();
        tx.unbounded_send(AttachEvent::Resized {
            cols: term.info.cols,
            rows: term.info.rows,
        })
        .expect("receiver alive");
        term.attachments.push(tx);
        let created_ms = term.info.created_ms;
        state.attachments_made += 1;
        let made = state.attachments_made;
        Ok(FakeAttachment {
            runtime: self.clone(),
            id,
            created_ms,
            events: rx,
            pending: Vec::new(),
            made,
        })
    }

    async fn events(&self) -> PortResult<FakeTermEvents> {
        let mut state = self.state();
        let (tx, rx) = unbounded();
        let all = state.terms.values().map(|t| t.info.clone()).collect();
        tx.unbounded_send(TermEvent::Reset(all))
            .expect("receiver alive");
        state.subscribers.push(tx);
        Ok(FakeTermEvents(rx))
    }

    async fn send(&self, id: TermId, text: String) -> PortResult<()> {
        self.state().live(id)?.sent.push(text);
        Ok(())
    }

    async fn keys(&self, id: TermId, keys: Vec<String>) -> PortResult<()> {
        self.state().live(id)?.keys.extend(keys);
        Ok(())
    }

    async fn read(&self, id: TermId, _history: u32) -> PortResult<String> {
        Ok(self.state().term(id)?.screen.clone())
    }

    async fn label(&self, id: TermId, labels: BTreeMap<String, String>) -> PortResult<()> {
        let mut state = self.state();
        let term = state.term(id)?;
        for (key, value) in labels {
            if value.is_empty() {
                term.info.labels.remove(&key);
            } else {
                term.info.labels.insert(key, value);
            }
        }
        state.changed(id);
        Ok(())
    }

    async fn wait(&self, id: TermId) -> PortResult<TermWait> {
        let waiter = {
            let mut state = self.state();
            let term = state.term(id)?;
            if let TermState::Finished(exit) = &term.info.state {
                return Ok(TermWait::Exited(exit.clone()));
            }
            let (tx, rx) = oneshot::channel();
            term.waiters.push(tx);
            rx
        };
        waiter.await.map_err(|_| PortError::Closed)
    }

    async fn kill(&self, id: TermId) -> PortResult<()> {
        self.state().live(id)?;
        self.exit(
            id,
            TermExit {
                code: None,
                signal: Some(1),
                reason: "killed".to_owned(),
            },
        );
        Ok(())
    }

    async fn remove(&self, id: TermId) -> PortResult<()> {
        let mut state = self.state();
        if matches!(state.term(id)?.info.state, TermState::Live) {
            return Err(PortError::Refused(format!("{id:?} is still running")));
        }
        state.terms.remove(&id);
        state.publish(&TermEvent::Removed(id));
        Ok(())
    }
}

/// A text-only screen: printable characters, `\r`, `\n` and backspace; every
/// other control byte is ignored. Remembers the frame each row last changed
/// in, so diffs reach back to the last resize. Lines scrolled off the top
/// are its history, all of them; a resize starts it again, in the next
/// generation. A repaint is output.
#[derive(Debug)]
pub struct FakeVtEngine {
    term_id: TermId,
    cols: u16,
    rows: u16,
    lines: Vec<Vec<char>>,
    cursor: (u16, u16),
    frame_no: u64,
    changed_at: Vec<u64>,
    /// Frames before this one cannot be diffed against.
    resized_at: u64,
    /// Every line scrolled off the top, oldest first.
    history: Vec<Vec<char>>,
    generation: u64,
    watched: bool,
}

impl FakeVtEngine {
    #[must_use]
    pub fn new(term_id: TermId, cols: u16, rows: u16) -> Self {
        Self {
            term_id,
            cols,
            rows,
            lines: vec![vec![' '; usize::from(cols)]; usize::from(rows)],
            cursor: (0, 0),
            frame_no: 0,
            changed_at: vec![0; usize::from(rows)],
            resized_at: 0,
            history: Vec::new(),
            generation: 0,
            watched: true,
        }
    }

    fn row(&self, index: u16) -> Row {
        Self::line(&self.lines[usize::from(index)])
    }

    fn history_now(&self) -> History {
        History {
            generation: self.generation,
            first: RowId(0),
            top: RowId(self.history.len() as u64),
            image_rev: 0,
        }
    }

    fn line(chars: &[char]) -> Row {
        let mut runs: Vec<Run> = Vec::new();
        for c in chars {
            let cell = Cell {
                grapheme: if *c == ' ' {
                    String::new()
                } else {
                    c.to_string()
                },
                width: CellWidth::Narrow,
                style: StyleId(0),
            };
            match runs.last_mut() {
                Some(run) if run.cell == cell => run.count += 1,
                _ => runs.push(Run { cell, count: 1 }),
            }
        }
        Row {
            runs,
            wrapped: false,
            links: Vec::new(),
        }
    }

    fn cursor(&self) -> Cursor {
        Cursor {
            col: self.cursor.0,
            row: self.cursor.1,
            visible: true,
            blinking: false,
            shape: CursorShape::Block,
        }
    }

    const MODES: TermModes = TermModes {
        bits: 0,
        kitty_keyboard: 0,
    };

    fn style_table() -> Vec<StyleEntry> {
        vec![StyleEntry {
            id: StyleId(0),
            style: Style {
                fg: Color::Default,
                bg: Color::Default,
                underline_color: Color::Default,
                underline: Underline::None,
                attrs: 0,
            },
        }]
    }

    fn newline(&mut self, dirty: &mut Vec<u16>) {
        if self.cursor.1 + 1 < self.rows {
            self.cursor.1 += 1;
        } else {
            self.history.push(self.lines.remove(0));
            self.lines.push(vec![' '; usize::from(self.cols)]);
            dirty.extend(0..self.rows);
        }
    }
}

impl VtEngine for FakeVtEngine {
    fn feed(&mut self, bytes: &[u8]) {
        let before = self.cursor;
        let mut dirty = Vec::new();
        for c in String::from_utf8_lossy(bytes).chars() {
            match c {
                '\r' => self.cursor.0 = 0,
                '\n' => self.newline(&mut dirty),
                '\u{8}' => self.cursor.0 = self.cursor.0.saturating_sub(1),
                c if c.is_control() => {}
                c => {
                    if self.cursor.0 == self.cols {
                        self.cursor.0 = 0;
                        self.newline(&mut dirty);
                    }
                    self.lines[usize::from(self.cursor.1)][usize::from(self.cursor.0)] = c;
                    dirty.push(self.cursor.1);
                    self.cursor.0 += 1;
                }
            }
        }
        self.cursor.0 = self.cursor.0.min(self.cols - 1);
        if self.watched && (!dirty.is_empty() || self.cursor != before) {
            self.frame_no += 1;
            for row in dirty {
                self.changed_at[usize::from(row)] = self.frame_no;
            }
        }
    }

    fn repaint(&mut self, bytes: &[u8]) {
        self.feed(bytes);
    }

    fn resize(&mut self, cols: u16, rows: u16) {
        let frame_no = self.frame_no + 1;
        let (generation, watched) = (self.generation + 1, self.watched);
        *self = Self::new(self.term_id, cols, rows);
        self.frame_no = frame_no;
        self.resized_at = frame_no;
        self.changed_at.fill(frame_no);
        self.generation = generation;
        self.watched = watched;
    }

    fn watch(&mut self, watched: bool) {
        if watched && !self.watched {
            self.frame_no += 1;
            self.resized_at = self.frame_no;
            self.changed_at.fill(self.frame_no);
        }
        self.watched = watched;
    }

    fn frame_no(&self) -> u64 {
        self.frame_no
    }

    fn snapshot(&mut self) -> TermSnapshot {
        TermSnapshot {
            term_id: self.term_id,
            frame_no: self.frame_no,
            cols: self.cols,
            rows: self.rows,
            cursor: self.cursor(),
            modes: Self::MODES,
            history: self.history_now(),
            styles: Self::style_table(),
            lines: (0..self.rows).map(|r| self.row(r)).collect(),
            cell_px: CellPx {
                width: 10,
                height: 20,
            },
            images: Vec::new(),
        }
    }

    fn frame_since(&mut self, sent: u64) -> Option<TermFrame> {
        if sent == self.frame_no {
            return None;
        }
        if sent < self.resized_at || sent > self.frame_no {
            return Some(TermFrame::Snapshot(self.snapshot()));
        }
        Some(TermFrame::Diff(TermDiff {
            term_id: self.term_id,
            base_frame: sent,
            frame_no: self.frame_no,
            cursor: self.cursor(),
            modes: Self::MODES,
            history: self.history_now(),
            styles: Vec::new(),
            changed: (0..self.rows)
                .filter(|r| self.changed_at[usize::from(*r)] > sent)
                .map(|index| ChangedRow {
                    index,
                    row: self.row(index),
                })
                .collect(),
            images: None,
        }))
    }

    fn image(&mut self, _key: core_schema::ids::ImageKey) -> Option<core_ports::TermPixels> {
        None
    }

    fn captured(&mut self) -> Vec<(core_schema::ids::ImageKey, core_ports::TermPixels)> {
        Vec::new()
    }

    fn rows(&mut self, generation: u64, from: RowId, count: u16) -> Result<TermRows, RowsRefused> {
        let history = self.history_now();
        if generation != history.generation {
            return Err(RowsRefused::Stale(history));
        }
        if from >= history.top {
            return Err(RowsRefused::Outside(history));
        }
        let start = usize::try_from(from.0).expect("small");
        let end = (start + usize::from(count.clamp(1, MAX_PAGE_ROWS))).min(self.history.len());
        Ok(TermRows {
            generation,
            from,
            rows: self.history[start..end]
                .iter()
                .map(|l| Self::line(l))
                .collect(),
            styles: Self::style_table(),
            images: Vec::new(),
            image_rev: 0,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract;
    use futures::executor::block_on;

    #[test]
    fn fake_runtime_meets_the_contract() {
        block_on(contract::terminal_runtime(
            &FakeTerminalRuntime::default(),
            &["sleep".to_owned(), "600".to_owned()],
            "/",
        ));
    }

    #[test]
    fn fake_engine_meets_the_contract() {
        contract::vt_engine(|cols, rows| FakeVtEngine::new(TermId(1), cols, rows));
    }

    #[test]
    fn runtime_scripts_output_and_collects_input() {
        block_on(async {
            let runtime = FakeTerminalRuntime::default();
            let info = runtime
                .run(RunSpec {
                    argv: Vec::new(),
                    cwd: "/".to_owned(),
                    env: BTreeMap::new(),
                    labels: BTreeMap::new(),
                    cols: 80,
                    rows: 24,
                })
                .await
                .unwrap();
            let mut attached = runtime.attach(info.id, 0).await.unwrap();
            assert_eq!(
                attached.next().await.unwrap(),
                Some(AttachEvent::Resized { cols: 80, rows: 24 })
            );
            runtime.emit(info.id, b"$ ");
            assert_eq!(
                attached.next().await.unwrap(),
                Some(AttachEvent::Output(b"$ ".to_vec()))
            );
            attached.input(b"ls\r".to_vec()).await.unwrap();
            assert_eq!(runtime.take_input(info.id), b"ls\r");
            runtime.send(info.id, "hello".to_owned()).await.unwrap();
            runtime
                .keys(info.id, vec!["enter".to_owned()])
                .await
                .unwrap();
            assert_eq!(
                runtime.take_sent(info.id),
                (vec!["hello".to_owned()], vec!["enter".to_owned()])
            );
            runtime.set_screen(info.id, "$ ls");
            assert_eq!(runtime.read(info.id, 0).await.unwrap(), "$ ls");
        });
    }
}
