import { describe, expect, it } from "vitest";
import { formatBytes, formatEta, formatSpeed } from "./lib/accel-shared";
import { SPEED_LIMIT_OPTIONS } from "./lib/speed-limit";

describe("v1.2.0 frontend smoke", () => {
  it("formats transfer values", () => {
    expect(formatBytes(1024)).toBe("1.0 KB");
    expect(formatSpeed(1024 * 1024)).toBe("1.0 MB/s");
    expect(formatEta(65)).toBe("1:05");
  });

  it("keeps speed limit options available", () => {
    expect(SPEED_LIMIT_OPTIONS.length).toBeGreaterThan(1);
  });
});
