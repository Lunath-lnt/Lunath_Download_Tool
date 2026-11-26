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

/** 限速单位。UI 为「数字输入框 + 单位下拉」，可输入任意数值。 */
export const SPEED_LIMIT_UNITS = ["KB", "MB"] as const;
export type SpeedLimitUnit = (typeof SPEED_LIMIT_UNITS)[number];

/** 1 KB/s 对应的字节数（与界面显示一致，按 1024 进制）。 */
export const KB = 1024;
export const MB = 1024 * 1024;

/** 上限：100 GB/s，防止误输入天文数字把 token 桶计算撑爆。 */
const MAX_BPS = 100 * 1024 * 1024 * 1024;

/** 数值 + 单位 → bytes/sec。 */
export function toBps(value: number, unit: SpeedLimitUnit): number {
  if (!Number.isFinite(value) || value <= 0) return 0;
  const bps = Math.round(value * (unit === "MB" ? MB : KB));
  return Math.min(Math.max(bps, KB), MAX_BPS);
}

/**
 * 把 bps 拆成 {value, unit} 供输入框回显。
 * 能整除 MB 时用 MB（1536 KB → 1.5 MB），否则用 KB 并取整。
 */
export function fromBps(bps: number): { value: string; unit: SpeedLimitUnit } {
  if (!Number.isFinite(bps) || bps <= 0) return { value: "0", unit: "MB" };
  if (bps % MB === 0) return { value: String(bps / MB), unit: "MB" };
  if (bps % KB === 0) return { value: String(bps / KB), unit: "KB" };
  return { value: (bps / MB).toFixed(2), unit: "MB" };
}

/** 清洗持久化值：任意正整数都合法（v1.3.0 起不再限定固定档位）。 */
export function sanitizeSpeedLimit(value: unknown): number {
  const n = typeof value === "number" ? value : Number(value);
  if (!Number.isFinite(n) || n <= 0) return 0;
  return Math.min(Math.max(Math.round(n), KB), MAX_BPS);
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
let speedLimitQueue: Promise<void> = Promise.resolve();

export function saveSpeedLimit(bps: number): Promise<void> {
  const safe = sanitizeSpeedLimit(bps);
  const result = speedLimitQueue.then(async () => {
    await saveSetting(SPEED_LIMIT_KEY, safe);
    // 只有落盘成功才推引擎；任一步失败都向上抛，由设置页回滚 UI 并提示。
    await invoke("accel_set_speed_limit", { limitBps: safe });
  });
  speedLimitQueue = result.then(() => undefined, () => undefined);
  return result;
}

/** 启动时把保存的限速推给引擎（引擎侧默认不限速，不恢复就等于设置失效）。 */
export async function applySpeedLimitOnStartup(): Promise<void> {
  const result = speedLimitQueue.then(async () => {
    const bps = await loadSpeedLimit();
    await invoke("accel_set_speed_limit", { limitBps: bps });
  });
  speedLimitQueue = result.then(() => undefined, () => undefined);
  await result.catch(() => {});
}
