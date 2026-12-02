#ifndef BAYA_TRANSPORT_H
#define BAYA_TRANSPORT_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct BayaReplayWindow BayaReplayWindow;
typedef struct BayaCongestionWindow BayaCongestionWindow;
typedef struct BayaMtuProbe BayaMtuProbe;

uint32_t baya_transport_abi_version(void);
uint8_t *baya_buf_alloc(size_t len);
void baya_buf_free(uint8_t *ptr, size_t len);

BayaReplayWindow *baya_replay_new(void);
int32_t baya_replay_accept(BayaReplayWindow *ptr, uint32_t packet_num);
void baya_replay_free(BayaReplayWindow *ptr);

BayaCongestionWindow *baya_bbr_new(void);
void baya_bbr_on_ack(BayaCongestionWindow *ptr, uint32_t acked_bytes, uint32_t rtt_ms, uint64_t now_ms);
void baya_bbr_on_loss(BayaCongestionWindow *ptr);
uint32_t baya_bbr_cwnd(const BayaCongestionWindow *ptr);
uint32_t baya_bbr_pacing_rate(const BayaCongestionWindow *ptr);
void baya_bbr_free(BayaCongestionWindow *ptr);

BayaMtuProbe *baya_mtu_new(void);
uint16_t baya_mtu_current(const BayaMtuProbe *ptr);
uint16_t baya_mtu_next_probe(BayaMtuProbe *ptr);
void baya_mtu_on_acked(BayaMtuProbe *ptr);
void baya_mtu_on_loss(BayaMtuProbe *ptr);
void baya_mtu_reset(BayaMtuProbe *ptr);
void baya_mtu_free(BayaMtuProbe *ptr);

int32_t baya_packet_seal(
    const uint8_t *key32,
    const uint8_t *header16,
    const uint8_t *plain_ptr,
    size_t plain_len,
    uint8_t *out_ptr,
    size_t out_cap);

int32_t baya_packet_open(
    const uint8_t *key32,
    const uint8_t *datagram_ptr,
    size_t datagram_len,
    uint8_t *out_header16,
    uint8_t *out_plain,
    size_t out_plain_cap);

int32_t baya_derive_relay_room_id(
    const uint8_t *host_key,
    size_t host_key_len,
    uint8_t *out_room16);

#ifdef __cplusplus
}
#endif

#endif /* BAYA_TRANSPORT_H */
