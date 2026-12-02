//! BayaQUIC v2 wire packet ChaCha20-Poly1305 AEAD & HKDF key derivation.
//!
//! Byte-for-byte compatible with `host/src/transport/quic_packet.ts` and
//! `app/lib/data/transport/quic_packet.dart`.

use chacha20poly1305::{
    aead::{Aead, KeyInit, Payload},
    ChaCha20Poly1305, Key, Nonce,
};
use hkdf::Hkdf;
use sha2::Sha256;

pub const HEADER_LEN: usize = 16;
pub const TAG_LEN: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PacketHeader {
    pub pkt_type: u8,
    pub conn_id: u32,
    pub packet_num: u32,
    pub stream_id: u16,
    pub stream_seq: u32,
    pub flags: u8,
}

impl PacketHeader {
    pub fn encode(&self) -> [u8; HEADER_LEN] {
        let mut buf = [0u8; HEADER_LEN];
        buf[0] = self.pkt_type;
        buf[1..5].copy_from_slice(&self.conn_id.to_be_bytes());
        buf[5..9].copy_from_slice(&self.packet_num.to_be_bytes());
        buf[9..11].copy_from_slice(&self.stream_id.to_be_bytes());
        buf[11..15].copy_from_slice(&self.stream_seq.to_be_bytes());
        buf[15] = self.flags;
        buf
    }

    pub fn decode(raw: &[u8; HEADER_LEN]) -> Self {
        Self {
            pkt_type: raw[0],
            conn_id: u32::from_be_bytes([raw[1], raw[2], raw[3], raw[4]]),
            packet_num: u32::from_be_bytes([raw[5], raw[6], raw[7], raw[8]]),
            stream_id: u16::from_be_bytes([raw[9], raw[10]]),
            stream_seq: u32::from_be_bytes([raw[11], raw[12], raw[13], raw[14]]),
            flags: raw[15],
        }
    }
}

fn packet_nonce(header: &[u8; HEADER_LEN]) -> [u8; 12] {
    let mut nonce = [0u8; 12];
    let packet_num = u32::from_be_bytes([header[5], header[6], header[7], header[8]]) as u64;
    nonce[4..12].copy_from_slice(&packet_num.to_le_bytes());
    nonce
}

/// Seals a BayaQUIC packet (`header[16] || ciphertext || tag[16]`).
pub fn seal_packet(
    key: &[u8; 32],
    header: &[u8; HEADER_LEN],
    plaintext: &[u8],
) -> Result<Vec<u8>, &'static str> {
    let cipher = ChaCha20Poly1305::new(Key::from_slice(key));
    let nonce_bytes = packet_nonce(header);
    let ct_and_tag = cipher
        .encrypt(
            Nonce::from_slice(&nonce_bytes),
            Payload {
                msg: plaintext,
                aad: header,
            },
        )
        .map_err(|_| "aead encrypt failed")?;
    let mut out = Vec::with_capacity(HEADER_LEN + ct_and_tag.len());
    out.extend_from_slice(header);
    out.extend_from_slice(&ct_and_tag);
    Ok(out)
}

/// Opens and authenticates a BayaQUIC packet, returning `(header, plaintext)`.
pub fn open_packet(
    key: &[u8; 32],
    datagram: &[u8],
) -> Result<([u8; HEADER_LEN], Vec<u8>), &'static str> {
    if datagram.len() < HEADER_LEN + TAG_LEN {
        return Err("datagram too short");
    }
    let mut header = [0u8; HEADER_LEN];
    header.copy_from_slice(&datagram[..HEADER_LEN]);
    let cipher = ChaCha20Poly1305::new(Key::from_slice(key));
    let nonce_bytes = packet_nonce(&header);
    let plaintext = cipher
        .decrypt(
            Nonce::from_slice(&nonce_bytes),
            Payload {
                msg: &datagram[HEADER_LEN..],
                aad: &header,
            },
        )
        .map_err(|_| "aead auth failed")?;
    Ok((header, plaintext))
}

/// Derives the 16-byte stateless UDP relay room identifier from a host's
/// public key (`HKDF-SHA256(ikm=host_pub, salt="baya-relay-v1", info="room-id")`).
pub fn derive_relay_room_id(host_pub_key: &[u8]) -> [u8; 16] {
    let hk = Hkdf::<Sha256>::new(Some(b"baya-relay-v1"), host_pub_key);
    let mut room = [0u8; 16];
    hk.expand(b"room-id", &mut room)
        .expect("16-byte HKDF output always succeeds");
    room
}

/// Derives directional 32-byte 0-RTT AEAD keys matching Host & App.
pub fn derive_zero_rtt_keys(
    psk: &[u8; 32],
    client_nonce: &[u8; 16],
    server_nonce: &[u8; 16],
) -> ([u8; 32], [u8; 32]) {
    let mut salt = [0u8; 32];
    salt[..16].copy_from_slice(client_nonce);
    salt[16..].copy_from_slice(server_nonce);
    let hk = Hkdf::<Sha256>::new(Some(&salt), psk);
    let mut okm = [0u8; 64];
    hk.expand(b"baya-0rtt-v2", &mut okm)
        .expect("64-byte HKDF output always succeeds");
    let mut server_send = [0u8; 32];
    let mut server_recv = [0u8; 32];
    server_send.copy_from_slice(&okm[..32]);
    server_recv.copy_from_slice(&okm[32..]);
    (server_send, server_recv)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_and_open_round_trip_and_tamper_detection() {
        let key = [0x42u8; 32];
        let hdr = PacketHeader {
            pkt_type: 0x10,
            conn_id: 0x11223344,
            packet_num: 7,
            stream_id: 1,
            stream_seq: 99,
            flags: 0x01,
        }
        .encode();
        let sealed = seal_packet(&key, &hdr, b"hello baya quic").unwrap();
        assert_eq!(sealed.len(), HEADER_LEN + 15 + TAG_LEN);

        let (got_hdr, plain) = open_packet(&key, &sealed).unwrap();
        assert_eq!(got_hdr, hdr);
        assert_eq!(plain, b"hello baya quic");

        let mut tampered = sealed.clone();
        tampered[2] ^= 0xff; // corrupt AAD header byte
        assert!(open_packet(&key, &tampered).is_err());
    }

    #[test]
    fn relay_room_id_is_deterministic() {
        let room1 = derive_relay_room_id(&[7u8; 32]);
        let room2 = derive_relay_room_id(&[7u8; 32]);
        let room3 = derive_relay_room_id(&[8u8; 32]);
        assert_eq!(room1, room2);
        assert_ne!(room1, room3);
    }
}
