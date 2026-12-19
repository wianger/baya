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
//!
//! Every size change hc makes is announced once on the observer stream,
//! ours as well as another viewer's. Announcements of our own takeovers
//! only say what the terminal is now; were each followed, two quick
//! takeovers would answer each other's announcements for ever. So the
//! typing stream follows the terminal's size only once every takeover
//! asked for has been announced.

use std::sync::Arc;
use std::time::Duration;

use core_ports::{AttachEnd, AttachEvent, PortError, PortResult, TermAttachment};
use serde::Deserialize;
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
    /// When the terminal watched was made: the typing stream must find
    /// the same one.
    created_ms: u64,
    typing: Option<u32>,
    /// The terminal's size as last announced.
    size: (u16, u16),
    /// The size the typing stream last asked for.
    asked: (u16, u16),
    /// Takeovers asked for whose announcement has not come yet.
    unheard: u32,
    ended: bool,
    limit: Duration,
}

impl HerdrAttachment {
    pub(crate) fn new(
        conn: Arc<Connection>,
        address: String,
        (observer, frames): (u32, mpsc::UnboundedReceiver<Frame>),
        size: (u16, u16),
        created_ms: u64,
        limit: Duration,
    ) -> Self {
        Self {
            conn,
            address,
            observer,
            frames,
            created_ms,
            typing: None,
            size,
            asked: size,
            unheard: 0,
            ended: false,
            limit,
        }
    }

    /// The typing stream, opened at `size`.
    async fn typing(&mut self, size: (u16, u16)) -> PortResult<u32> {
        #[derive(Deserialize)]
        struct Reply {
            terminal: Made,
        }
        #[derive(Deserialize)]
        struct Made {
            created_ms: u64,
        }
        if let Some(channel) = self.typing {
            return Ok(channel);
        }
        if self.ended {
            return Err(PortError::Closed);
        }
        let (channel, reply) = self
            .conn
            .open_channel(
                "terminal.attach",
                json!({"terminal": self.address, "cols": size.0, "rows": size.1, "history": 0}),
                Sink::Discard,
                self.limit,
            )
            .await?;
        // hc numbers a terminal once for as long as it runs; started
        // again, it may give the number to another: typing never goes to
        // a terminal not watched.
        let made = crate::wire::parse::<Reply>("attach", reply).map(|r| r.terminal.created_ms);
        if made.as_ref().ok() != Some(&self.created_ms) {
            self.conn.close_channel(channel);
            self.ended = true;
            return Err(made.err().unwrap_or_else(|| {
                PortError::Refused(format!(
                    "{} is another terminal now: nothing typed went to it",
                    self.address
                ))
            }));
        }
        self.typing = Some(channel);
        self.asked = size;
        if size != self.size {
            self.unheard += 1;
        }
        Ok(channel)
    }
}

impl TermAttachment for HerdrAttachment {
    fn created_ms(&self) -> u64 {
        self.created_ms
    }

    async fn next(&mut self) -> PortResult<Option<AttachEvent>> {
        while !self.ended {
            let Some(frame) = self.frames.recv().await else {
                // The connection to hc ended without closing this.
                self.ended = true;
                return Ok(Some(AttachEvent::Ended(AttachEnd::Lost(
                    "the connection to hc ended".to_owned(),
                ))));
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
                    self.unheard = self.unheard.saturating_sub(1);
                    self.follow()?;
                    return Ok(Some(AttachEvent::Resized { cols, rows }));
                }
                kind::CLOSE => {
                    self.ended = true;
                    let closed: crate::wire::Closed = serde_json::from_slice(&frame.payload)
                        .map_err(|e| PortError::Corrupt(format!("hc's CLOSE: {e}")))?;
                    return Ok(Some(AttachEvent::Ended(closed.end())));
                }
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
            self.conn.send_input(channel, chunk).await?;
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
            // Already asked for: hc has it, or will announce it.
            Some(_) if self.asked == (cols, rows) => {}
            Some(channel) => {
                self.conn
                    .send_frame(channel, kind::RESIZE, &frame::size(cols, rows))?;
                self.asked = (cols, rows);
                self.unheard += 1;
            }
        }
        Ok(())
    }

    /// A call answered after what was typed: hc's stdin is one stream,
    /// read in order, so an answer means hc has all that came before it,
    /// and keeps it once this process is gone.
    async fn flush(&mut self, within: Duration) -> PortResult<()> {
        self.conn
            .call(
                "terminal.get",
                serde_json::json!({"terminal": self.address}),
                within,
            )
            .await
            .map(drop)
    }
}

impl HerdrAttachment {
    /// Once every takeover has been announced, the typing stream asks for
    /// the size the terminal has: another viewer's, or the one hc chose
    /// for ours. Asking for the size it has changes nothing, so hc
    /// announces nothing.
    fn follow(&mut self) -> PortResult<()> {
        if self.unheard > 0 || self.asked == self.size {
            return Ok(());
        }
        if let Some(typing) = self.typing {
            self.conn
                .send_frame(typing, kind::RESIZE, &frame::size(self.size.0, self.size.1))?;
            self.asked = self.size;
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
