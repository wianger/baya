//! Stable C-ABI exports for Dart (`dart:ffi`) and Node.js native loading.

use std::slice;

use crate::congestion::{CongestionWindow, MtuProbe};
use crate::packet::{derive_relay_room_id, open_packet, seal_packet, HEADER_LEN, TAG_LEN};
use crate::replay::ReplayWindow;

pub const BAYA_TRANSPORT_ABI_VERSION: u32 = 2;

#[no_mangle]
pub extern "C" fn baya_transport_abi_version() -> u32 {
    BAYA_TRANSPORT_ABI_VERSION
}

/// Allocates a zeroed buffer of `len` bytes for FFI callers without libc/malloc bindings.
#[no_mangle]
pub extern "C" fn baya_buf_alloc(len: usize) -> *mut u8 {
    if len == 0 {
        return std::ptr::null_mut();
    }
    let mut boxed = vec![0u8; len].into_boxed_slice();
    let ptr = boxed.as_mut_ptr();
    std::mem::forget(boxed);
    ptr
}

/// Frees a buffer previously allocated by `baya_buf_alloc` with the exact same `len`.
///
/// # Safety
/// `ptr` must be null or returned by `baya_buf_alloc(len)` and not freed twice.
#[no_mangle]
pub unsafe extern "C" fn baya_buf_free(ptr: *mut u8, len: usize) {
    if !ptr.is_null() && len > 0 {
        drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(ptr, len)));
    }
}

// ── ReplayWindow FFI ────────────────────────────────────────────────────────

#[no_mangle]
pub extern "C" fn baya_replay_new() -> *mut ReplayWindow {
    Box::into_raw(Box::new(ReplayWindow::new()))
}

/// # Safety
/// `ptr` must be null or a valid pointer created by `baya_replay_new`.
#[no_mangle]
pub unsafe extern "C" fn baya_replay_accept(ptr: *mut ReplayWindow, packet_num: u32) -> i32 {
    if ptr.is_null() {
        return 0;
    }
    i32::from((*ptr).accept(packet_num))
}

/// # Safety
/// `ptr` must be null or a valid pointer created by `baya_replay_new` and not freed twice.
#[no_mangle]
pub unsafe extern "C" fn baya_replay_free(ptr: *mut ReplayWindow) {
    if !ptr.is_null() {
        drop(Box::from_raw(ptr));
    }
}

// ── CongestionWindow (BBR) FFI ──────────────────────────────────────────────

#[no_mangle]
pub extern "C" fn baya_bbr_new() -> *mut CongestionWindow {
    Box::into_raw(Box::new(CongestionWindow::default()))
}

/// # Safety
/// `ptr` must be null or a valid pointer created by `baya_bbr_new`.
#[no_mangle]
pub unsafe extern "C" fn baya_bbr_on_ack(
    ptr: *mut CongestionWindow,
    acked_bytes: u32,
    rtt_ms: u32,
    now_ms: u64,
) {
    if !ptr.is_null() {
        (*ptr).on_ack(acked_bytes, rtt_ms, now_ms);
    }
}

/// # Safety
/// `ptr` must be null or a valid pointer created by `baya_bbr_new`.
#[no_mangle]
pub unsafe extern "C" fn baya_bbr_on_loss(ptr: *mut CongestionWindow) {
    if !ptr.is_null() {
        (*ptr).on_loss();
    }
}

/// # Safety
/// `ptr` must be null or a valid pointer created by `baya_bbr_new`.
#[no_mangle]
pub unsafe extern "C" fn baya_bbr_cwnd(ptr: *const CongestionWindow) -> u32 {
    if ptr.is_null() {
        return 0;
    }
    (*ptr).bytes()
}

/// # Safety
/// `ptr` must be null or a valid pointer created by `baya_bbr_new`.
#[no_mangle]
pub unsafe extern "C" fn baya_bbr_pacing_rate(ptr: *const CongestionWindow) -> u32 {
    if ptr.is_null() {
        return 0;
    }
    (*ptr).pacing_rate_bytes_per_sec()
}

/// # Safety
/// `ptr` must be null or a valid pointer created by `baya_bbr_new` and not freed twice.
#[no_mangle]
pub unsafe extern "C" fn baya_bbr_free(ptr: *mut CongestionWindow) {
    if !ptr.is_null() {
        drop(Box::from_raw(ptr));
    }
}

// ── PLPMTUD MtuProbe FFI ────────────────────────────────────────────────────

#[no_mangle]
pub extern "C" fn baya_mtu_new() -> *mut MtuProbe {
    Box::into_raw(Box::new(MtuProbe::new()))
}

/// # Safety
/// `ptr` must be null or a valid pointer created by `baya_mtu_new`.
#[no_mangle]
pub unsafe extern "C" fn baya_mtu_current(ptr: *const MtuProbe) -> u16 {
    if ptr.is_null() {
        return 1200;
    }
    (*ptr).mtu()
}

/// # Safety
/// `ptr` must be null or a valid pointer created by `baya_mtu_new`.
#[no_mangle]
pub unsafe extern "C" fn baya_mtu_next_probe(ptr: *mut MtuProbe) -> u16 {
    if ptr.is_null() {
        return 0;
    }
    (*ptr).next_probe_mtu().unwrap_or(0)
}

/// # Safety
/// `ptr` must be null or a valid pointer created by `baya_mtu_new`.
#[no_mangle]
pub unsafe extern "C" fn baya_mtu_on_acked(ptr: *mut MtuProbe) {
    if !ptr.is_null() {
        (*ptr).on_probe_acked();
    }
}

/// # Safety
/// `ptr` must be null or a valid pointer created by `baya_mtu_new`.
#[no_mangle]
pub unsafe extern "C" fn baya_mtu_on_loss(ptr: *mut MtuProbe) {
    if !ptr.is_null() {
        (*ptr).on_loss();
    }
}

/// # Safety
/// `ptr` must be null or a valid pointer created by `baya_mtu_new`.
#[no_mangle]
pub unsafe extern "C" fn baya_mtu_reset(ptr: *mut MtuProbe) {
    if !ptr.is_null() {
        (*ptr).reset();
    }
}

/// # Safety
/// `ptr` must be null or a valid pointer created by `baya_mtu_new` and not freed twice.
#[no_mangle]
pub unsafe extern "C" fn baya_mtu_free(ptr: *mut MtuProbe) {
    if !ptr.is_null() {
        drop(Box::from_raw(ptr));
    }
}

// ── ChaCha20-Poly1305 Packet Seal/Open & HKDF Relay Room ID FFI ────────────

/// Seals a BayaQUIC packet into `out_ptr`. Returns written byte length or `-1` on error.
///
/// # Safety
/// All non-zero-length buffer pointers must be valid for their respective lengths.
#[no_mangle]
pub unsafe extern "C" fn baya_packet_seal(
    key32: *const u8,
    header16: *const u8,
    plain_ptr: *const u8,
    plain_len: usize,
    out_ptr: *mut u8,
    out_cap: usize,
) -> i32 {
    if key32.is_null() || header16.is_null() || out_ptr.is_null() {
        return -1;
    }
    if plain_len > 0 && plain_ptr.is_null() {
        return -1;
    }
    let needed = HEADER_LEN + plain_len + TAG_LEN;
    if out_cap < needed {
        return -1;
    }
    let mut key = [0u8; 32];
    key.copy_from_slice(slice::from_raw_parts(key32, 32));
    let mut hdr = [0u8; HEADER_LEN];
    hdr.copy_from_slice(slice::from_raw_parts(header16, HEADER_LEN));
    let plain = if plain_len == 0 {
        &[]
    } else {
        slice::from_raw_parts(plain_ptr, plain_len)
    };
    match seal_packet(&key, &hdr, plain) {
        Ok(sealed) => {
            slice::from_raw_parts_mut(out_ptr, sealed.len()).copy_from_slice(&sealed);
            sealed.len() as i32
        }
        Err(_) => -1,
    }
}

/// Opens a BayaQUIC packet, writing 16B header to `out_header16` and plaintext to `out_plain`.
/// Returns plaintext byte length or `-1` on authentication/buffer failure.
///
/// # Safety
/// All buffer pointers must be valid for their respective lengths.
#[no_mangle]
pub unsafe extern "C" fn baya_packet_open(
    key32: *const u8,
    datagram_ptr: *const u8,
    datagram_len: usize,
    out_header16: *mut u8,
    out_plain: *mut u8,
    out_plain_cap: usize,
) -> i32 {
    if key32.is_null() || datagram_ptr.is_null() || out_header16.is_null() {
        return -1;
    }
    if datagram_len < HEADER_LEN + TAG_LEN {
        return -1;
    }
    let mut key = [0u8; 32];
    key.copy_from_slice(slice::from_raw_parts(key32, 32));
    let datagram = slice::from_raw_parts(datagram_ptr, datagram_len);
    match open_packet(&key, datagram) {
        Ok((hdr, plain)) => {
            if out_plain_cap < plain.len() || (!plain.is_empty() && out_plain.is_null()) {
                return -1;
            }
            slice::from_raw_parts_mut(out_header16, HEADER_LEN).copy_from_slice(&hdr);
            if !plain.is_empty() {
                slice::from_raw_parts_mut(out_plain, plain.len()).copy_from_slice(&plain);
            }
            plain.len() as i32
        }
        Err(_) => -1,
    }
}

/// Derives the 16-byte stateless relay room ID from `host_key`. Returns `16` or `-1`.
///
/// # Safety
/// `host_key` and `out_room16` must be valid pointers for their lengths.
#[no_mangle]
pub unsafe extern "C" fn baya_derive_relay_room_id(
    host_key: *const u8,
    host_key_len: usize,
    out_room16: *mut u8,
) -> i32 {
    if host_key.is_null() || host_key_len == 0 || out_room16.is_null() {
        return -1;
    }
    let room = derive_relay_room_id(slice::from_raw_parts(host_key, host_key_len));
    slice::from_raw_parts_mut(out_room16, 16).copy_from_slice(&room);
    16
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packet::PacketHeader;

    #[test]
    fn c_abi_round_trip_buffer_and_packet_aead() {
        assert_eq!(baya_transport_abi_version(), 2);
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
        let plain = b"hello baya quic";
        unsafe {
            let out_cap = HEADER_LEN + plain.len() + TAG_LEN;
            let out_buf = baya_buf_alloc(out_cap);
            let sealed_len = baya_packet_seal(
                key.as_ptr(),
                hdr.as_ptr(),
                plain.as_ptr(),
                plain.len(),
                out_buf,
                out_cap,
            );
            assert_eq!(sealed_len, out_cap as i32);

            let mut got_hdr = [0u8; HEADER_LEN];
            let plain_buf = baya_buf_alloc(plain.len());
            let open_len = baya_packet_open(
                key.as_ptr(),
                out_buf,
                sealed_len as usize,
                got_hdr.as_mut_ptr(),
                plain_buf,
                plain.len(),
            );
            assert_eq!(open_len, plain.len() as i32);
            assert_eq!(got_hdr, hdr);
            assert_eq!(slice::from_raw_parts(plain_buf, plain.len()), plain);

            baya_buf_free(out_buf, out_cap);
            baya_buf_free(plain_buf, plain.len());
        }
    }
}
