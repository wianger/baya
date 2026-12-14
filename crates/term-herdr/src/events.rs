//! `events.subscribe` as [`TermEvent`]s: hc's fact changes applied to a
//! local copy of every terminal, each change reported as the whole record.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use core_ports::{PortError, PortResult, TermEvent, TermEvents, TermInfo, TermState};
use core_schema::ids::TermId;
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::mpsc;

use crate::connection::Connection;
use crate::frame::{Frame, kind};
use crate::wire::{self, Ending, Status};

/// Notifications arrive as JSON lines, each ending in a newline, split
/// across frames as credit allows; a longer line is not hc talking.
const MAX_LINE: usize = 16 << 20;

#[derive(Debug)]
pub struct HerdrEvents {
    conn: Arc<Connection>,
    channel: u32,
    frames: mpsc::UnboundedReceiver<Frame>,
    known: BTreeMap<TermId, TermInfo>,
    /// Events at or below this were already applied (or replaced by a
    /// snapshot).
    seq: u64,
    line: Vec<u8>,
    ready: VecDeque<TermEvent>,
    ended: bool,
}

#[derive(Deserialize)]
struct Notification {
    method: String,
    #[serde(default)]
    params: Value,
}

#[derive(Deserialize)]
struct Snapshot {
    seq: u64,
    terminals: Value,
}

#[derive(Deserialize)]
struct Event {
    seq: u64,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    terminal: Option<String>,
    #[serde(default)]
    data: Value,
}

impl HerdrEvents {
    pub(crate) fn new(
        conn: Arc<Connection>,
        channel: u32,
        frames: mpsc::UnboundedReceiver<Frame>,
        snapshot: Value,
    ) -> PortResult<Self> {
        let mut events = Self {
            conn,
            channel,
            frames,
            known: BTreeMap::new(),
            seq: 0,
            line: Vec::new(),
            ready: VecDeque::new(),
            ended: false,
        };
        events.reset(wire::parse("subscription", snapshot)?)?;
        Ok(events)
    }

    fn reset(&mut self, snapshot: Snapshot) -> PortResult<()> {
        self.seq = snapshot.seq;
        self.known = wire::locals(snapshot.terminals)?
            .into_iter()
            .map(|t| (t.id, t))
            .collect();
        self.ready.clear();
        self.ready
            .push_back(TermEvent::Reset(self.known.values().cloned().collect()));
        Ok(())
    }

    fn notification(&mut self, line: &[u8]) -> PortResult<()> {
        let note: Notification = serde_json::from_slice(line)
            .map_err(|e| PortError::Corrupt(format!("hc event: {e}")))?;
        match note.method.as_str() {
            "event" => self.event(wire::parse("event", note.params)?),
            "missed" => self.reset(wire::parse("missed", note.params)?),
            // `heartbeat`, and whatever newer cores add.
            _ => Ok(()),
        }
    }

    fn event(&mut self, event: Event) -> PortResult<()> {
        if event.seq <= self.seq {
            return Ok(());
        }
        self.seq = event.seq;
        // Documents, and terminals on other machines.
        let Some(id) = event.terminal.as_deref().and_then(wire::term_id) else {
            return Ok(());
        };
        if event.kind == "removed" {
            if self.known.remove(&id).is_some() {
                self.ready.push_back(TermEvent::Removed(id));
            }
            return Ok(());
        }
        if matches!(event.kind.as_str(), "created" | "restarted") {
            let info = wire::local(event.data)?;
            self.known.insert(id, info.clone());
            self.ready.push_back(TermEvent::Upsert(Box::new(info)));
            return Ok(());
        }
        let Some(info) = self.known.get_mut(&id) else {
            return Ok(());
        };
        match event.kind.as_str() {
            "finished" => {
                info.state =
                    TermState::Finished(wire::parse::<Ending>("finished", event.data)?.exit());
                info.status = None;
                info.pid = None;
                info.foreground = None;
            }
            "status" => {
                #[derive(Deserialize)]
                struct Data {
                    status: Option<Status>,
                }
                info.status = wire::parse::<Data>("status", event.data)?
                    .status
                    .map(|s| s.state);
            }
            "foreground" => {
                // The record itself, or null.
                let told = wire::parse::<Option<wire::WireForeground>>("foreground", event.data)?;
                info.foreground = told.and_then(wire::WireForeground::port);
            }
            "title" => {
                #[derive(Deserialize)]
                struct Data {
                    title: String,
                }
                info.title = wire::parse::<Data>("title", event.data)?.title;
            }
            "labels" => {
                #[derive(Deserialize)]
                struct Data {
                    labels: BTreeMap<String, String>,
                }
                info.labels = wire::parse::<Data>("labels", event.data)?.labels;
            }
            "size" => {
                #[derive(Deserialize)]
                struct Data {
                    cols: u16,
                    rows: u16,
                }
                let size = wire::parse::<Data>("size", event.data)?;
                (info.cols, info.rows) = (size.cols, size.rows);
            }
            // `lost`, `keep`, `turn`: nothing Collie keeps.
            _ => return Ok(()),
        }
        self.ready
            .push_back(TermEvent::Upsert(Box::new(info.clone())));
        Ok(())
    }

    fn take_lines(&mut self, payload: &[u8]) -> PortResult<()> {
        self.line.extend_from_slice(payload);
        while let Some(end) = self.line.iter().position(|b| *b == b'\n') {
            let rest = self.line.split_off(end + 1);
            let line = std::mem::replace(&mut self.line, rest);
            let line = line.trim_ascii();
            if !line.is_empty() {
                self.notification(line)?;
            }
        }
        if self.line.len() > MAX_LINE {
            return Err(PortError::Corrupt("hc event line too long".to_owned()));
        }
        Ok(())
    }
}

impl TermEvents for HerdrEvents {
    async fn next(&mut self) -> PortResult<Option<TermEvent>> {
        loop {
            if let Some(mut event) = self.ready.pop_front() {
                match &mut event {
                    TermEvent::Reset(all) => crate::foreground::fill(all).await,
                    TermEvent::Upsert(info) => {
                        crate::foreground::fill(std::slice::from_mut(&mut **info)).await;
                    }
                    TermEvent::Removed(_) => {}
                }
                return Ok(Some(event));
            }
            if self.ended {
                return Ok(None);
            }
            let Some(frame) = self.frames.recv().await else {
                self.ended = true;
                continue;
            };
            match frame.kind {
                kind::DATA => {
                    let consumed = u32::try_from(frame.payload.len()).expect("at most 16 MiB");
                    let _ =
                        self.conn
                            .send_frame(self.channel, kind::CREDIT, &consumed.to_le_bytes());
                    self.take_lines(&frame.payload)?;
                }
                kind::CLOSE => self.ended = true,
                _ => {}
            }
        }
    }
}

impl Drop for HerdrEvents {
    fn drop(&mut self) {
        self.conn.close_channel(self.channel);
    }
}
