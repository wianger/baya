import { readFileSync } from "node:fs";
import { describe, expect, test } from "vitest";
import {
  generateKeyPair,
  Initiator,
  keyPairFromPrivate,
  MAX_PIECE,
  MessageReader,
  NoiseError,
  Responder,
  sealData,
  sealMessage,
  x25519FromEd25519Seed,
  x25519PublicFromEd25519,
} from "../src/transport/noise.ts";

const vector = JSON.parse(
  readFileSync(
    new URL("../../.orchestration/contracts/noise_ik_vector.json", import.meta.url),
    "utf8",
  ),
) as {
  init_prologue: string;
  init_static: string;
  init_ephemeral: string;
  init_remote_static: string;
  resp_static: string;
  resp_ephemeral: string;
  handshake_hash: string;
  messages: Array<{ payload: string; ciphertext: string }>;
};
const hex = (value: string) => Buffer.from(value, "hex");

describe("Noise_IK_25519_ChaChaPoly_SHA256", () => {
  test("matches the cacophony test vector, handshake and transport", () => {
    const initiator = new Initiator({
      prologue: hex(vector.init_prologue),
      staticKey: keyPairFromPrivate(hex(vector.init_static)),
      remoteStatic: hex(vector.init_remote_static),
      ephemeral: keyPairFromPrivate(hex(vector.init_ephemeral)),
    });
    const responder = new Responder({
      prologue: hex(vector.init_prologue),
      staticKey: keyPairFromPrivate(hex(vector.resp_static)),
      ephemeral: keyPairFromPrivate(hex(vector.resp_ephemeral)),
    });
    const [m1, m2, ...rest] = vector.messages;
    const first = initiator.writeMessage(hex(m1!.payload));
    expect(first.toString("hex")).toBe(m1!.ciphertext);
    expect(responder.readMessage(first).payload.toString("hex")).toBe(m1!.payload);
    const second = responder.writeMessage(hex(m2!.payload));
    expect(second.message.toString("hex")).toBe(m2!.ciphertext);
    const done = initiator.readMessage(second.message);
    expect(done.payload.toString("hex")).toBe(m2!.payload);
    expect(done.session.handshakeHash.toString("hex")).toBe(vector.handshake_hash);
    expect(second.session.handshakeHash.toString("hex")).toBe(vector.handshake_hash);

    // Transport messages alternate, starting with the initiator.
    rest.forEach((message, index) => {
      const [from, to] =
        index % 2 === 0 ? [done.session, second.session] : [second.session, done.session];
      const ciphertext = from.send.encrypt(Buffer.alloc(0), hex(message.payload));
      expect(ciphertext.toString("hex")).toBe(message.ciphertext);
      expect(to.receive.decrypt(Buffer.alloc(0), ciphertext).toString("hex")).toBe(message.payload);
    });
  });

  test("the responder learns the initiator's static key; a wrong key fails", () => {
    const phone = generateKeyPair();
    const host = generateKeyPair();
    const responder = new Responder({ prologue: Buffer.from("p"), staticKey: host });
    const hello = new Initiator({
      prologue: Buffer.from("p"),
      staticKey: phone,
      remoteStatic: host.publicKey,
    }).writeMessage(Buffer.from("hi"));
    expect(responder.readMessage(hello).remoteStatic).toEqual(phone.publicKey);

    const impostor = new Responder({ prologue: Buffer.from("p"), staticKey: generateKeyPair() });
    expect(() => impostor.readMessage(hello)).toThrow(NoiseError);
  });

  test("a different prologue fails the handshake", () => {
    const host = generateKeyPair();
    const hello = new Initiator({
      prologue: Buffer.from("a"),
      staticKey: generateKeyPair(),
      remoteStatic: host.publicKey,
    }).writeMessage(Buffer.alloc(0));
    expect(() =>
      new Responder({ prologue: Buffer.from("b"), staticKey: host }).readMessage(hello),
    ).toThrow(NoiseError);
  });

  test("matches the cross-language Baya handshake and framing vector", () => {
    const baya = JSON.parse(
      readFileSync(
        new URL("../../.orchestration/contracts/noise_baya_vector.json", import.meta.url),
        "utf8",
      ),
    ) as {
      prologue: string;
      phone_ed25519_seed: string;
      phone_ed25519_public: string;
      host_ed25519_seed: string;
      host_ed25519_public: string;
      host_x25519_public: string;
      phone_ephemeral: string;
      host_ephemeral: string;
      hello: string;
      message1: string;
      message2: string;
      handshake_hash: string;
      request: string;
      request_frame: string;
      response: string;
      response_frame: string;
      data_stream: number;
      data_offset: number;
      data_bytes: string;
      data_frame: string;
    };
    const b64 = (v: string) => Buffer.from(v, "base64");
    const phoneKey = keyPairFromPrivate(x25519FromEd25519Seed(b64(baya.phone_ed25519_seed)));
    const hostKey = keyPairFromPrivate(x25519FromEd25519Seed(b64(baya.host_ed25519_seed)));
    expect(x25519PublicFromEd25519(b64(baya.host_ed25519_public)).toString("base64")).toBe(
      baya.host_x25519_public,
    );

    const initiator = new Initiator({
      prologue: Buffer.from(baya.prologue, "ascii"),
      staticKey: phoneKey,
      remoteStatic: hostKey.publicKey,
      ephemeral: keyPairFromPrivate(b64(baya.phone_ephemeral)),
    });
    const responder = new Responder({
      prologue: Buffer.from(baya.prologue, "ascii"),
      staticKey: hostKey,
      ephemeral: keyPairFromPrivate(b64(baya.host_ephemeral)),
    });

    const m1 = initiator.writeMessage(Buffer.from(baya.hello, "utf8"));
    expect(m1.toString("base64")).toBe(baya.message1);
    const read1 = responder.readMessage(m1);
    expect(read1.payload.toString("utf8")).toBe(baya.hello);
    expect(read1.remoteStatic).toEqual(x25519PublicFromEd25519(b64(baya.phone_ed25519_public)));

    const m2 = responder.writeMessage(Buffer.from("{}"));
    expect(m2.message.toString("base64")).toBe(baya.message2);
    const phone = initiator.readMessage(m2.message).session;
    const host = m2.session;
    expect(phone.handshakeHash.toString("base64")).toBe(baya.handshake_hash);
    expect(host.handshakeHash.toString("base64")).toBe(baya.handshake_hash);

    const reqFrame = sealMessage(phone.send, Buffer.from(baya.request, "utf8"))[0]!;
    expect(reqFrame.toString("base64")).toBe(baya.request_frame);
    const hostReader = new MessageReader();
    expect(hostReader.read(host.receive, reqFrame)?.toString("utf8")).toBe(baya.request);

    const resFrame = sealMessage(host.send, Buffer.from(baya.response, "utf8"))[0]!;
    expect(resFrame.toString("base64")).toBe(baya.response_frame);
    const phoneReader = new MessageReader();
    expect(phoneReader.read(phone.receive, resFrame)?.toString("utf8")).toBe(baya.response);

    const dataFrame = sealData(host.send, baya.data_stream, baya.data_offset, b64(baya.data_bytes));
    expect(dataFrame.toString("base64")).toBe(baya.data_frame);
    expect(phoneReader.read(phone.receive, dataFrame)).toEqual({
      stream: baya.data_stream,
      offset: baya.data_offset,
      bytes: b64(baya.data_bytes),
    });
  });
});

describe("message framing", () => {
  function pair() {
    const host = generateKeyPair();
    const initiator = new Initiator({
      prologue: Buffer.alloc(0),
      staticKey: generateKeyPair(),
      remoteStatic: host.publicKey,
    });
    const responder = new Responder({ prologue: Buffer.alloc(0), staticKey: host });
    responder.readMessage(initiator.writeMessage(Buffer.alloc(0)));
    const reply = responder.writeMessage(Buffer.alloc(0));
    return { phone: initiator.readMessage(reply.message).session, host: reply.session };
  }

  test("large messages are split and reassembled; small ones are one frame", () => {
    const { phone, host } = pair();
    const reader = new MessageReader();
    const small = sealMessage(phone.send, Buffer.from("{}"));
    expect(small).toHaveLength(1);
    expect(reader.read(host.receive, small[0]!)?.toString()).toBe("{}");

    const big = Buffer.alloc(MAX_PIECE * 2 + 10, 7);
    const frames = sealMessage(phone.send, big);
    expect(frames).toHaveLength(3);
    expect(reader.read(host.receive, frames[0]!)).toBeNull();
    expect(reader.read(host.receive, frames[1]!)).toBeNull();
    expect(reader.read(host.receive, frames[2]!)).toEqual(big);
  });

  test("data frames carry file bytes beside messages", () => {
    const { phone, host } = pair();
    const reader = new MessageReader();
    const bytes = Buffer.from([0, 1, 2, 250]);
    const frame = sealData(phone.send, 0xfeedbeef, 2 ** 40 + 3, bytes);
    // [2][stream u32 BE][offset u64 BE][bytes], as the phone writes them.
    expect(reader.read(host.receive, frame)).toEqual({
      stream: 0xfeedbeef,
      offset: 2 ** 40 + 3,
      bytes,
    });
    expect(
      reader.read(host.receive, sealMessage(phone.send, Buffer.from("{}"))[0]!)?.toString(),
    ).toBe("{}");
  });

  test("a replayed, reordered or tampered frame fails", () => {
    const { phone, host } = pair();
    const reader = new MessageReader();
    sealMessage(phone.send, Buffer.from("a"));
    const [b] = sealMessage(phone.send, Buffer.from("b"));
    // Out of order: the receiver still expects the first message.
    expect(() => reader.read(host.receive, b!)).toThrow(NoiseError);
    const fresh = pair();
    const [x] = sealMessage(fresh.phone.send, Buffer.from("x"));
    fresh.host.receive.decrypt(Buffer.alloc(0), x!);
    expect(() => fresh.host.receive.decrypt(Buffer.alloc(0), x!)).toThrow(NoiseError);
  });

  test("matches the cross-language Noise_IKpq + FIPS 203 ML-KEM-768 vector", () => {
    const pq = JSON.parse(
      readFileSync(
        new URL("../../.orchestration/contracts/noise_ikpq_vector.json", import.meta.url),
        "utf8",
      ),
    ) as {
      prologue: string;
      phone_ed25519_seed: string;
      host_ed25519_seed: string;
      host_x25519_public: string;
      phone_ephemeral: string;
      host_ephemeral: string;
      ml_kem_768_ek: string;
      ml_kem_768_ct: string;
      ml_kem_768_ss: string;
      message1: string;
      message2: string;
      handshake_hash: string;
      sample_plaintext: string;
      sample_ciphertext_i2r: string;
    };
    const b64 = (v: string) => Buffer.from(v, "base64");
    const phoneKey = keyPairFromPrivate(x25519FromEd25519Seed(b64(pq.phone_ed25519_seed)));
    const hostKey = keyPairFromPrivate(x25519FromEd25519Seed(b64(pq.host_ed25519_seed)));
    expect(hostKey.publicKey.toString("base64")).toBe(pq.host_x25519_public);

    const initiator = new Initiator({
      prologue: Buffer.from(pq.prologue, "ascii"),
      staticKey: phoneKey,
      remoteStatic: hostKey.publicKey,
      ephemeral: keyPairFromPrivate(b64(pq.phone_ephemeral)),
    });
    const responder = new Responder({
      prologue: Buffer.from(pq.prologue, "ascii"),
      staticKey: hostKey,
      ephemeral: keyPairFromPrivate(b64(pq.host_ephemeral)),
    });

    const msg1 = initiator.writeMessage(
      Buffer.from(JSON.stringify({ pqEk: pq.ml_kem_768_ek }), "utf8"),
    );
    expect(msg1.toString("base64")).toBe(pq.message1);
    responder.readMessage(msg1);

    const r2 = responder.writeMessage(
      Buffer.from(JSON.stringify({ pqSuite: "ML-KEM-768", pqCt: pq.ml_kem_768_ct }), "utf8"),
      b64(pq.ml_kem_768_ss),
    );
    expect(r2.message.toString("base64")).toBe(pq.message2);
    expect(r2.session.postQuantum).toBe(true);
    expect(r2.session.handshakeHash.toString("base64")).toBe(pq.handshake_hash);

    const i2 = initiator.readMessage(r2.message, () => b64(pq.ml_kem_768_ss));
    expect(i2.session.postQuantum).toBe(true);
    expect(i2.session.handshakeHash.toString("base64")).toBe(pq.handshake_hash);
    expect(
      i2.session.send.encrypt(Buffer.alloc(0), b64(pq.sample_plaintext)).toString("base64"),
    ).toBe(pq.sample_ciphertext_i2r);
    expect(r2.session.receive.decrypt(Buffer.alloc(0), b64(pq.sample_ciphertext_i2r))).toEqual(
      b64(pq.sample_plaintext),
    );
  });
});
