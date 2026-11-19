import { invoke } from "@tauri-apps/api/core";

/** 统一设置持久化：走 Rust 按 key 合并写入，避免 LazyStore 全量 save 覆盖其它设置。 */
export async function saveSetting<T>(key: string, value: T): Promise<void> {
  await invoke("set_setting_value", { key, value });
}

export async function loadSetting<T>(key: string): Promise<T | null> {
  return await invoke<T | null>("get_setting_value", { key });
}
