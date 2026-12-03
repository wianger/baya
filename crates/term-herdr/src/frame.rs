//! hc's framed mode: `[channel u32 LE][kind u8][len u32 LE][payload]`.

use std::io;

use tokio::io::{AsyncRead, AsyncReadExt as _};

/// Header bytes before every payload.
const HEADER: usize = 9;
/// hc never sends more in one frame.
pub(crate) const MAX_PAYLOAD: usize = 16 << 20;

/// Frame kinds. Channel 0 carries JSON-RPC as `DATA`.
pub(crate) mod kind {
    pub(crate) const DATA: u8 = 0;
    pub(crate) const CREDIT: u8 = 1;
    pub(crate) const CLOSE: u8 = 2;
    pub(crate) const RESIZE: u8 = 3;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Frame {
    pub(crate) channel: u32,
    pub(crate) kind: u8,
    pub(crate) payload: Vec<u8>,
}

/// # Panics
/// If `payload` exceeds [`MAX_PAYLOAD`]; callers split their data.
pub(crate) fn encode(channel: u32, kind: u8, payload: &[u8]) -> Vec<u8> {
    assert!(payload.len() <= MAX_PAYLOAD, "frame payload too large");
    let len = u32::try_from(payload.len()).expect("at most 16 MiB");
    let mut out = Vec::with_capacity(HEADER + payload.len());
    out.extend_from_slice(&channel.to_le_bytes());
    out.push(kind);
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(payload);
    out
}

/// The next frame, or `None` at a clean end of stream (between frames).
pub(crate) async fn read<R: AsyncRead + Unpin>(reader: &mut R) -> io::Result<Option<Frame>> {
    let mut header = [0; HEADER];
    let mut filled = 0;
    while filled < HEADER {
        match reader.read(&mut header[filled..]).await? {
            0 if filled == 0 => return Ok(None),
            0 => return Err(io::ErrorKind::UnexpectedEof.into()),
            n => filled += n,
        }
    }
    let [c0, c1, c2, c3, kind, l0, l1, l2, l3] = header;
    let len = u32::from_le_bytes([l0, l1, l2, l3]) as usize;
    if len > MAX_PAYLOAD {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("hc sent a frame of {len} bytes"),
        ));
    }
    let mut payload = vec![0; len];
    reader.read_exact(&mut payload).await?;
    Ok(Some(Frame {
        channel: u32::from_le_bytes([c0, c1, c2, c3]),
        kind,
        payload,
    }))
}

/// `RESIZE`'s payload.
pub(crate) fn size(cols: u16, rows: u16) -> Vec<u8> {
    let mut out = cols.to_le_bytes().to_vec();
    out.extend_from_slice(&rows.to_le_bytes());
    out
}

pub(crate) fn parse_size(payload: &[u8]) -> Option<(u16, u16)> {
    let [c0, c1, r0, r1] = payload.try_into().ok()?;
    Some((u16::from_le_bytes([c0, c1]), u16::from_le_bytes([r0, r1])))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn frames_round_trip_and_bound_their_size() {
        let mut bytes = encode(7, kind::RESIZE, &size(80, 24));
        bytes.extend(encode(0, kind::DATA, b"{}"));
        let mut reader = bytes.as_slice();
        let first = read(&mut reader).await.unwrap().unwrap();
        assert_eq!((first.channel, first.kind), (7, kind::RESIZE));
        assert_eq!(parse_size(&first.payload), Some((80, 24)));
        assert_eq!(read(&mut reader).await.unwrap().unwrap().payload, b"{}");
        assert_eq!(read(&mut reader).await.unwrap(), None);

        let cut = &encode(1, kind::DATA, b"abc")[..10];
        assert!(read(&mut &cut[..]).await.is_err(), "cut inside a payload");
        assert!(read(&mut &cut[..4]).await.is_err(), "cut inside a header");
        let mut huge = encode(1, kind::DATA, b"");
        huge[5..9].copy_from_slice(&u32::try_from(MAX_PAYLOAD + 1).unwrap().to_le_bytes());
        assert!(read(&mut huge.as_slice()).await.is_err());
        assert_eq!(parse_size(&[1, 2, 3]), None);
    }
}
