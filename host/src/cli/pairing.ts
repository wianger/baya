import { hostname } from "node:os";
import { controlCall } from "../control/client.ts";
import type { HostStatus } from "../control/protocol.ts";
import { buildQRUri, displayQR } from "../pairing/qr.ts";
import { getOrCreateEd25519Keypair, listPeers, removePeers } from "../pairing/storage.ts";
import { type PendingPairToken, readPendingPairToken } from "../pairing/token_store.ts";
import {
  directEndpoint,
  hostLabel,
  tailnetPairPort,
  tailnetSelf,
} from "../tailnet/pairing_server.ts";
import { discoverCandidateEndpoints } from "../transport/tunnel.ts";
import { readRelayUrl } from "../transport/udp_relay.ts";
import { booleanFlag, type ParsedArgs, stringFlag } from "./args.ts";
import { bold, dim, duration, green, hint, ok, out, table, warn } from "./ui.ts";

export const LABEL_NAMES = {
  windows: "Windows",
  wsl: "WSL",
  linux: "Linux",
  macos: "macOS",
} as const;

export type PairInvite = PendingPairToken;

type Device = Awaited<ReturnType<typeof listPeers>>[number] & { connected?: boolean };

function json(args: ParsedArgs): boolean {
  return booleanFlag(args, "json");
}

function printJson(value: unknown): void {
  process.stdout.write(`${JSON.stringify(value, null, 2)}\n`);
}

/** A pairing code naming where the phone reaches this host. */
export async function pairingUri(invite: PairInvite): Promise<string> {
  const identity = await getOrCreateEd25519Keypair();
  const label = hostLabel();
  const self = await tailnetSelf();
  const tailnet = self ? await directEndpoint(self, label) : null;
  const candidates = discoverCandidateEndpoints({
    tailnetEndpoint: tailnet,
    localPort: tailnetPairPort(label),
    label,
  });
  const endpoint =
    tailnet ??
    candidates.find((url) => url.startsWith("https://")) ??
    candidates.find((url) => url.startsWith("http://")) ??
    null;
  if (!endpoint)
    throw new Error("Phones can't reach this host yet. Run `baya doctor` or `baya tunnel`.");
  const name = `${hostname()} (${LABEL_NAMES[label]})`;
  return buildQRUri({
    token: invite.token,
    publicKey: identity.publicKey,
    name,
    endpoint,
    relayUrl: readRelayUrl(),
  });
}

/**
 * The URI a phone pairing by tailnet name gets: only while the computer's
 * user has an open pairing window (`baya pair`, or a fresh first run). The
 * HTTP route used to mint tokens on demand, which made a spoofable loopback
 * header the only thing between another local account and a paired phone.
 */
export async function pairingUriFromWindow(): Promise<string> {
  const pending = readPendingPairToken();
  if (!pending || pending.consumed_at !== null || Date.now() > pending.expires_at) {
    throw new Error("Run `baya pair` on the computer, then try again.");
  }
  return pairingUri(pending);
}

export async function printPairingCode(invite: PairInvite): Promise<void> {
  const uri = await pairingUri(invite);
  displayQR(uri);
  const minutes = Math.max(1, Math.round((invite.expires_at - Date.now()) / 60_000));
  out(dim(`Valid for ${minutes} min, once. Can't scan? Paste this in the app:`), dim(uri));
}

export async function pairCommand(
  args: ParsedArgs,
  startBackground: () => Promise<HostStatus>,
): Promise<void> {
  await startBackground();
  const ttlValue = stringFlag(args, "ttl");
  const ttlSeconds = ttlValue === undefined ? undefined : Number(ttlValue);
  if (
    ttlSeconds !== undefined &&
    (!Number.isFinite(ttlSeconds) || ttlSeconds < 10 || ttlSeconds > 600)
  ) {
    throw new Error("--ttl must be between 10 and 600 seconds.");
  }
  const invite = await controlCall<PairInvite>(
    "pair",
    ttlSeconds === undefined ? {} : { ttl_ms: Math.floor(ttlSeconds * 1000) },
  );
  if (json(args)) return printJson({ ...invite, uri: await pairingUri(invite) });
  out("Open the Baya app and scan this code:");
  await printPairingCode(invite);
}

export async function devicesCommand(
  args: ParsedArgs,
  hostStatus: () => Promise<HostStatus | null>,
): Promise<void> {
  const peers: Device[] = (await hostStatus())
    ? (await controlCall<{ devices: Device[] }>("devices", {})).devices
    : await listPeers();
  if (json(args)) return printJson({ devices: peers });
  if (peers.length === 0) return out(warn("No phone paired"), hint("baya pair"));
  out(
    ...table(
      peers.map((peer) => [
        bold(peer.name),
        dim(peer.remote_epk.slice(0, 10)),
        peer.connected
          ? green("connected")
          : peer.last_seen
            ? dim(`seen ${duration(Date.now() - Date.parse(peer.last_seen))} ago`)
            : dim("last seen unknown"),
        dim(`paired ${new Date(peer.paired_at).toLocaleDateString()}`),
      ]),
    ),
  );
  if (peers.length > 1)
    out(hint("baya unpair <name or key prefix>  removes one you no longer use"));
}

export async function unpairCommand(
  args: ParsedArgs,
  hostStatus: () => Promise<HostStatus | null>,
): Promise<void> {
  const query = args.positionals[0];
  if (!query) throw new Error("Which phone? Pass its name or key prefix (see `baya devices`).");
  const removed = (await hostStatus())
    ? (await controlCall<{ removed: Awaited<ReturnType<typeof removePeers>> }>("unpair", { query }))
        .removed
    : await removePeers(query);
  if (removed.length === 0) throw new Error(`No paired phone matches "${query}".`);
  if (json(args)) return printJson({ removed });
  for (const peer of removed) {
    out(ok(`Unpaired ${bold(peer.name)}; it can no longer reach this computer.`));
  }
}
