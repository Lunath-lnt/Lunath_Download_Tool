/**
 * 全局限速（NDM 式）的持久化与设置 UI 数据层。
 *
 * 引擎侧有一个全局 token bucket（Rust 的 LIMITER），对所有并发任务生效。
 * 前端只负责：
 * - 把用户选的档位存进 settings.json（accel_speed_limit_bps）
 * - 启动/改设置时把值推给引擎（accel_set_speed_limit）
 * - 回显当前生效值（accel_get_speed_limit）
 */

import { invoke } from "@tauri-apps/api/core";
import { loadSetting, saveSetting } from "@/lib/settings-persist";

/** settings.json 键：全局限速（bytes/sec，0 = 不限速）。 */
export const SPEED_LIMIT_KEY = "accel_speed_limit_bps";

/** 可选档位（bytes/sec）。0 = 不限速。 */
export const SPEED_LIMIT_OPTIONS: { bps: number; labelKey: string }[] = [
  { bps: 0, labelKey: "speedLimit.unlimited" },
  { bps: 64 * 1024, labelKey: "speedLimit.k64" },
  { bps: 128 * 1024, labelKey: "speedLimit.k128" },
  { bps: 256 * 1024, labelKey: "speedLimit.k256" },
  { bps: 512 * 1024, labelKey: "speedLimit.k512" },
  { bps: 1024 * 1024, labelKey: "speedLimit.m1" },
  { bps: 2 * 1024 * 1024, labelKey: "speedLimit.m2" },
  { bps: 5 * 1024 * 1024, labelKey: "speedLimit.m5" },
  { bps: 10 * 1024 * 1024, labelKey: "speedLimit.m10" },
];

/** 把任意读到的值夹到合法档位上（脏数据/越界都归到不限速）。 */
export function sanitizeSpeedLimit(value: unknown): number {
  const n = typeof value === "number" ? value : Number(value);
  if (!Number.isFinite(n) || n <= 0) return 0;
  const hit = SPEED_LIMIT_OPTIONS.find((o) => o.bps === Math.round(n));
  return hit ? hit.bps : 0;
}

/** 读取已保存的限速档位。 */
export async function loadSpeedLimit(): Promise<number> {
  try {
    const v = await loadSetting<unknown>(SPEED_LIMIT_KEY);
    return sanitizeSpeedLimit(v);
  } catch {
    return 0;
  }
}

/**
 * 保存限速档位并立即推给引擎。
 *
 * 先写盘再推引擎：写盘失败就当没改，避免"界面上显示限速、实际没限"。
 */
export async function saveSpeedLimit(bps: number): Promise<void> {
  const safe = sanitizeSpeedLimit(bps);
  try {
    await saveSetting(SPEED_LIMIT_KEY, safe);
  } catch (e) {
    console.error("保存限速设置失败:", e);
  }
  await invoke("accel_set_speed_limit", { limitBps: safe }).catch((e) => {
    console.error("设置限速失败:", e);
  });
}

/** 启动时把保存的限速推给引擎（引擎侧默认不限速，不恢复就等于设置失效）。 */
export async function applySpeedLimitOnStartup(): Promise<void> {
  const bps = await loadSpeedLimit();
  await invoke("accel_set_speed_limit", { limitBps: bps }).catch(() => {});
}
