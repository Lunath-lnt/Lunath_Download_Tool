import { invoke } from "@tauri-apps/api/core";

let writeQueue: Promise<void> = Promise.resolve();

export function enqueueSettingWrite<T>(write: () => Promise<T>): Promise<T> {
  const result = writeQueue.then(write);
  writeQueue = result.then(() => undefined, () => undefined);
  return result;
}

/** 一次原子保存多个 key，关联设置不会只落盘一半。 */
export function saveSettings(values: Record<string, unknown>): Promise<void> {
  return enqueueSettingWrite(() => invoke("set_setting_values", { values }));
}

/** 统一设置持久化：按调用顺序串行写入，避免连续操作时旧值最后落盘。 */
export function saveSetting<T>(key: string, value: T): Promise<T> {
  return enqueueSettingWrite(() => invoke<T>("set_setting_value", { key, value }));
}

export async function loadSetting<T>(key: string): Promise<T | null> {
  return await invoke<T | null>("get_setting_value", { key });
}
