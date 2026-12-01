/**
 * A minimal AIMD congestion window for BayaQUIC's bulk streams.
 *
 * Works alongside [Pacer] and [LossTracker] so BayaQUIC never keeps thousands
 * of packets in flight after a loss: slow start, additive increase after the
 * first loss halves the window, and backoff on loss or timeout.
 */
export class CongestionWindow {
  private readonly maximum: number;
  private readonly minimum: number;
  private cwnd: number;
  private ssthresh: number;

  constructor(maximum = 512 * 1024, minimum = 96 * 1024) {
    this.maximum = maximum;
    this.minimum = minimum;
    this.cwnd = 128 * 1024;
    this.ssthresh = 256 * 1024;
  }

  get bytes(): number {
    return this.cwnd;
  }

  get floor(): number {
    return this.minimum;
  }

  /** An acknowledged payload of [bytes]: slow start, then additive increase. */
  onAck(bytes: number): void {
    if (bytes <= 0) return;
    if (this.cwnd < this.ssthresh) {
      this.cwnd = Math.min(this.maximum, this.cwnd + bytes);
      return;
    }
    const mss = 1_168;
    const increase = Math.max(64, Math.floor((mss * bytes) / Math.max(1, this.cwnd)));
    this.cwnd = Math.min(this.maximum, this.cwnd + increase);
  }

  /** A packet is being retransmitted: halve, then grow linearly from there. */
  onLoss(): void {
    this.ssthresh = Math.max(this.minimum, Math.floor(this.cwnd / 2));
    this.cwnd = this.ssthresh;
  }

  /** No acknowledgement came back at all: restart from the floor. */
  onTimeout(): void {
    this.ssthresh = Math.max(this.minimum, Math.floor(this.cwnd / 2));
    this.cwnd = this.minimum;
  }
}

/**
 * A token bucket for pacing: bytes are released at [rate] (bytes/second) with
 * a small burst, so a file does not leave as one UDP burst after an ACK.
 */
export class Pacer {
  private readonly burst: number;
  private tokens: number;
  private at: number;

  constructor(burst = 128 * 1024) {
    this.burst = burst;
    this.tokens = burst;
    this.at = Date.now();
  }

  private refill(rate: number, now: number): void {
    const elapsed = Math.max(0, now - this.at);
    this.at = now;
    this.tokens = Math.min(this.burst, this.tokens + (elapsed / 1000) * Math.max(1, rate));
  }

  /** 0 when [bytes] may go now; otherwise the milliseconds to wait first. */
  delay(bytes: number, rate: number, now = Date.now()): number {
    this.refill(rate, now);
    if (this.tokens >= bytes) return 0;
    return Math.ceil(((bytes - this.tokens) / Math.max(1, rate)) * 1000);
  }

  /** Takes [bytes] from the bucket after a zero [delay]. */
  spend(bytes: number, rate: number, now = Date.now()): void {
    this.refill(rate, now);
    this.tokens = Math.max(0, this.tokens - bytes);
  }
}

/**
 * Per-stream loss signal for fast retransmit. A packet's per-packet ACK is
 * the only signal BayaQUIC has, so three ACKs beyond a hole retransmit the
 * missing sequence before its RTO would.
 */
export class LossTracker {
  private readonly next = new Map<number, number>();
  private readonly received = new Map<number, Set<number>>();
  private readonly highest = new Map<number, number>();
  /** The missing `next` sequence already fast-retransmitted per stream. */
  private readonly retransmittedAt = new Map<number, number>();

  /** Yields true when the caller should retransmit the gaps now. */
  onAck(streamId: number, seq: number): boolean {
    const next = this.next.get(streamId) ?? 0;
    // Duplicate ACK for an already in-order sequence must never enter `received`.
    if (seq < next) return false;
    const received = this.received.get(streamId) ?? new Set<number>();
    received.add(seq);
    let at = next;
    while (received.has(at)) {
      received.delete(at);
      at++;
    }
    this.next.set(streamId, at);
    this.received.set(streamId, received);
    this.highest.set(streamId, Math.max(this.highest.get(streamId) ?? -1, seq));
    if (received.size === 0) {
      this.retransmittedAt.delete(streamId);
      return false;
    }
    if (received.size >= 3 && this.retransmittedAt.get(streamId) !== at) {
      this.retransmittedAt.set(streamId, at);
      return true;
    }
    return false;
  }

  /** The highest acknowledged sequence on [streamId], or -1. */
  acked(streamId: number): number {
    return this.highest.get(streamId) ?? -1;
  }
}
