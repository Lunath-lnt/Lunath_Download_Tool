import { describe, expect, it } from "vitest";
import { formatBytes, formatEta, formatSpeed } from "./lib/accel-shared";
import { fromBps, toBps } from "./lib/speed-limit";

describe("v1.3.0 frontend smoke", () => {
  it("formats transfer values", () => {
    expect(formatBytes(1024)).toBe("1.0 KB");
    expect(formatSpeed(1024 * 1024)).toBe("1.0 MB/s");
    expect(formatEta(65)).toBe("1:05");
    // v1.3.0 限速：任意数值 + 单位往返
    expect(toBps(1.5, "MB")).toBe(Math.round(1.5 * 1024 * 1024));
    expect(toBps(512, "KB")).toBe(512 * 1024);
    expect(fromBps(2 * 1024 * 1024)).toEqual({ value: "2", unit: "MB" });
    expect(fromBps(512 * 1024)).toEqual({ value: "512", unit: "KB" });
  });

  it("accepts arbitrary speed limits", () => {
    expect(toBps(0, "MB")).toBe(0);
    expect(toBps(123, "KB")).toBe(123 * 1024);
    expect(toBps(1.25, "MB")).toBe(Math.round(1.25 * 1024 * 1024));
    expect(fromBps(0)).toEqual({ value: "0", unit: "MB" });
  });
});
