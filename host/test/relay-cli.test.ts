import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { runRelayConfig } from "../src/cli/relay.ts";
import { readRelayUrl } from "../src/transport/udp_relay.ts";

describe("baya relay config CLI", () => {
  const dirs: string[] = [];
  const origEnv = process.env["BAYA_RELAY_URL"];

  afterEach(() => {
    if (origEnv === undefined) {
      delete process.env["BAYA_RELAY_URL"];
    } else {
      process.env["BAYA_RELAY_URL"] = origEnv;
    }
    for (const dir of dirs.splice(0)) {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  function makeHome(): string {
    const dir = mkdtempSync(join(tmpdir(), "baya-relay-cli-"));
    dirs.push(dir);
    return dir;
  }

  it("sets, inspects, and clears the configured UDP relay URL", () => {
    delete process.env["BAYA_RELAY_URL"];
    const home = makeHome();

    expect(runRelayConfig("status", undefined, home)).toEqual({
      action: "status",
      url: null,
      source: null,
    });

    const setResult = runRelayConfig("set", "relay.example.com:7482", home);
    expect(setResult).toEqual({
      action: "set",
      url: "baya-relay://relay.example.com:7482",
      source: "file",
    });
    expect(readRelayUrl(home)).toBe("baya-relay://relay.example.com:7482");

    expect(runRelayConfig("status", undefined, home)).toEqual({
      action: "status",
      url: "baya-relay://relay.example.com:7482",
      source: "file",
    });

    const clearResult = runRelayConfig("off", undefined, home);
    expect(clearResult).toEqual({
      action: "clear",
      url: null,
      source: null,
    });
    expect(readRelayUrl(home)).toBeNull();
  });

  it("normalizes udp:// and baya-relay:// schemes and rejects invalid endpoints", () => {
    delete process.env["BAYA_RELAY_URL"];
    const home = makeHome();

    expect(runRelayConfig("set", "udp://198.51.100.10:9000", home).url).toBe(
      "baya-relay://198.51.100.10:9000",
    );
    expect(runRelayConfig("clear", undefined, home).url).toBeNull();
    expect(() => runRelayConfig("set", undefined, home)).toThrow(/Pass a relay host:port/);
    expect(() => runRelayConfig("set", ":99999", home)).toThrow(/Pass a relay host:port/);
    expect(() => runRelayConfig("bogus", undefined, home)).toThrow(/Unknown relay subcommand/);
  });

  it("reports BAYA_RELAY_URL override in status", () => {
    const home = makeHome();
    process.env["BAYA_RELAY_URL"] = "203.0.113.5:7482";
    expect(runRelayConfig("status", undefined, home)).toEqual({
      action: "status",
      url: "baya-relay://203.0.113.5:7482",
      source: "env",
    });
  });
});
