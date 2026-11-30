import { mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { defineConfig } from "vitest/config";

// Tests keep Baya's state in a folder of their own: never the real
// ~/.baya, whose control file a running host's restart depends on.
export default defineConfig({
  test: {
    env: { BAYA_HOME: mkdtempSync(join(tmpdir(), "baya-test-")) },
  },
});
