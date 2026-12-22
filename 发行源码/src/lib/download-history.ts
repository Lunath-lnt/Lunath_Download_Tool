/**
 * 下载器历史记录的前端数据层。
 *
 * 后端把已完成/已取消/失败的下载持久化在客户端数据目录，
 * 这里只负责取数、清洗和展示用的格式化，不直接碰磁盘。
 */

import { invoke } from "@tauri-apps/api/core";

/** 历史记录终态：completed=已完成，cancelled=已取消，failed=失败。 */
export type DownloadHistoryStatus = "completed" | "cancelled" | "failed";

/** 一条历史下载记录（字段与 Rust 侧 DownloadHistoryItem 对齐，camelCase）。 */
export interface DownloadHistoryItem {
  /** 任务 id（文件名）。 */
  id: string;
  /** 文件名。 */
  fileName: string;
  /** 来源 URL。 */
  url: string;
  /** 文件大小（字节；未知时为 0）。 */
  size: number;
  /** 耗时（秒）。 */
  elapsedSec: number;
  /** 完成时间（Unix 毫秒）。 */
  finishedAt: number;
  /** 终态。 */
  status: DownloadHistoryStatus;
  /** 保存目录（用于「打开所在文件夹」）。 */
  saveDir: string;
  /** 线程档位（0 = 自动）。旧记录缺省为 0。 */
  maxSegments?: number;
  /** 实际达到过的最大并发连接数。旧记录缺省为 0。 */
  peakConns?: number;
  /** 实际传输平均速度（bytes/s，不含探测/准备）。旧记录缺省为 0。 */
  avgBps?: number;
  /** 实际传输耗时（毫秒，不含探测/准备）。旧记录缺省为 0。 */
  elapsedMs?: number;
  protocol?: string;
  proxyLabel?: string;
  startedAt?: number;
  queueWaitMs?: number;
  resumeCount?: number;
}

/** 展示用历史列表条数上限（后端也会截断，这里再兜一层）。 */
export const HISTORY_DISPLAY_LIMIT = 200;

/**
 * 从 invoke 的返回值里挑出合法记录。
 *
 * 后端磁盘上的文件可能被外部改坏，这里逐条校验，坏的就当没有，
 * 不能因为一条脏数据让整个历史区渲染不出来。
 */
export function normalizeHistory(raw: unknown): DownloadHistoryItem[] {
  if (!Array.isArray(raw)) return [];
  const out: DownloadHistoryItem[] = [];
  for (const row of raw) {
    if (!row || typeof row !== "object") continue;
    const r = row as Record<string, unknown>;
    const id = typeof r.id === "string" ? r.id : "";
    const fileName = typeof r.fileName === "string" ? r.fileName : "";
    if (!id || !fileName) continue;
    const statusRaw = typeof r.status === "string" ? r.status : "";
    const status: DownloadHistoryStatus =
      statusRaw === "completed" || statusRaw === "cancelled" || statusRaw === "failed"
        ? statusRaw
        : "failed";
    out.push({
      id,
      fileName,
      url: typeof r.url === "string" ? r.url : "",
      size: toFiniteNumber(r.size),
      elapsedSec: Math.max(0, Math.round(toFiniteNumber(r.elapsedSec))),
      finishedAt: toFiniteNumber(r.finishedAt),
      status,
      saveDir: typeof r.saveDir === "string" ? r.saveDir : "",
      maxSegments: Math.max(0, Math.round(toFiniteNumber(r.maxSegments))),
      peakConns: Math.max(0, Math.round(toFiniteNumber(r.peakConns))),
      avgBps: Math.max(0, Math.round(toFiniteNumber(r.avgBps))),
      elapsedMs: Math.max(0, Math.round(toFiniteNumber(r.elapsedMs))),
      protocol: typeof r.protocol === "string" ? r.protocol : "",
      proxyLabel: typeof r.proxyLabel === "string" ? r.proxyLabel : "",
      startedAt: Math.max(0, Math.round(toFiniteNumber(r.startedAt))),
      queueWaitMs: Math.max(0, Math.round(toFiniteNumber(r.queueWaitMs))),
      resumeCount: Math.max(0, Math.round(toFiniteNumber(r.resumeCount))),
    });
  }
  return out;
}

/** 把任意值转成有限数字（脏数据/NaN 都归零）。 */
function toFiniteNumber(v: unknown): number {
  const n = typeof v === "number" ? v : Number(v);
  return Number.isFinite(n) ? n : 0;
}

/**
 * 读取历史记录。invoke 失败（后端未就绪等）时返回空列表，
 * 让页面显示友好的空态而不是报错。
 */
export async function fetchDownloadHistory(
  limit: number = HISTORY_DISPLAY_LIMIT
): Promise<DownloadHistoryItem[]> {
  try {
    const raw = await invoke<unknown>("accel_history", { limit });
    return normalizeHistory(raw);
  } catch {
    return [];
  }
}

/** 清空历史记录。失败时抛错，由调用方给出中文提示。 */
export async function clearDownloadHistory(): Promise<void> {
  await invoke("accel_history_clear");
}

/** 字节数格式化成易读的体积文案。 */
export function formatHistorySize(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "—";
  const units = ["B", "KB", "MB", "GB", "TB"];
  let v = bytes;
  let i = 0;
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024;
    i++;
  }
  return `${v >= 100 || i === 0 ? Math.round(v) : v.toFixed(1)} ${units[i]}`;
}

/** 耗时（秒）格式化成「1 分 12 秒」这样的短句。 */
export function formatHistoryElapsed(seconds: number): string {
  const s = Math.max(0, Math.round(seconds));
  if (s < 1) return "不到 1 秒";
  if (s < 60) return `${s} 秒`;
  const m = Math.floor(s / 60);
  const rest = s % 60;
  if (m < 60) return rest > 0 ? `${m} 分 ${rest} 秒` : `${m} 分钟`;
  const h = Math.floor(m / 60);
  const restM = m % 60;
  return restM > 0 ? `${h} 小时 ${restM} 分` : `${h} 小时`;
}

/** 完成时间（Unix 毫秒）格式化成「2026-11-12 16:30」这样的本地时间。 */
export function formatHistoryTime(ms: number): string {
  if (!Number.isFinite(ms) || ms <= 0) return "—";
  const d = new Date(ms);
  if (Number.isNaN(d.getTime())) return "—";
  const p = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(
    d.getMinutes()
  )}`;
}

/**
 * 把来源 URL 缩成一行能显示的样子。
 *
 * 只保留主机名和末段文件名，避免把长链接整条糊在界面上，
 * 也不把完整 URL 当成可点文本暴露出来。
 */
export function shortSourceLabel(url: string): string {
  const trimmed = url.trim();
  if (!trimmed) return "";
  try {
    const u = new URL(trimmed);
    const host = u.hostname.replace(/^www\./, "");
    const last = u.pathname.split("/").filter(Boolean).pop() ?? "";
    return last ? `${host} / ${last}` : host;
  } catch {
    // 不是合法 URL 就退化成去掉协议头的一小段，不抛错
    return trimmed.replace(/^[a-z]+:\/\//i, "").slice(0, 60);
  }
}
