use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use core_ports::{PortError, PortResult, RunSpec, TermInfo, TerminalRuntime, VtEngine};
use core_schema::ids::{StyleId, TermId};
use core_schema::term::{
    Cell, CellWidth, ChangedRow, Color, Cursor, CursorShape, Row, Run, Style, StyleEntry, TermDiff,
    TermModes, TermSnapshot, Underline,
};
use futures::channel::oneshot;

use crate::duplex::{MemDuplex, duplex_pair};

#[derive(Debug)]
struct FakeTerm {
    info: TermInfo,
    size: (u16, u16),
    attachments: Vec<MemDuplex>,
    waiters: Vec<oneshot::Sender<i32>>,
}

/// Terminals whose output the test scripts with [`FakeTerminalRuntime::emit`].
#[derive(Clone, Debug, Default)]
pub struct FakeTerminalRuntime(Arc<Mutex<(u32, BTreeMap<TermId, FakeTerm>)>>);

impl FakeTerminalRuntime {
    /// Writes program output to every attachment.
    ///
    /// # Panics
    /// If the terminal does not exist or the lock is poisoned.
    pub fn emit(&self, id: TermId, bytes: &[u8]) {
        let mut state = self.0.lock().unwrap();
        let term = state.1.get_mut(&id).expect("unknown terminal");
        term.attachments
            .retain(|a| a.send_now(bytes.to_vec()).is_ok());
    }

    /// Input written by attached clients so far.
    ///
    /// # Panics
    /// If the terminal does not exist or the lock is poisoned.
    #[must_use]
    pub fn take_input(&self, id: TermId) -> Vec<Vec<u8>> {
        let mut state = self.0.lock().unwrap();
        let term = state.1.get_mut(&id).expect("unknown terminal");
        term.attachments
            .iter_mut()
            .flat_map(|a| std::iter::from_fn(|| a.try_recv()))
            .collect()
    }

    /// Ends the program with `code`.
    ///
    /// # Panics
    /// If the terminal does not exist or the lock is poisoned.
    pub fn exit(&self, id: TermId, code: i32) {
        let mut state = self.0.lock().unwrap();
        let term = state.1.get_mut(&id).expect("unknown terminal");
        term.info.running = false;
        term.info.exit_code = Some(code);
        term.attachments.clear();
        for waiter in term.waiters.drain(..) {
            let _ = waiter.send(code);
        }
    }

    /// The size last requested for the terminal.
    ///
    /// # Panics
    /// If the terminal does not exist or the lock is poisoned.
    #[must_use]
    pub fn size(&self, id: TermId) -> (u16, u16) {
        self.0.lock().unwrap().1[&id].size
    }

    fn with<T>(&self, id: TermId, f: impl FnOnce(&mut FakeTerm) -> T) -> PortResult<T> {
        self.0
            .lock()
            .unwrap()
            .1
            .get_mut(&id)
            .map(f)
            .ok_or(PortError::NotFound)
    }
}

impl TerminalRuntime for FakeTerminalRuntime {
    type Attachment = MemDuplex;

    async fn list(&self) -> PortResult<Vec<TermInfo>> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .1
            .values()
            .map(|t| t.info.clone())
            .collect())
    }

    async fn run(&self, spec: RunSpec) -> PortResult<TermInfo> {
        let mut state = self.0.lock().unwrap();
        state.0 += 1;
        let info = TermInfo {
            id: TermId(state.0),
            label: spec.label,
            cwd: spec.cwd,
            running: true,
            exit_code: None,
        };
        state.1.insert(
            info.id,
            FakeTerm {
                info: info.clone(),
                size: (spec.cols, spec.rows),
                attachments: Vec::new(),
                waiters: Vec::new(),
            },
        );
        Ok(info)
    }

    async fn get(&self, id: TermId) -> PortResult<TermInfo> {
        self.with(id, |t| t.info.clone())
    }

    async fn attach(&self, id: TermId) -> PortResult<MemDuplex> {
        self.with(id, |t| {
            if !t.info.running {
                return Err(PortError::Closed);
            }
            let (mine, theirs) = duplex_pair();
            t.attachments.push(theirs);
            Ok(mine)
        })?
    }

    async fn resize(&self, id: TermId, cols: u16, rows: u16) -> PortResult<()> {
        self.with(id, |t| t.size = (cols, rows))
    }

    async fn label(&self, id: TermId, label: String) -> PortResult<()> {
        self.with(id, |t| t.info.label = label)
    }

    async fn wait(&self, id: TermId) -> PortResult<i32> {
        let waiter = self.with(id, |t| {
            if let Some(code) = t.info.exit_code {
                return Err(code);
            }
            let (tx, rx) = oneshot::channel();
            t.waiters.push(tx);
            Ok(rx)
        })?;
        match waiter {
            Err(code) => Ok(code),
            Ok(rx) => rx.await.map_err(|_| PortError::Closed),
        }
    }

    async fn kill(&self, id: TermId) -> PortResult<()> {
        self.with(id, |_| ())?;
        self.exit(id, -9);
        Ok(())
    }

    async fn remove(&self, id: TermId) -> PortResult<()> {
        let mut state = self.0.lock().unwrap();
        match state.1.get(&id) {
            None => Err(PortError::NotFound),
            Some(t) if t.info.running => {
                Err(PortError::Refused("terminal is still running".to_owned()))
            }
            Some(_) => {
                state.1.remove(&id);
                Ok(())
            }
        }
    }
}

/// A text-only screen: printable characters, `\r`, `\n` and backspace; every
/// other control byte is ignored. Keeps 64 frames of history for diffs.
#[derive(Debug)]
pub struct FakeVtEngine {
    term_id: TermId,
    cols: u16,
    rows: u16,
    lines: Vec<Vec<char>>,
    cursor: (u16, u16),
    frame_no: u64,
    /// Rows changed by each frame, newest last.
    history: Vec<(u64, BTreeSet<u16>)>,
}

const HISTORY: usize = 64;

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
            history: Vec::new(),
        }
    }

    fn row(&self, index: u16) -> Row {
        let line = &self.lines[usize::from(index)];
        Row {
            runs: line
                .iter()
                .map(|c| Run {
                    cell: Cell {
                        grapheme: if *c == ' ' {
                            String::new()
                        } else {
                            c.to_string()
                        },
                        width: CellWidth::Narrow,
                        style: StyleId(0),
                    },
                    count: 1,
                })
                .collect(),
            wrapped: false,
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

    fn newline(&mut self, dirty: &mut BTreeSet<u16>) {
        if self.cursor.1 + 1 < self.rows {
            self.cursor.1 += 1;
        } else {
            self.lines.remove(0);
            self.lines.push(vec![' '; usize::from(self.cols)]);
            dirty.extend(0..self.rows);
        }
    }
}

impl VtEngine for FakeVtEngine {
    fn feed(&mut self, bytes: &[u8]) {
        let mut dirty = BTreeSet::new();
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
                    dirty.insert(self.cursor.1);
                    self.cursor.0 += 1;
                }
            }
        }
        self.cursor.0 = self.cursor.0.min(self.cols - 1);
        if !dirty.is_empty() {
            self.frame_no += 1;
            self.history.push((self.frame_no, dirty));
            if self.history.len() > HISTORY {
                self.history.remove(0);
            }
        }
    }

    fn resize(&mut self, cols: u16, rows: u16) {
        *self = Self::new(self.term_id, cols, rows);
    }

    fn take_replies(&mut self) -> Vec<u8> {
        Vec::new()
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
            modes: TermModes {
                bits: 0,
                kitty_keyboard: 0,
            },
            styles: Self::style_table(),
            lines: (0..self.rows).map(|r| self.row(r)).collect(),
            images: Vec::new(),
        }
    }

    fn diff_since(&mut self, base_frame: u64) -> Option<TermDiff> {
        if base_frame >= self.frame_no {
            return None;
        }
        // History must reach back to the frame right after the base.
        if self
            .history
            .first()
            .is_none_or(|(first, _)| *first > base_frame + 1)
        {
            return None;
        }
        let rows: BTreeSet<u16> = self
            .history
            .iter()
            .filter(|(f, _)| *f > base_frame)
            .flat_map(|(_, r)| r.iter().copied())
            .collect();
        Some(TermDiff {
            term_id: self.term_id,
            base_frame,
            frame_no: self.frame_no,
            cursor: self.cursor(),
            modes: TermModes {
                bits: 0,
                kitty_keyboard: 0,
            },
            styles: Vec::new(),
            changed: rows
                .into_iter()
                .map(|index| ChangedRow {
                    index,
                    row: self.row(index),
                })
                .collect(),
            images: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_ports::Duplex as _;
    use futures::executor::block_on;

    fn spec() -> RunSpec {
        RunSpec {
            command: "sh".to_owned(),
            args: Vec::new(),
            cwd: "/".to_owned(),
            env: Vec::new(),
            label: "shell".to_owned(),
            cols: 80,
            rows: 24,
        }
    }

    #[test]
    fn runtime_scripts_output_collects_input_and_reports_exit() {
        block_on(async {
            let runtime = FakeTerminalRuntime::default();
            let info = runtime.run(spec()).await.unwrap();
            let mut attached = runtime.attach(info.id).await.unwrap();
            runtime.emit(info.id, b"$ ");
            assert_eq!(attached.recv().await.unwrap(), Some(b"$ ".to_vec()));
            attached.send(b"ls\r".to_vec()).await.unwrap();
            assert_eq!(runtime.take_input(info.id), vec![b"ls\r".to_vec()]);
            assert!(runtime.remove(info.id).await.is_err(), "still running");
            runtime.exit(info.id, 3);
            assert_eq!(runtime.wait(info.id).await.unwrap(), 3);
            assert_eq!(attached.recv().await.unwrap(), None);
            runtime.remove(info.id).await.unwrap();
        });
    }

    #[test]
    fn vt_engine_diffs_reach_back_until_history_runs_out() {
        let mut vt = FakeVtEngine::new(TermId(1), 4, 2);
        vt.feed(b"ab");
        vt.feed(b"\r\ncd");
        assert_eq!(vt.frame_no(), 2);
        let diff = vt.diff_since(0).unwrap();
        assert_eq!(
            diff.changed.iter().map(|c| c.index).collect::<Vec<_>>(),
            [0, 1]
        );
        assert_eq!(vt.diff_since(1).unwrap().changed.len(), 1);
        assert!(vt.diff_since(2).is_none());
        for _ in 0..HISTORY {
            vt.feed(b"x\x08");
        }
        assert!(vt.diff_since(0).is_none(), "too old");
        assert_eq!(vt.snapshot().lines.len(), 2);
    }
}
