"use client";

/**
 * 下载加速器多窗口共享层：任务快照结构、格式化函数、进度监听 hook。
 *
 * 三处独立窗口（下载器小窗 / NDM 式任务弹窗 / 鼠标穿透悬浮窗）都要消费
 * accel-progress 事件流，这里收敛成一份，避免三份拷贝各自漂移。
 * DownloadAcceleratorPage 主页面有自己的历史逻辑（含 activeConns 推导），
 * 不走这份，避免动老代码。
 */

import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

export interface SegmentDto {
  index: number;
  startByte: number;
  endByte: number;
  downloadedBytes: number;
}

export interface AccelTask {
  id: string;
  url: string;
  fileName: string;
  saveDir: string;
  totalBytes: number;
  downloadedBytes: number;
  speedBps: number;
  status: number;
  errorMessage: string;
  segments: SegmentDto[];
  activeConns?: number;
}

export const STATUS_PENDING = 0;
export const STATUS_DOWNLOADING = 1;
export const STATUS_PAUSED = 2;
export const STATUS_COMPLETED = 3;
export const STATUS_ERROR = 4;
export const STATUS_PREPARING = 5;

/** accel_start 失败的原始报错 → 用户可读短句；原始错误进 console 便于排查 */
export function friendlyStartError(raw: unknown): string {
  const s = String(raw ?? "");
  console.error("[accel_start]", s);
  const lower = s.toLowerCase();
  if (lower.includes("invalid url") || lower.includes("relative url") || lower.includes("parse")) {
    return "链接格式不正确，请检查后重试";
  }
  if (lower.includes("unsupported") || lower.includes("scheme")) {
    return "暂不支持该链接类型";
  }
  if (lower.includes("denied") || lower.includes("permission") || lower.includes("os error 5")) {
    return "磁盘写入被拒绝，请尝试更换下载位置";
  }
  if (lower.includes("no space") || lower.includes("os error 112")) {
    return "磁盘空间不足，请清理后重试";
  }
  if (lower.includes("timeout") || lower.includes("timed out")) {
    return "连接超时，请检查网络后重试";
  }
  if (lower.includes("refused") || lower.includes("unreachable") || lower.includes("reset")) {
    return "无法连接到下载源";
  }
  return "下载启动失败，请稍后重试";
}

export function formatBytes(n: number): string {
  if (!n || n <= 0) return "0 B";
  const units = ["B", "KB", "MB", "GB", "TB"];
  let v = n;
  let i = 0;
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024;
    i++;
  }
  return `${v >= 100 || i === 0 ? Math.round(v) : v.toFixed(1)} ${units[i]}`;
}

export function formatSpeed(bps: number): string {
  if (!bps || bps <= 0) return "0 KB/s";
  return `${formatBytes(bps)}/s`;
}

export function formatEta(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds <= 0) return "--";
  const s = Math.round(seconds);
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const sec = s % 60;
  if (h > 0) return `${h}:${String(m).padStart(2, "0")}:${String(sec).padStart(2, "0")}`;
  if (m > 0) return `${m}:${String(sec).padStart(2, "0")}`;
  return `0:${String(sec).padStart(2, "0")}`;
}

/**
 * 订阅下载任务流。只关心单个任务时传 taskId（弹窗场景），
 * 返回 {tasks, byId}；任务被移除（accel-task-removed）时从表里删掉。
 */
export function useAccelTasks(taskId?: string) {
  const [tasks, setTasks] = useState<Record<string, AccelTask>>({});
  // 首次 accel_list 是否已返回：弹窗据此区分"还没拿到数据"和"任务真的没了"
  const [ready, setReady] = useState(false);
  const removedHandlers = useRef<Set<(id: string) => void>>(new Set());

  useEffect(() => {
    let unlistenProgress: UnlistenFn | null = null;
    let unlistenRemoved: UnlistenFn | null = null;
    let cancelled = false;

    const upsert = (snap: AccelTask) => {
      if (taskId && snap.id !== taskId) return;
      setTasks((prev) => ({ ...prev, [snap.id]: snap }));
    };

    (async () => {
      // 先注册监听再拉快照：顺序反了会在"await 列表返回"与"注册监听"之间留事件空窗，
      // 任务恰好在这窗口被移除时弹窗收不到自关信号（僵尸窗风险）
      unlistenProgress = await listen<AccelTask>("accel-progress", (e) => upsert(e.payload));
      // 组件在两个 listen 之间卸载时，第二个监听注册完必须立刻检查并补卸载，否则永久泄漏
      if (cancelled) { unlistenProgress(); unlistenProgress = null; return; }
      unlistenRemoved = await listen<string>("accel-task-removed", (e) => {
        const id = e.payload;
        setTasks((prev) => {
          if (!prev[id]) return prev;
          const next = { ...prev };
          delete next[id];
          return next;
        });
        for (const fn of removedHandlers.current) fn(id);
      });
      if (cancelled) return;
      // 已有任务快照（应用重启后弹窗恢复等场景）；监听已在位，拉取期间的事件不会丢
      const list = await invoke<AccelTask[] | null>("accel_list").catch(() => null);
      if (cancelled) return;
      if (Array.isArray(list)) {
        setTasks((prev) => {
          const next = { ...prev };
          for (const item of list) {
            if (!taskId || item.id === taskId) next[item.id] = item;
          }
          return next;
        });
      }
      setReady(true);
    })().catch(() => {
      if (!cancelled) setReady(true);
    });

    return () => {
      cancelled = true;
      unlistenProgress?.();
      unlistenRemoved?.();
    };
  }, [taskId]);

  const onRemoved = (fn: (id: string) => void) => {
    removedHandlers.current.add(fn);
    return () => {
      removedHandlers.current.delete(fn);
    };
  };

  return { tasks, task: taskId ? tasks[taskId] : undefined, ready, onRemoved };
}

/** 进度展示模式（settings.json 的 accel_progress_mode，Rust 侧同源读取） */
export type AccelProgressMode = "popup" | "float" | "off";
