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
import { explainErrorText } from "@/lib/error-explain";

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
  /** 手选线程数（0 = 自动）。弹窗按它显示「线程」。 */
  maxSegments?: number;
  /** 任务创建序号：取消时回传，旧卡/旧弹窗不会误杀同名新任务。 */
  createdSeq?: number;
}

export const STATUS_PENDING = 0;
export const STATUS_DOWNLOADING = 1;
export const STATUS_PAUSED = 2;
export const STATUS_COMPLETED = 3;
export const STATUS_ERROR = 4;
export const STATUS_PREPARING = 5;
/** 数据已收完，正在合并/落盘（sync + rename）。 */
export const STATUS_FINALIZING = 6;

/**
 * accel_start 失败的原始报错 → 用户可读明文（是什么错 + 为什么 + 怎么办）。
 * 统一走 lib/error-explain 的规则表；原始错误仍进 console 便于排查。
 */
export function friendlyStartError(raw: unknown): string {
  console.error("[accel_start]", raw);
  return explainErrorText(raw);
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

/**
 * 文件名展示：超长时中间省略，但**保留扩展名**（用户要求窗口名必须带后缀）。
 * 例：winsetup_official_win_901_1.34.30.2.exe → winsetup_official_…30.2.exe
 */
export function fileNameForDisplay(name: string, max = 44): string {
  const raw = (name || "").trim();
  if (raw.length <= max) return raw;
  const m = raw.match(/(\.[A-Za-z0-9]{1,10})$/);
  const ext = m ? m[1] : "";
  const base = ext ? raw.slice(0, raw.length - ext.length) : raw;
  const keep = Math.max(8, max - ext.length - 1);
  return `${base.slice(0, keep)}…${ext}`;
}

export function formatSpeed(bps: number, lang: "zh" | "en" = "en"): string {
  // 速度统一按 SI 十进制（1 MB = 1,000,000 B）显示；文件大小仍按 1024 进制。
  // 中文界面写「MB/秒」而不是夹英文的 MB/s，主界面与弹窗/设置页同一口径。
  const units = lang === "zh"
    ? ["B/秒", "KB/秒", "MB/秒", "GB/秒", "TB/秒"]
    : ["B/s", "KB/s", "MB/s", "GB/s", "TB/s"];
  if (!bps || bps <= 0 || !Number.isFinite(bps)) return `0 ${units[1]}`;
  let v = bps;
  let i = 0;
  while (v >= 1000 && i < units.length - 1) {
    v /= 1000;
    i++;
  }
  return `${v >= 100 || i === 0 ? Math.round(v) : v.toFixed(1)} ${units[i]}`;
}

/**
 * 把后端真实分段聚合为「连接数」个等宽格子（NDM 的 Segments 条）。
 * 手选 24 就画 24 格，不把内部 2N 工作段露成条形码。
 */
export function buildSegmentBuckets(
  totalBytes: number,
  count: number,
  segs: { startByte: number; endByte: number; downloadedBytes: number }[],
  completed: boolean,
): number[] {
  const n = Math.max(1, Math.min(Math.round(count) || 1, 64));
  if (completed) return Array.from({ length: n }, () => 1);
  if (!Number.isFinite(totalBytes) || totalBytes <= 0) {
    return Array.from({ length: n }, () => 0);
  }
  const step = totalBytes / n;
  return Array.from({ length: n }, (_, i) => {
    const lo = i * step;
    const hi = (i + 1) * step;
    let done = 0;
    for (const s of segs) {
      const segLo = Math.max(lo, s.startByte);
      const segHi = Math.min(hi, s.startByte + Math.max(0, s.downloadedBytes));
      if (segHi > segLo) done += segHi - segLo;
    }
    return Math.max(0, Math.min(1, done / step));
  });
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
        // 先通知弹窗关闭，再从任务表移除：避免 React 先渲染「任务不存在」中间态。
        for (const fn of removedHandlers.current) fn(id);
        setTasks((prev) => {
          if (!prev[id]) return prev;
          const next = { ...prev };
          delete next[id];
          return next;
        });
      });
      if (cancelled) return;
      // 已有任务快照（应用重启后弹窗恢复等场景）；监听已在位，拉取期间的事件不会丢
      const list = await invoke<AccelTask[] | null>("accel_list").catch((e) => {
        // 拿不到既有任务不是致命的（监听已在位，后续事件照样更新），但要留痕
        console.error("[accel-shared] accel_list 失败：", e);
        return null;
      });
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
    })().catch((e) => {
      console.error("[accel-shared] 订阅下载任务流失败：", e);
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

/** 平滑动画时长（毫秒）：后端约 200ms 推一帧，取 320ms 略大于帧间隔，
 *  使显示进度成为连续斜坡而不是按帧跳变。 */
const SMOOTH_RAMP_MS = 320;

interface Ramp1 {
  from: number;
  to: number;
  t0: number;
}

interface TaskRamp {
  bytes: Ramp1;
  segs: Map<number, Ramp1>;
  view: AccelTask;
}

function rampValue(r: Ramp1, now: number): number {
  const k = Math.min(1, (now - r.t0) / SMOOTH_RAMP_MS);
  return r.from + (r.to - r.from) * k;
}

/** 目标变化则从当前显示值起新一轮线性逼近；值等价则保持动画不动。 */
function updateRamp(r: Ramp1, target: number, now: number): boolean {
  if (r.to === target) return false;
  r.from = rampValue(r, now);
  r.to = target;
  r.t0 = now;
  return true;
}

/**
 * rAF 级进度平滑（三窗口共用）。
 *
 * 后端进度泵约 200ms 转发一帧，直接把这些帧的数值画到条上就是
 * 用户说的「一段一段增加」。这里对总字节与每个分段的已下字节做
 * 逐帧线性逼近（每来一帧重启一段 320ms 斜坡），画面上的数字与
 * 进度条连续滑动；采用本 hook 后**不要再加 CSS width transition**，
 * 那只会叠一层延迟、和逐帧插值打架。
 *
 * 返回与输入同键的任务快照（仅 downloadedBytes 与 segments[].downloadedBytes
 * 被替换为平滑值，status/url 等原样透传）。无总大小（不定长）任务原样透传。
 */
export function useSmoothedTasks(tasks: Record<string, AccelTask>): Record<string, AccelTask> {
  const [view, setView] = useState(tasks);
  const targetsRef = useRef(tasks);
  const rampsRef = useRef<Map<string, TaskRamp>>(new Map());
  targetsRef.current = tasks;

  useEffect(() => {
    let raf = 0;
    let lastPaint = 0;
    const step = (now: number) => {
      // 下载满速时主窗/弹窗各有一个 rAF 平滑循环；过高频率的 setState 会
      // 和下载事件、路由切换、点击抢主线程。20fps 对进度条仍足够顺滑，
      // 同时给高并发下载与界面重绘留出更多 CPU。
      if (document.hidden || now - lastPaint < 48) {
        raf = requestAnimationFrame(step);
        return;
      }
      lastPaint = now;
      const targets = targetsRef.current;
      const ramps = rampsRef.current;
      let dirty = ramps.size !== Object.keys(targets).length;
      const out: Record<string, AccelTask> = {};

      for (const [id, t] of Object.entries(targets)) {
        let ramp = ramps.get(id);
        if (!ramp) {
          ramp = {
            bytes: { from: t.downloadedBytes, to: t.downloadedBytes, t0: now },
            segs: new Map(t.segments.map((s) => [s.index, { from: s.downloadedBytes, to: s.downloadedBytes, t0: now }])),
            view: t,
          };
          ramps.set(id, ramp);
          out[id] = t;
          continue;
        }

        // 不定长任务没有可逼近的目标，透传
        if (t.totalBytes <= 0) {
          ramp.bytes = { from: t.downloadedBytes, to: t.downloadedBytes, t0: now };
          if (ramp.view !== t) {
            ramp.view = t;
            dirty = true;
          }
          out[id] = t;
          continue;
        }

        let moved = updateRamp(ramp.bytes, t.downloadedBytes, now);
        const segs = t.segments.map((s) => {
          let r = ramp.segs.get(s.index);
          if (!r) {
            r = { from: s.downloadedBytes, to: s.downloadedBytes, t0: now };
            ramp.segs.set(s.index, r);
          } else if (updateRamp(r, s.downloadedBytes, now)) {
            moved = true;
          }
          const shown = Math.round(rampValue(r, now));
          return shown === s.downloadedBytes ? s : { ...s, downloadedBytes: shown };
        });
        // 已消失的分段（动态重切）从 ramp 里清掉
        const liveIdx = new Set(t.segments.map((s) => s.index));
        for (const idx of Array.from(ramp.segs.keys())) if (!liveIdx.has(idx)) ramp.segs.delete(idx);

        const shownBytes = Math.round(rampValue(ramp.bytes, now));
        const prev = ramp.view;
        if (shownBytes !== prev.downloadedBytes || prev.totalBytes !== t.totalBytes) moved = true;
        if (!moved && prev.segments.length === segs.length) {
          for (let i = 0; i < segs.length; i++) {
            if (segs[i].downloadedBytes !== prev.segments[i].downloadedBytes) {
              moved = true;
              break;
            }
          }
        } else if (!moved) {
          moved = true;
        }

        if (moved) {
          ramp.view = { ...t, downloadedBytes: shownBytes, segments: segs };
          out[id] = ramp.view;
          dirty = true;
        } else if (prev !== t) {
          // 数值没动但收到了新快照：非数值字段（速度/状态/错误）要透传
          ramp.view = { ...prev, ...t, downloadedBytes: prev.downloadedBytes, segments: prev.segments };
          out[id] = ramp.view;
          dirty = true;
        } else {
          out[id] = prev;
        }
      }

      for (const id of Array.from(ramps.keys())) {
        if (!(id in targets)) {
          ramps.delete(id);
          dirty = true;
        }
      }

      if (dirty) setView(out);
      raf = requestAnimationFrame(step);
    };
    raf = requestAnimationFrame(step);
    return () => cancelAnimationFrame(raf);
  }, []);

  return view;
}
