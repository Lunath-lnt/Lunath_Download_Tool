import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { useSmoothedTasks } from "@/lib/accel-shared";

interface Segment {
  index: number;
  startByte: number;
  endByte: number;
  downloadedBytes: number;
}

interface Task {
  id: string;
  url: string;
  fileName: string;
  saveDir: string;
  totalBytes: number;
  downloadedBytes: number;
  speedBps: number;
  status: number;
  errorMessage: string;
  segments: Segment[];
}

const STATUS_DOWNLOADING = 1;
const STATUS_PAUSED = 2;
const STATUS_COMPLETED = 3;
const STATUS_ERROR = 4;
const STATUS_PREPARING = 5;

const T = {
  zh: {
    link: "链接",
    status: "状态",
    size: "大小",
    speed: "速度",
    eta: "剩余时间",
    segments: "分段",
    downloading: "下载中",
    completed: "已完成",
    failed: "失败",
    preparing: "准备中",
    paused: "已暂停",
    unknown: "大小未知",
    pause: "暂停",
    resume: "继续",
    retry: "重试",
    openFile: "打开文件",
    openFolder: "打开所在目录",
    cancel: "取消",
    close: "关闭",
    gone: "任务已结束或不存在",
    failedAction: "操作失败",
  },
  en: {
    link: "URL",
    status: "Status",
    size: "Size",
    speed: "Speed",
    eta: "Time left",
    segments: "Segments",
    downloading: "Downloading",
    completed: "Completed",
    failed: "Failed",
    preparing: "Preparing",
    paused: "Paused",
    unknown: "size unknown",
    pause: "Pause",
    resume: "Resume",
    retry: "Retry",
    openFile: "Open file",
    openFolder: "Show in folder",
    cancel: "Cancel",
    close: "Close",
    gone: "Task finished or no longer exists",
    failedAction: "Action failed",
  },
};

function formatBytes(n: number): string {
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

function formatSpeed(bps: number): string {
  return bps > 0 ? `${formatBytes(bps)}/s` : "0 KB/s";
}

function formatEta(sec: number): string {
  if (!Number.isFinite(sec) || sec <= 0) return "--";
  const s = Math.round(sec);
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const rest = s % 60;
  if (h > 0) return `${h}:${String(m).padStart(2, "0")}:${String(rest).padStart(2, "0")}`;
  if (m > 0) return `${m}:${String(rest).padStart(2, "0")}`;
  return `0:${String(rest).padStart(2, "0")}`;
}

function summarizeUrl(raw: string): string {
  if (!raw) return "";
  try {
    const u = new URL(raw);
    const last = u.pathname.split("/").filter(Boolean).pop();
    return last ? `${u.host}/…/${last}` : u.host;
  } catch {
    return raw;
  }
}

function readAccent(): { accent: string; hover: string } {
  let accent = "#3B82F6";
  let hoverAlpha = 0.22;
  try {
    const saved = localStorage.getItem("theme-primary-color");
    if (saved && /^#[0-9a-f]{6}$/i.test(saved)) accent = saved;
    const h = Number(localStorage.getItem("theme-hover-opacity"));
    if (Number.isFinite(h) && h > 0 && h <= 1) hoverAlpha = h;
  } catch {
    // localStorage 不可用时用默认色
  }
  const r = parseInt(accent.slice(1, 3), 16);
  const g = parseInt(accent.slice(3, 5), 16);
  const b = parseInt(accent.slice(5, 7), 16);
  return { accent, hover: `rgba(${r},${g},${b},${hoverAlpha})` };
}

function joinPath(dir: string, name: string): string {
  const sep = dir.includes("/") && !dir.includes("\\") ? "/" : "\\";
  return dir.endsWith(sep) ? dir + name : dir + sep + name;
}

export function PopupApp() {
  const params = useMemo(() => new URLSearchParams(window.location.search), []);
  const taskId = params.get("id") || "";
  const nameFromUrl = params.get("name") || "";
  const dark = params.get("theme") === "dark";
  const lang = params.get("lang") === "en" ? "en" : "zh";
  const t0 = Number(params.get("t0") || 0) || 0;
  const L = T[lang];

  const [rawTask, setTask] = useState<Task | null>(null);
  // rAF 逐帧平滑（与任务弹窗同一实现）：后端约 200ms 一帧，直接画会一段一段跳。
  // 下游一律用 task（平滑快照，status/url 等非数值字段原样透传）。
  const smoothed = useSmoothedTasks(rawTask ? { [rawTask.id]: rawTask } : {});
  const task = smoothed[taskId] ?? rawTask;
  const [ready, setReady] = useState(false);
  const [keepOpen, setKeepOpen] = useState(true);
  const [busy, setBusy] = useState(false);
  const [actionError, setActionError] = useState("");
  const removedRef = useRef(false);
  const timingSent = useRef(false);

  const win = useMemo(() => getCurrentWindow(), []);
  const { accent, hover } = useMemo(readAccent, []);

  // 撤掉后端注入的骨架 + 记录耗时。骨架必须在首帧后移除，否则会盖住完成态
  // （v1.1 初版漏了这一步，实测弹窗上半截一直显示"正在准备…"）。
  useEffect(() => {
    if (t0) {
      void invoke("accel_popup_timing", { id: taskId, phase: "bundle", ms: Date.now() - t0 }).catch(() => {});
      void invoke("accel_popup_timing", { id: taskId, phase: "mount", ms: Date.now() - t0 }).catch(() => {});
    }
    const raf = requestAnimationFrame(() =>
      requestAnimationFrame(() => {
        document.getElementById("dlp-skel")?.remove();
        if (t0) {
          void invoke("accel_popup_timing", { id: taskId, phase: "paint", ms: Date.now() - t0 }).catch(() => {});
        }
      }),
    );
    return () => cancelAnimationFrame(raf);
  }, [t0, taskId]);

  useEffect(() => {
    if (!t0 || !task || timingSent.current) return;
    timingSent.current = true;
    requestAnimationFrame(() =>
      requestAnimationFrame(() => {
        void invoke("accel_popup_timing", { id: taskId, phase: "content", ms: Date.now() - t0 }).catch(() => {});
      }),
    );
  }, [t0, taskId, task]);

  const closeWin = useCallback(() => {
    void win.hide();
    void win.close();
  }, [win]);

  useEffect(() => {
    void invoke<boolean>("get_keep_open_after_download")
      .then((v) => setKeepOpen(v !== false))
      .catch(() => {});
  }, []);

  useEffect(() => {
    let unlistenProgress: UnlistenFn | null = null;
    let unlistenRemoved: UnlistenFn | null = null;
    let cancelled = false;

    (async () => {
      unlistenProgress = await listen<Task>("accel-progress", (e) => {
        if (e.payload.id === taskId) setTask(e.payload);
      });
      if (cancelled) {
        unlistenProgress();
        return;
      }
      unlistenRemoved = await listen<string>("accel-task-removed", (e) => {
        if (e.payload === taskId) {
          removedRef.current = true;
          setTask(null);
        }
      });
      if (cancelled) return;
      const list = await invoke<Task[] | null>("accel_list").catch(() => null);
      if (cancelled) return;
      if (Array.isArray(list)) {
        const hit = list.find((t) => t.id === taskId);
        if (hit) setTask(hit);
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

  const removed = Boolean(taskId) && ready && !task;

  useEffect(() => {
    if (!removed) return;
    const timer = window.setTimeout(closeWin, 900);
    return () => window.clearTimeout(timer);
  }, [removed, closeWin]);

  // 任务 id 缺失（URL 参数丢失）→ 立即关窗，杜绝空白僵尸窗。
  useEffect(() => {
    if (taskId) return;
    closeWin();
  }, [taskId, closeWin]);

  // 兜底：12 秒仍未加载到任何任务（查询挂死等异常）→ 关窗，不给用户看白板。
  const taskRef = useRef<Task | null>(null);
  taskRef.current = task;
  useEffect(() => {
    const timer = window.setTimeout(() => {
      if (!taskRef.current) closeWin();
    }, 12000);
    return () => window.clearTimeout(timer);
  }, [closeWin]);

  useEffect(() => {
    if (task?.status !== STATUS_COMPLETED) return;
    if (keepOpen) return;
    const timer = window.setTimeout(closeWin, 250);
    return () => window.clearTimeout(timer);
  }, [task?.status, keepOpen, closeWin]);

  const run = useCallback(async (fn: () => Promise<unknown>) => {
    setBusy(true);
    setActionError("");
    try {
      await fn();
    } catch (e) {
      setActionError(String(e));
    } finally {
      setBusy(false);
    }
  }, []);

  const pct =
    task?.status === STATUS_COMPLETED
      ? 100
      : task && task.totalBytes > 0
        ? Math.min(100, (task.downloadedBytes / task.totalBytes) * 100)
        : 0;

  // task 即平滑快照，pct/分段填充值天然逐帧连续；不要再叠 CSS width transition。
  const active = task?.status === STATUS_DOWNLOADING;
  const eta =
    active && task && task.speedBps > 0 && task.totalBytes > task.downloadedBytes
      ? formatEta((task.totalBytes - task.downloadedBytes) / task.speedBps)
      : "--";
  const segs = task?.segments ?? [];

  const colors = dark
    ? {
        bg: "#1c1e24",
        fg: "#f2f4f8",
        sub: "#a0aec0",
        card: "rgba(255,255,255,0.04)",
        border: "rgba(255,255,255,0.09)",
        track: "#2a2d36",
        pending: "#3a3d47",
        titlebar: "rgba(255,255,255,0.03)",
      }
    : {
        bg: "#ffffff",
        fg: "#2d3748",
        sub: "#718096",
        card: "rgba(0,0,0,0.03)",
        border: "rgba(0,0,0,0.08)",
        track: "#edf2f7",
        pending: "#e2e8f0",
        titlebar: "rgba(0,0,0,0.02)",
      };

  const statusText = (() => {
    if (!task) return removedRef.current || removed ? L.gone : L.preparing;
    switch (task.status) {
      case STATUS_DOWNLOADING:
        return L.downloading;
      case STATUS_COMPLETED:
        return L.completed;
      case STATUS_ERROR:
        return task.errorMessage || L.failed;
      case STATUS_PAUSED:
        return L.paused;
      default:
        return L.preparing;
    }
  })();
  const statusColor =
    task?.status === STATUS_ERROR
      ? "#e05a5a"
      : task?.status === STATUS_COMPLETED
        ? "#35c86a"
        : active
          ? accent
          : "#e8a33d";

  const title = task?.fileName || nameFromUrl || taskId || "Lunath Download Tool";

  const Row = ({ label, value, color, title }: { label: string; value: string; color?: string; title?: string }) => (
    <div style={{ display: "flex", justifyContent: "space-between", alignItems: "flex-start", gap: 10 }}>
      <span style={{ fontSize: 13, color: colors.sub, flexShrink: 0, width: 104 }}>{label}</span>
      <span
        title={title ?? value}
        style={{
          fontSize: 13,
          fontWeight: 500,
          color: color || colors.fg,
          textAlign: "right",
          flex: 1,
          minWidth: 0,
          wordBreak: "break-all",
        }}
      >
        {value}
      </span>
    </div>
  );

  const btn = (kind: "solid" | "outline" | "ghost", label: string, color: string, onClick: () => void) => (
    <button
      disabled={busy}
      onClick={onClick}
      style={{
        height: 30,
        padding: "0 12px",
        borderRadius: 6,
        fontSize: 12.5,
        cursor: busy ? "default" : "pointer",
        border: kind === "outline" ? `1px solid ${colors.border}` : "1px solid transparent",
        background: kind === "solid" ? accent : "transparent",
        color: kind === "solid" ? "#fff" : color,
        transition: "background 150ms ease-out, opacity 150ms ease-out",
        opacity: busy ? 0.6 : 1,
      }}
    >
      {label}
    </button>
  );

  return (
    <div
      style={{
        width: "100vw",
        height: "100vh",
        background: colors.bg,
        color: colors.fg,
        fontFamily: "'Segoe UI','Microsoft YaHei',system-ui,sans-serif",
        display: "flex",
        flexDirection: "column",
        overflow: "hidden",
        userSelect: "none",
      }}
    >
      <div
        data-tauri-drag-region
        style={{
          height: 40,
          flexShrink: 0,
          display: "flex",
          alignItems: "center",
          gap: 8,
          padding: "0 10px 0 12px",
          background: colors.titlebar,
          borderBottom: `1px solid ${colors.border}`,
        }}
      >
        <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke={active ? accent : colors.sub} strokeWidth="2" data-tauri-drag-region>
          <path d="M12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6Z" />
          <path d="M19.4 15a1.7 1.7 0 0 0 .34 1.87l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06A1.7 1.7 0 0 0 15 19.4a1.7 1.7 0 0 0-1 1.55V21a2 2 0 1 1-4 0v-.09A1.7 1.7 0 0 0 9 19.4a1.7 1.7 0 0 0-1.87.34l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06A1.7 1.7 0 0 0 4.6 15a1.7 1.7 0 0 0-1.55-1H3a2 2 0 1 1 0-4h.09A1.7 1.7 0 0 0 4.6 9a1.7 1.7 0 0 0-.34-1.87l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06A1.7 1.7 0 0 0 9 4.6a1.7 1.7 0 0 0 1-1.55V3a2 2 0 1 1 4 0v.09A1.7 1.7 0 0 0 15 4.6a1.7 1.7 0 0 0 1.87-.34l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06A1.7 1.7 0 0 0 19.4 9v.09A1.7 1.7 0 0 0 21 10h.09a2 2 0 1 1 0 4H21a1.7 1.7 0 0 0-1.6 1Z" />
        </svg>
        <span
          data-tauri-drag-region
          title={title}
          style={{
            flex: 1,
            fontSize: 13,
            fontWeight: 600,
            overflow: "hidden",
            textOverflow: "ellipsis",
            whiteSpace: "nowrap",
          }}
        >
          {title}
        </span>
        <button
          aria-label="minimize"
          onClick={() => void win.minimize()}
          style={{ width: 26, height: 26, border: 0, background: "transparent", color: colors.sub, cursor: "pointer", borderRadius: 6, fontSize: 15 }}
        >
          ─
        </button>
        <button
          aria-label="close"
          onClick={closeWin}
          style={{ width: 26, height: 26, border: 0, background: "transparent", color: colors.sub, cursor: "pointer", borderRadius: 6, fontSize: 14 }}
        >
          ✕
        </button>
      </div>

      <div style={{ flex: 1, minHeight: 0, display: "flex", flexDirection: "column", padding: "14px 14px 12px" }}>
        {removed ? null : (
          <>
            <div style={{ flex: 1, minHeight: 0, overflowY: "auto", display: "flex", flexDirection: "column", gap: 12 }}>
              <div style={{ background: colors.card, borderRadius: 10, padding: 12, display: "flex", flexDirection: "column", gap: 8 }}>
                <Row label={L.link} value={summarizeUrl(task?.url || "")} title={task?.url} />
                <Row label={L.status} value={statusText} color={statusColor} />
                <Row
                  label={L.size}
                  value={
                    task
                      ? task.totalBytes > 0
                        ? `${formatBytes(task.downloadedBytes)} / ${formatBytes(task.totalBytes)}`
                        : `${formatBytes(task.downloadedBytes)} · ${L.unknown}`
                      : "—"
                  }
                />
                <Row label={L.speed} value={active ? formatSpeed(task?.speedBps || 0) : "--"} color={active ? accent : undefined} />
                <Row label={L.eta} value={eta} />
                <Row
                  label={L.segments}
                  value={segs.length > 0 ? `× ${segs.length}` : "--"}
                />
              </div>

              <div>
                <div style={{ height: 16, width: "100%", background: colors.track, borderRadius: 6, overflow: "hidden" }}>
                  <div
                    style={{
                      height: "100%",
                      width: task && task.totalBytes > 0 ? `${pct}%` : "30%",
                      background: `linear-gradient(90deg, ${hover}, ${accent})`,
                    }}
                  />
                </div>
                {segs.length > 1 && (
                  <div style={{ display: "flex", gap: 2, marginTop: 8, height: 14, width: "100%" }}>
                    {segs.map((s) => {
                      const span = s.endByte - s.startByte + 1;
                      const fill =
                        task?.status === STATUS_COMPLETED
                          ? 100
                          : span > 0
                            ? Math.min(100, (s.downloadedBytes / span) * 100)
                            : 0;
                      return (
                        <div key={s.index} style={{ flex: Math.max(span, 1), background: colors.pending, borderRadius: 3, overflow: "hidden" }}>
                          <div style={{ height: "100%", width: `${fill}%`, background: accent, opacity: fill >= 99.5 ? 1 : 0.7 }} />
                        </div>
                      );
                    })}
                  </div>
                )}
                <div style={{ fontSize: 11.5, color: colors.sub, marginTop: 8, textAlign: "center" }}>
                  {task && task.totalBytes > 0 ? `${pct.toFixed(1)}%` : L.unknown}
                </div>
              </div>
            </div>

            {actionError && (
              <div title={actionError} style={{ fontSize: 11, color: "#e05a5a", paddingTop: 8, textAlign: "center", maxHeight: 48, overflow: "hidden" }}>
                {L.failedAction}: {actionError}
              </div>
            )}

            <div style={{ display: "flex", justifyContent: "center", gap: 10, paddingTop: 10, flexShrink: 0 }}>
              {task && (task.status === STATUS_DOWNLOADING || task.status === STATUS_PREPARING) &&
                btn("outline", L.pause, colors.fg, () => void run(() => invoke("accel_pause", { id: task.id })))}
              {task && (task.status === STATUS_PAUSED || task.status === STATUS_ERROR) &&
                btn("outline", task.status === STATUS_ERROR ? L.retry : L.resume, colors.fg, () =>
                  void run(() => invoke("accel_resume", { id: task.id })),
                )}
              {task?.status === STATUS_COMPLETED && (
                <>
                  {btn("solid", L.openFile, "#fff", () =>
                    void run(() => invoke("accel_open_file", { path: joinPath(task.saveDir, task.fileName) })),
                  )}
                  {btn("outline", L.openFolder, colors.fg, () =>
                    void run(() => invoke("accel_reveal_file", { path: joinPath(task.saveDir, task.fileName) })),
                  )}
                </>
              )}
              {task && task.status !== STATUS_COMPLETED &&
                btn("ghost", L.cancel, "#e05a5a", () => { closeWin(); void invoke("accel_cancel", { id: task.id }).catch(() => {}); })}
              {(!task || task.status === STATUS_COMPLETED) && btn("ghost", L.close, colors.sub, closeWin)}
            </div>
          </>
        )}
      </div>
    </div>
  );
}
