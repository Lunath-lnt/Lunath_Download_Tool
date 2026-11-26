import { beforeEach, describe, expect, it, vi } from "vitest";

const mocks = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: mocks.invoke }));

import {
  ACCEL_THREADS_KEY,
  ACCEL_THREADS_MANUAL_KEY,
  loadAccelThreads,
  saveAccelThreads,
} from "./accel-threads";
import { loadSetting, saveSetting, saveSettings } from "./settings-persist";
import { SPEED_LIMIT_KEY, saveSpeedLimit } from "./speed-limit";

beforeEach(() => {
  mocks.invoke.mockReset();
});

describe("settings persistence", () => {
  it("saves related keys in one atomic command", async () => {
    mocks.invoke.mockResolvedValue(undefined);
    await saveSettings({ threads: 24, manual: true });
    expect(mocks.invoke).toHaveBeenCalledTimes(1);
    expect(mocks.invoke).toHaveBeenCalledWith("set_setting_values", {
      values: { threads: 24, manual: true },
    });
  });

  it("propagates write failures instead of reporting success", async () => {
    mocks.invoke.mockRejectedValue(new Error("disk full"));
    await expect(saveSetting("exit_behavior", "tray")).rejects.toThrow("disk full");
    await expect(saveSettings({ theme: "dark" })).rejects.toThrow("disk full");
  });

  it("loads a single setting by key", async () => {
    mocks.invoke.mockResolvedValue("ask");
    await expect(loadSetting("exit_behavior")).resolves.toBe("ask");
    expect(mocks.invoke).toHaveBeenCalledWith("get_setting_value", { key: "exit_behavior" });
  });

  it("propagates read failures instead of treating them as missing settings", async () => {
    mocks.invoke.mockRejectedValue(new Error("settings.json corrupted"));
    await expect(loadSetting("exit_behavior")).rejects.toThrow("settings.json corrupted");
  });

  it("serializes writes so an older request cannot finish last", async () => {
    let releaseFirst!: () => void;
    const firstWrite = new Promise<void>((resolve) => { releaseFirst = resolve; });
    mocks.invoke
      .mockImplementationOnce(() => firstWrite)
      .mockResolvedValue(undefined);
    const first = saveSetting("exit_behavior", "tray");
    const second = saveSetting("exit_behavior", "close");
    await Promise.resolve();
    expect(mocks.invoke).toHaveBeenCalledTimes(1);
    releaseFirst();
    await Promise.all([first, second]);
    expect(mocks.invoke.mock.calls.map(([, args]) => args.value)).toEqual(["tray", "close"]);
  });

  it("continues queued writes after a previous write fails", async () => {
    mocks.invoke
      .mockRejectedValueOnce(new Error("disk full"))
      .mockResolvedValue(undefined);
    const first = saveSetting("theme-mode", "dark");
    const second = saveSetting("theme-mode", "light");
    await expect(first).rejects.toThrow("disk full");
    await expect(second).resolves.toBeUndefined();
    expect(mocks.invoke).toHaveBeenCalledTimes(2);
  });
});

describe("download configuration persistence", () => {
  it("saves thread count and manual marker together", async () => {
    mocks.invoke.mockResolvedValue(undefined);
    await saveAccelThreads(24);
    expect(mocks.invoke).toHaveBeenCalledTimes(1);
    expect(mocks.invoke).toHaveBeenCalledWith("set_setting_values", {
      values: {
        [ACCEL_THREADS_KEY]: 24,
        [ACCEL_THREADS_MANUAL_KEY]: true,
      },
    });
  });

  it("restores manually selected automatic mode and rejects invalid values", async () => {
    mocks.invoke.mockImplementation(async (command: string, args: { key: string }) => {
      if (command === "get_setting_value" && args.key === ACCEL_THREADS_KEY) return 0;
      if (command === "get_setting_value" && args.key === ACCEL_THREADS_MANUAL_KEY) return true;
      return null;
    });
    await expect(loadAccelThreads()).resolves.toEqual({ value: 0, manual: true });

    mocks.invoke.mockImplementation(async (_command: string, args: { key: string }) =>
      args.key === ACCEL_THREADS_KEY ? 7 : true,
    );
    await expect(loadAccelThreads()).resolves.toEqual({ value: 0, manual: true });
  });

  it("does not push a speed limit to the engine when persistence fails", async () => {
    mocks.invoke.mockRejectedValue(new Error("read-only settings"));
    await expect(saveSpeedLimit(2048)).rejects.toThrow("read-only settings");
    expect(mocks.invoke).toHaveBeenCalledTimes(1);
    expect(mocks.invoke).toHaveBeenCalledWith("set_setting_value", {
      key: SPEED_LIMIT_KEY,
      value: 2048,
    });
  });

  it("pushes the speed limit only after it is saved", async () => {
    mocks.invoke.mockResolvedValue(undefined);
    await saveSpeedLimit(2048);
    expect(mocks.invoke.mock.calls.map(([command]) => command)).toEqual([
      "set_setting_value",
      "accel_set_speed_limit",
    ]);
    expect(mocks.invoke).toHaveBeenLastCalledWith("accel_set_speed_limit", { limitBps: 2048 });
  });

  it("keeps consecutive speed-limit saves and engine pushes in order", async () => {
    let releaseFirst!: () => void;
    const firstWrite = new Promise<void>((resolve) => { releaseFirst = resolve; });
    mocks.invoke
      .mockImplementationOnce(() => firstWrite)
      .mockResolvedValue(undefined);
    const first = saveSpeedLimit(2048);
    const second = saveSpeedLimit(4096);
    await vi.waitFor(() => expect(mocks.invoke).toHaveBeenCalledTimes(1));
    releaseFirst();
    await Promise.all([first, second]);
    expect(mocks.invoke.mock.calls.map(([command, args]) => [command, args.limitBps])).toEqual([
      ["set_setting_value", undefined],
      ["accel_set_speed_limit", 2048],
      ["set_setting_value", undefined],
      ["accel_set_speed_limit", 4096],
    ]);
  });
});
