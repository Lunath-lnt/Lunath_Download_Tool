/**
 * 下载器「最大并发分段」的持久化。
 *
 * 用客户端共享的 settings.json（LazyStore）保存，跨页面、跨重启都能记住。
 *
 * 关键点：0 表示「自动」（引擎按文件大小自适应），但用户也可以主动选 0。
 * 所以除了数值本身，还要单独记一个布尔位表示「用户是否手动设置过」，
 * 否则「自动」和「用户选的 0」会被混为一谈，恢复时行为就不对了。
 */

import { loadSetting, saveSetting } from "@/lib/settings-persist";

/** 存储键：用户选的分段数（0 = 自动）。 */
export const ACCEL_THREADS_KEY = "accel_max_segments";
/** 存储键：用户是否手动设置过（布尔）。 */
export const ACCEL_THREADS_MANUAL_KEY = "accel_max_segments_manual";

/** 可选的线程档位。0 = 自动（自动档上限 64，与全局上限一致），手动档最高 64。 */
export const ACCEL_THREAD_OPTIONS = [0, 1, 2, 4, 8, 16, 24, 32, 64] as const;

/** 线程档位的默认值（自动）。 */
export const ACCEL_THREADS_DEFAULT = 0;

/**
 * 保存下来的线程设置。
 *
 * manual=false → 从没手动改过，下拉框回到「自动」；
 * manual=true  → 用户定过的值（可能是 0，即用户主动选了自动）。
 */
export interface AccelThreadsSetting {
  /** 分段数（0 = 自动）。 */
  value: number;
  /** 用户是否手动设置过。 */
  manual: boolean;
}

/** 把任意读到的值夹到合法档位上（脏数据/越界都归到自动）。 */
export function sanitizeThreadValue(value: unknown): number {
  const n = typeof value === "number" ? value : Number(value);
  if (!Number.isFinite(n)) return ACCEL_THREADS_DEFAULT;
  const rounded = Math.round(n);
  const hit = ACCEL_THREAD_OPTIONS.find((o) => o === rounded);
  return hit === undefined ? ACCEL_THREADS_DEFAULT : hit;
}

/**
 * 读取线程设置。
 *
 * 读取失败（非 Tauri 环境/文件损坏）时回到默认的「自动」，不影响页面可用。
 */
export async function loadAccelThreads(): Promise<AccelThreadsSetting> {
  try {
    const [value, manual] = await Promise.all([
      loadSetting<unknown>(ACCEL_THREADS_KEY),
      loadSetting<unknown>(ACCEL_THREADS_MANUAL_KEY),
    ]);
    // 没有「手动设置过」的标记时，一律当作自动（不猜用户意图）
    if (manual !== true) {
      return { value: ACCEL_THREADS_DEFAULT, manual: false };
    }
    return { value: sanitizeThreadValue(value), manual: true };
  } catch {
    return { value: ACCEL_THREADS_DEFAULT, manual: false };
  }
}

/**
 * 记住用户选的线程数。
 *
 * 任何一次手动选择都会把 manual 置为 true —— 包括用户主动选回「自动」，
 * 这样下次进来仍然停在他选的那一档，而不是偷偷回到别的值。
 */
export async function saveAccelThreads(value: number): Promise<void> {
  const safe = sanitizeThreadValue(value);
  try {
    await saveSetting(ACCEL_THREADS_KEY, safe);
    await saveSetting(ACCEL_THREADS_MANUAL_KEY, true);
  } catch {
    // 存不上不影响本次下载，只是下次不记住
  }
}
