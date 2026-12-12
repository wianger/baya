//! A viewer of one terminal, made of two hc streams.
//!
//! - The *observer* stream (`observe`, `resize_notifications`) is what the
//!   engine reads: hc announces every size change on it with `RESIZE`,
//!   then repaints at the new size. An active viewer is never told when
//!   another viewer takes the size over, so its output could not be
//!   interpreted.
//! - The *typing* stream is opened on the first key or resize. hc makes a
//!   viewer that types the one whose size counts, so the typing stream
//!   always asks for the size the terminal already has; only `resize`
//!   asks for another. Its own copy of the output is credited and dropped.

use std::sync::Arc;
use std::time::Duration;

use core_ports::{AttachEvent, PortError, PortResult, TermAttachment};
use serde_json::json;
use tokio::sync::mpsc;

use crate::connection::{Connection, Sink};
use crate::frame::{self, Frame, kind};

/// Input is sent in frames of at most this many bytes.
const INPUT_CHUNK: usize = 1 << 20;

/// How hc starts drawing a viewer's screen again, on attaching, after a
/// resize, or after dropping output the viewer fell behind on: CAN (ending
/// any sequence left open), then a soft reset. Always at the start of a
/// frame (measured with hc 0.1.23; the contract tests watch for a change).
const REPAINT: &[u8] = b"\x18\x1b[!p";

#[derive(Debug)]
pub struct HerdrAttachment {
    conn: Arc<Connection>,
    address: String,
    observer: u32,
    frames: mpsc::UnboundedReceiver<Frame>,
    typing: Option<u32>,
    /// The terminal's size as last announced.
    size: (u16, u16),
    /// The size the typing stream last asked for.
    asked: (u16, u16),
    ended: bool,
    limit: Duration,
}

impl HerdrAttachment {
    pub(crate) fn new(
        conn: Arc<Connection>,
        address: String,
        observer: u32,
        frames: mpsc::UnboundedReceiver<Frame>,
        size: (u16, u16),
        limit: Duration,
    ) -> Self {
        Self {
            conn,
            address,
            observer,
            frames,
            typing: None,
            size,
            asked: size,
            ended: false,
            limit,
        }
    }

    /// The typing stream, opened at `size`.
    async fn typing(&mut self, size: (u16, u16)) -> PortResult<u32> {
        if let Some(channel) = self.typing {
            return Ok(channel);
        }
        if self.ended {
            return Err(PortError::Closed);
        }
        let (channel, _) = self
            .conn
            .open_channel(
                "terminal.attach",
                json!({"terminal": self.address, "cols": size.0, "rows": size.1, "history": 0}),
                Sink::Discard,
                self.limit,
            )
            .await?;
        self.typing = Some(channel);
        self.asked = size;
        Ok(channel)
    }
}

impl TermAttachment for HerdrAttachment {
    async fn next(&mut self) -> PortResult<Option<AttachEvent>> {
        while !self.ended {
            let Some(frame) = self.frames.recv().await else {
                // The connection to hc ended.
                self.ended = true;
                break;
            };
            match frame.kind {
                kind::DATA => {
                    let consumed = u32::try_from(frame.payload.len()).expect("at most 16 MiB");
                    // A lost connection ends the stream on the next read.
                    let _ =
                        self.conn
                            .send_frame(self.observer, kind::CREDIT, &consumed.to_le_bytes());
                    return Ok(Some(if frame.payload.starts_with(REPAINT) {
                        AttachEvent::Repaint(frame.payload)
                    } else {
                        AttachEvent::Output(frame.payload)
                    }));
                }
                kind::RESIZE => {
                    let (cols, rows) = frame::parse_size(&frame.payload).ok_or_else(|| {
                        PortError::Corrupt("hc sent a RESIZE of another length".to_owned())
                    })?;
                    self.size = (cols, rows);
                    if let Some(typing) = self.typing
                        && self.asked != self.size
                    {
                        self.conn
                            .send_frame(typing, kind::RESIZE, &frame::size(cols, rows))?;
                        self.asked = self.size;
                    }
                    return Ok(Some(AttachEvent::Resized { cols, rows }));
                }
                kind::CLOSE => self.ended = true,
                // Nothing else is sent to viewers today; newer kinds are
                // for newer clients.
                _ => {}
            }
        }
        Ok(None)
    }

    async fn input(&mut self, bytes: Vec<u8>) -> PortResult<()> {
        let channel = self.typing(self.size).await?;
        for chunk in bytes.chunks(INPUT_CHUNK) {
            self.conn.send_frame(channel, kind::DATA, chunk)?;
        }
        Ok(())
    }

    async fn resize(&mut self, cols: u16, rows: u16) -> PortResult<()> {
        if cols == 0 || rows == 0 {
            return Err(PortError::Refused(
                "a terminal needs at least one cell".to_owned(),
            ));
        }
        match self.typing {
            // Attaching at that size is the resize.
            None => {
                self.typing((cols, rows)).await?;
            }
            Some(channel) => {
                self.conn
                    .send_frame(channel, kind::RESIZE, &frame::size(cols, rows))?;
                self.asked = (cols, rows);
            }
        }
        Ok(())
    }
}

impl Drop for HerdrAttachment {
    fn drop(&mut self) {
        self.conn.close_channel(self.observer);
        if let Some(typing) = self.typing {
            self.conn.close_channel(typing);
        }
    }
}
