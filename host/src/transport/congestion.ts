/**
 * BBR-inspired Bandwidth-Delay Product (BDP) congestion controller for BayaQUIC,
 * plus RFC 8899 PLPMTUD dynamic MTU probing.
 *
 * Estimates bottleneck delivery rate and minimum RTT over a sliding window so
 * high-BDP WAN links (50–150ms) ramp up to 4 MiB without AIMD sawtooth collapse,
 * while gentle 0.85x loss backoff keeps interactive terminal streams responsive.
 */
export class CongestionWindow {
  private readonly maximum: number;
  private readonly minimum: number;
  private cwnd: number;
  private ssthresh: number;
  private minRttMs = Number.POSITIVE_INFINITY;
  private minRttAt = 0;
  private maxBwBps = 2 * 1024 * 1024; // 2 MiB/s initial estimate
  private deliveredBytes = 0;
  private windowStartAt = performance.now();
  private readonly bwSamples: number[] = [];

  constructor(maximum = 4 * 1024 * 1024, minimum = 96 * 1024) {
    this.maximum = maximum;
    this.minimum = minimum;
    this.cwnd = 128 * 1024;
    this.ssthresh = 512 * 1024;
  }

  get bytes(): number {
    return this.cwnd;
  }

  get floor(): number {
    return this.minimum;
  }

  /** Pacing rate (bytes/sec) derived from estimated bottleneck bandwidth. */
  pacingRateBytesPerSec(): number {
    const gain = this.cwnd < this.ssthresh ? 2.0 : 1.25;
    return Math.max(256 * 1024, Math.min(64 * 1024 * 1024, Math.round(this.maxBwBps * gain)));
  }

  /** An acknowledged payload of [bytes] with optional observed [rttMs]. */
  onAck(bytes: number, rttMs?: number, now = performance.now()): void {
    if (bytes <= 0) return;
    if (rttMs !== undefined && Number.isFinite(rttMs) && rttMs > 0) {
      if (rttMs < this.minRttMs || now - this.minRttAt > 10_000) {
        this.minRttMs = rttMs;
        this.minRttAt = now;
      }
    }
    this.deliveredBytes += bytes;
    const elapsedMs = now - this.windowStartAt;
    if (elapsedMs >= 100) {
      const rate = (this.deliveredBytes / elapsedMs) * 1000;
      this.bwSamples.push(rate);
      if (this.bwSamples.length > 10) this.bwSamples.shift();
      this.maxBwBps = Math.max(...this.bwSamples);
      this.deliveredBytes = 0;
      this.windowStartAt = now;
    }

    if (Number.isFinite(this.minRttMs)) {
      const bdp = this.maxBwBps * (this.minRttMs / 1000);
      const bbrTarget = Math.min(this.maximum, Math.max(this.minimum, Math.round(bdp * 2.0)));
      if (this.cwnd < this.ssthresh) {
        this.cwnd = Math.min(this.maximum, Math.max(this.cwnd + bytes, bbrTarget));
      } else {
        this.cwnd = Math.min(
          this.maximum,
          Math.max(
            bbrTarget,
            this.cwnd + Math.max(64, Math.floor((1_168 * bytes) / Math.max(1, this.cwnd))),
          ),
        );
      }
      return;
    }

    if (this.cwnd < this.ssthresh) {
      this.cwnd = Math.min(this.maximum, this.cwnd + bytes);
      return;
    }
    const mss = 1_168;
    const increase = Math.max(64, Math.floor((mss * bytes) / Math.max(1, this.cwnd)));
    this.cwnd = Math.min(this.maximum, this.cwnd + increase);
  }

  /** Gentle BBRv2-style backoff on loss (0.85x) to avoid WAN throughput collapse. */
  onLoss(): void {
    this.ssthresh = Math.max(this.minimum, Math.floor(this.cwnd * 0.85));
    this.cwnd = this.ssthresh;
  }

  /** No acknowledgement came back at all: restart from the floor. */
  onTimeout(): void {
    this.ssthresh = Math.max(this.minimum, Math.floor(this.cwnd / 2));
    this.cwnd = this.minimum;
  }
}

/**
 * RFC 8899 PLPMTUD path-MTU probe ladder (`1200 -> 1350 -> 1440` bytes).
 * Raises payload MSS after ACKed probes and snaps back safely on blackhole loss.
 */
export class MtuProbe {
  private static readonly LADDER = [1200, 1350, 1440] as const;
  private index = 0;
  private probingIndex: number | null = null;
  private consecutiveLosses = 0;

  get mtu(): number {
    return MtuProbe.LADDER[this.index]!;
  }

  get maxPayload(): number {
    return this.mtu - 32; // 16B header + 16B Poly1305 tag
  }

  nextProbeMtu(): number | null {
    if (this.index + 1 >= MtuProbe.LADDER.length) return null;
    this.probingIndex = this.index + 1;
    return MtuProbe.LADDER[this.probingIndex]!;
  }

  onProbeAcked(): void {
    if (this.probingIndex !== null && this.probingIndex > this.index) {
      this.index = this.probingIndex;
    }
    this.probingIndex = null;
    this.consecutiveLosses = 0;
  }

  onLoss(): void {
    this.probingIndex = null;
    this.consecutiveLosses++;
    if (this.consecutiveLosses >= 3 && this.index > 0) {
      this.index = 0;
      this.consecutiveLosses = 0;
    }
  }

  /** Resets discovered MTU back to the RFC 9000 safe floor after path migration. */
  reset(): void {
    this.index = 0;
    this.probingIndex = null;
    this.consecutiveLosses = 0;
  }
}

/**
 * A token bucket for pacing: bytes are released at [rate] (bytes/second) with
 * a small burst, so a file does not leave as one UDP burst after an ACK.
 * Uses a monotonic clock by default so NTP/wall-clock jumps never stall pacing.
 */
export class Pacer {
  private readonly burst: number;
  private tokens: number;
  private at: number;

  constructor(burst = 128 * 1024, now = performance.now()) {
    this.burst = burst;
    this.tokens = burst;
    this.at = now;
  }

  private refill(rate: number, now: number): void {
    const elapsed = Math.max(0, now - this.at);
    this.at = now;
    this.tokens = Math.min(this.burst, this.tokens + (elapsed / 1000) * Math.max(1, rate));
  }

  /** 0 when [bytes] may go now; otherwise the milliseconds to wait first. */
  delay(bytes: number, rate: number, now = performance.now()): number {
    this.refill(rate, now);
    if (this.tokens >= bytes) return 0;
    return Math.ceil(((bytes - this.tokens) / Math.max(1, rate)) * 1000);
  }

  /** Takes [bytes] from the bucket after a zero [delay]. */
  spend(bytes: number, rate: number, now = performance.now()): void {
    this.refill(rate, now);
    this.tokens = Math.max(0, this.tokens - bytes);
  }
}

/**
 * RFC 6479 sliding-window anti-replay filter for authenticated QUIC packet
 * numbers. Fixed O(1) memory and O(1) checks: rejects duplicates inside the
 * window and rejects any packet older than `highest - windowSize`.
 */
export class ReplayWindow {
  private readonly windowSize: number;
  private readonly ringWords: number;
  private readonly words: Uint32Array;
  private highest = -1;

  constructor(windowSize = 2048) {
    if (windowSize < 64 || windowSize % 32 !== 0) {
      throw new RangeError("ReplayWindow size must be a multiple of 32 and >= 64.");
    }
    this.windowSize = windowSize;
    this.ringWords = (windowSize >>> 5) + 1;
    this.words = new Uint32Array(this.ringWords);
  }

  /** Returns true and records [packetNum] if unseen and within the sliding window. */
  accept(packetNum: number): boolean {
    if (!Number.isInteger(packetNum) || packetNum < 0 || packetNum > 0xffffffff) {
      return false;
    }
    if (this.highest < 0) {
      this.highest = packetNum;
      const wordIdx = (packetNum >>> 5) % this.ringWords;
      this.words[wordIdx] = (this.words[wordIdx]! | (1 << (packetNum & 31))) >>> 0;
      return true;
    }
    if (packetNum > this.highest) {
      const diff = packetNum - this.highest;
      if (diff >= this.windowSize) {
        this.words.fill(0);
      } else {
        const oldWord = this.highest >>> 5;
        const newWord = packetNum >>> 5;
        for (let w = oldWord + 1; w <= newWord; w++) {
          this.words[w % this.ringWords] = 0;
        }
      }
      this.highest = packetNum;
      const wordIdx = (packetNum >>> 5) % this.ringWords;
      this.words[wordIdx] = (this.words[wordIdx]! | (1 << (packetNum & 31))) >>> 0;
      return true;
    }
    const diff = this.highest - packetNum;
    if (diff >= this.windowSize) return false;
    const wordIdx = (packetNum >>> 5) % this.ringWords;
    const bit = (1 << (packetNum & 31)) >>> 0;
    if ((this.words[wordIdx]! & bit) !== 0) return false;
    this.words[wordIdx] = (this.words[wordIdx]! | bit) >>> 0;
    return true;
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
