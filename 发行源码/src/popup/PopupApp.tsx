/**
 * 下载任务弹窗。
 *
 * 视觉沿用主界面：浅色卡片、圆角、蓝色强调、细标题栏。
 * 版面按 NDM 的紧凑窗口尺寸（480×320）收：一行一个字段、进度条、分段条、
 * 居中的暂停/取消。不抄 NDM 的经典灰控件。
 *
 * 窗口由 Rust 侧预热池创建并隐藏；本组件挂载时先回报 ready，然后通过
 * `accel-popup-assign` 事件或 `accel_popup_assignment` 命令领取任务。
 */
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { loadSetting } from "@/lib/settings-persist";
import {
  STATUS_COMPLETED,
  STATUS_DOWNLOADING,
  STATUS_ERROR,
  STATUS_FINALIZING,
  STATUS_PAUSED,
  STATUS_PENDING,
  STATUS_PREPARING,
  buildSegmentBuckets,
  fileNameForDisplay,
  useAccelTasks,
  useSmoothedTasks,
  type AccelTask,
} from "@/lib/accel-shared";
import "./popup.css";

interface Assignment {
  /** 这份任务数据属于哪个窗口；宿主每次推送都带，页面只认自己 label 的那份 */
  label?: string;
  taskId: string;
  name: string;
  url: string;
  t0: number;
  dark: boolean;
  lang: "zh" | "en";
}

type Tab = "download" | "options" | "connections";

/**
 * 「任务表里查不到这个 id」到「关窗」之间的宽限（毫秒）。
 * 占位 id 换成真实文件名通常在 1 秒内完成；宽限期内窗口若已换绑就不关。
 */
const VANISH_GRACE_MS = 1500;

const T = {
  zh: {
    tabDownload: "下载",
    tabOptions: "选项",
    tabConnections: "连接数",
    link: "链接",
    status: "状态",
    size: "文件大小",
    downloaded: "已下载",
    speed: "带宽",
    eta: "剩余时间",
    threads: "线程",
    currentConns: "当前连接",
    segmentsLabel: "分段",
    saveDir: "保存位置",
    fileName: "文件名",
    afterDone: "完成后窗口",
    keepOpen: "保留窗口",
    autoClose: "自动关闭",
    progressWindow: "进度窗口",
    independent: "独立窗口",
    optionsHint: "下载位置与完成后行为可在下载器「设置 → 下载」中修改。",
    connHint: "线程数在主界面选择，下载期间固定；实际并发不会超过所选线程。",
    downloading: "下载中…",
    merging: "合并中…",
    completed: "已完成",
    failed: "下载失败",
    preparing: "准备中…",
    paused: "已暂停",
    pending: "等待中…",
    unknown: "大小未知",
    auto: "自动",
    pause: "暂停",
    resume: "继续",
    retry: "重试",
    cancel: "取消",
    close: "关闭",
    openFile: "打开文件",
    openFolder: "打开目录",
    failedAction: "操作失败",
    sec: "秒",
    segments: "Segments : {n}",
    speedUnit: "MB/秒",
    speedUnitKb: "KB/秒",
  },
  en: {
    tabDownload: "Download",
    tabOptions: "Options",
    tabConnections: "Connections",
    link: "URL",
    status: "Status",
    size: "File size",
    downloaded: "Downloaded",
    speed: "Speed",
    eta: "Time left",
    threads: "Threads",
    currentConns: "Connections",
    segmentsLabel: "Segments",
    saveDir: "Save to",
    fileName: "File name",
    afterDone: "After finish",
    keepOpen: "Keep window",
    autoClose: "Close window",
    progressWindow: "Progress",
    independent: "Separate window",
    optionsHint: "Save folder and post-download behavior live in Settings → Download.",
    connHint: "Thread count is chosen on the main page and stays fixed for this task.",
    downloading: "Downloading…",
    merging: "Finalizing…",
    completed: "Completed",
    failed: "Failed",
    preparing: "Preparing…",
    paused: "Paused",
    pending: "Waiting…",
    unknown: "size unknown",
    auto: "Auto",
    pause: "Pause",
    resume: "Resume",
    retry: "Retry",
    cancel: "Cancel",
    close: "Close",
    openFile: "Open file",
    openFolder: "Show in folder",
    failedAction: "Action failed",
    sec: "s",
    segments: "Segments : {n}",
    speedUnit: "MB/s",
    speedUnitKb: "KB/s",
  },
};

/** NDM 风格的容量格式：MB 三位小数，1 MB = 1024 KB。 */
function formatSizeNDM(n: number): string {
  if (!Number.isFinite(n) || n <= 0) return "0 B";
  const units = ["B", "KB", "MB", "GB", "TB"];
  let v = n;
  let i = 0;
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024;
    i++;
  }
  if (i === 0) return `${Math.round(v)} B`;
  return `${v.toFixed(3)} ${units[i]}`;
}

/**
 * 速度按 SI 十进制 MB/秒，保留三位小数（NDM 的 "159.446 MB/sec" 同款精度；
 * 文件大小仍按 MiB 展示）。中文界面用「MB/秒」，不夹英文 MB/s。
 */
function formatSpeedNDM(bps: number, lang: "zh" | "en"): string {
  if (!bps || bps <= 0 || !Number.isFinite(bps)) return "--";
  const unit = lang === "zh" ? "MB/秒" : "MB/s";
  const kbUnit = lang === "zh" ? "KB/秒" : "KB/s";
  if (bps >= 1_000_000) return `${(bps / 1_000_000).toFixed(3)} ${unit}`;
  if (bps >= 1_000) return `${(bps / 1_000).toFixed(1)} ${kbUnit}`;
  return `${Math.round(bps)} B/s`;
}

function formatEta(sec: number, lang: "zh" | "en"): string {
  if (!Number.isFinite(sec) || sec <= 0) return "--";
  const s = Math.round(sec);
  if (s <= 120) return `${s} ${lang === "zh" ? T.zh.sec : T.en.sec}`;
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const rest = s % 60;
  if (h > 0) return `${h}:${String(m).padStart(2, "0")}:${String(rest).padStart(2, "0")}`;
  return `${m}:${String(rest).padStart(2, "0")}`;
}


function joinPath(dir: string, name: string): string {
  const sep = dir.includes("/") && !dir.includes("\\") ? "/" : "\\";
  return dir.endsWith(sep) ? dir + name : dir + sep + name;
}

function applyTheme(dark: boolean) {
  document.body.classList.toggle("dark", dark);
  document.documentElement.style.colorScheme = dark ? "dark" : "light";
}

/** 外层：领取任务数据（预热窗已挂载，事件可能早于监听）。 */
export function PopupApp() {
  const [assignment, setAssignment] = useState<Assignment | null>(null);
  const label = useMemo(() => getCurrentWindow().label, []);

  useEffect(() => {
    let cancelled = false;
    let timer = 0;
    // 已成功向宿主报过 ready 后不再重复上报，避免 show/pin 被周期性重放。
    let announced = false;
    let unlisten: (() => void) | null = null;

    const accept = (a: Assignment | null | undefined) => {
      if (cancelled || !a) return;
      announced = true;
      applyTheme(a.dark);
      setAssignment((prev) =>
        prev &&
        prev.taskId === a.taskId &&
        prev.t0 === a.t0 &&
        prev.name === a.name
          ? prev
          : a,
      );
    };

    // 主路径是宿主定向推送（accel-popup-assign）：窗口是隐藏的，定时器再怎么
    // 不被节流也要等一个轮询周期，推送是任务一到就到。
    // 轮询只做兜底（页面没挂载完时推送会丢）：没任务时 200ms 一次，拿到后 2s 一次。
    // 按【自己的窗口 label】查询，不用全局事件：多窗并发时全局事件会串到所有窗口
    // （两个窗显示同一个任务名），按 label 查询是物理隔离的。
    // v1.3.1：拿到任务后不能停——探测结束时后端会把窗口从占位任务重绑到真实
    // 任务 id（rebind_task），只有持续关注才能看到新 taskId 并刷新标题/数据。
    const tick = async () => {
      if (cancelled) return;
      if (!announced) {
        await invoke("accel_popup_ready", { label }).catch(() => {});
        if (cancelled) return;
      }
      const a = await invoke<Assignment | null>("accel_popup_assignment", { label }).catch(
        () => null,
      );
      if (cancelled) return;
      if (a) {
        accept(a);
        timer = window.setTimeout(() => void tick(), 2000);
        return;
      }
      timer = window.setTimeout(() => void tick(), 200);
    };

    listen<Assignment | null>("accel-popup-assign", (event) => {
      const a = event.payload;
      // 页面用 listen() 登记的监听在 Tauri 2 里属于「任意目标」：宿主即使按 label 定向
      // 推送，事件仍会送进所有弹窗页面。真机复现过两个窗口轮流显示对方的任务
      // （标题和进度串台），所以这里按窗口 label 再过一道，只认自己的那份。
      if (!a || (a.label && a.label !== label)) return;
      accept(a);
    })
      .then((fn) => {
        // 监听注册期间组件已卸载：立刻补卸载，避免事件泄漏
        if (cancelled) {
          fn();
          return;
        }
        unlisten = fn;
      })
      .catch(() => {});
    void tick();

    return () => {
      cancelled = true;
      window.clearTimeout(timer);
      unlisten?.();
    };
  }, [label]);

  if (!assignment) {
    // 窗口在分配任务前保持隐藏；万一被提前显示，也给出品牌加载态而不是白板。
    const lang = new URLSearchParams(window.location.search).get("lang") === "en" ? "en" : "zh";
    return (
      <div className="dlp dlp--idle">
        <div className="dlp-title">
          <span className="dlp-title__icon">
            <img src="/icon.png" alt="" width={16} height={16} draggable={false} />
          </span>
          <span className="dlp-title__name">Lunath Download Tool</span>
        </div>
        <div className="dlp-idle-body">
          <span className="dlp-spinner" />
          <span>{lang === "en" ? "Preparing…" : "正在准备…"}</span>
        </div>
      </div>
    );
  }
  return <TaskScreen key={assignment.taskId + ":" + assignment.t0} a={assignment} />;
}

function TaskScreen({ a }: { a: Assignment }) {
  const L = T[a.lang] ?? T.zh;
  const taskId = a.taskId;
  const win = useMemo(() => getCurrentWindow(), []);
  const label = win.label;
  const [tab, setTab] = useState<Tab>("download");
  const [busy, setBusy] = useState(false);
  const [actionError, setActionError] = useState("");
  const [keepOpen, setKeepOpen] = useState(true);
  // 暂停时数据显示方式：realtime = 显示 --；last = 冻结暂停前一刻的速度/ETA。
  const [dataMode, setDataMode] = useState<"realtime" | "last">("realtime");
  const lastActiveRef = useRef<{ speedBps: number; downloadedBytes: number; totalBytes: number } | null>(
    null,
  );
  const timingSent = useRef(false);
  const closedRef = useRef(false);
  // 保留最后一个多段布局：完成帧只带一个"整文件"占位段，直接用会把
  // 分段条画成 1 格（用户会以为线程数丢了）。
  const lastSegsRef = useRef<{ index: number; startByte: number; endByte: number; downloadedBytes: number }[]>([]);

  const { task, ready } = useAccelTasks(taskId);
  const smoothed = useSmoothedTasks(task ? { [taskId]: task } : {});
  const t: AccelTask | undefined = smoothed[taskId] ?? task;

  useEffect(() => {
    applyTheme(a.dark);
    void invoke("accel_popup_timing", {
      id: taskId,
      phase: "assign",
      ms: Math.max(0, Date.now() - a.t0),
    }).catch(() => {});
    const raf = requestAnimationFrame(() =>
      requestAnimationFrame(() => {
        void invoke("accel_popup_timing", {
          id: taskId,
          phase: "paint",
          ms: Math.max(0, Date.now() - a.t0),
        }).catch(() => {});
      }),
    );
    return () => cancelAnimationFrame(raf);
  }, [a.dark, a.t0, taskId]);

  useEffect(() => {
    if (!t || timingSent.current) return;
    timingSent.current = true;
    void invoke("accel_popup_timing", {
      id: taskId,
      phase: "content",
      ms: Math.max(0, Date.now() - a.t0),
    }).catch(() => {});
  }, [a.t0, taskId, t]);

  useEffect(() => {
    void invoke<boolean>("get_keep_open_after_download")
      .then((v) => setKeepOpen(v !== false))
      .catch(() => {});
    void loadSetting<string>("accel_popup_data_mode")
      .then((v) => {
        if (v === "last") setDataMode("last");
      })
      .catch(() => {});
  }, []);

  const pct =
    t?.status === STATUS_COMPLETED
      ? 100
      : t && t.totalBytes > 0
        ? Math.min(100, (t.downloadedBytes / t.totalBytes) * 100)
        : 0;
  const active = t?.status === STATUS_DOWNLOADING;
  const status = t?.status ?? STATUS_PREPARING;
  const segs = t?.segments ?? [];
  const maxThreads = t?.maxSegments && t.maxSegments > 0 ? t.maxSegments : 0;
  const conns = t?.activeConns ?? 0;

  useEffect(() => {
    if (active && t && t.speedBps > 0) {
      lastActiveRef.current = {
        speedBps: t.speedBps,
        downloadedBytes: t.downloadedBytes,
        totalBytes: t.totalBytes,
      };
    }
  }, [active, t?.speedBps, t?.downloadedBytes, t?.totalBytes]);
  // 速度读数指数平滑（时间常数 0.8s，与主窗口同口径）：后端 800ms 窗口
  // 本身就在抖，26 条连接每段收尾时读数还会掉一截，直接上屏就是数字乱跳。
  const [smoothSpeed, setSmoothSpeed] = useState(0);
  const speedEmaRef = useRef<{ v: number; at: number } | null>(null);
  useEffect(() => {
    const raw = t?.speedBps ?? 0;
    if (!active || raw <= 0) {
      speedEmaRef.current = null;
      setSmoothSpeed(0);
      return;
    }
    const now = Date.now();
    const s = speedEmaRef.current;
    if (!s) {
      speedEmaRef.current = { v: raw, at: now };
      setSmoothSpeed(raw);
      return;
    }
    const dt = Math.max(0.05, (now - s.at) / 1000);
    const v = s.v + (raw - s.v) * (1 - Math.exp(-dt / 0.8));
    speedEmaRef.current = { v, at: now };
    setSmoothSpeed(Math.round(v));
  }, [active, t?.speedBps]);
  useEffect(() => {
    if (segs.length > 1) lastSegsRef.current = segs;
  }, [segs]);
  const displaySegs =
    (status === STATUS_COMPLETED || status === STATUS_FINALIZING) &&
    segs.length <= 1 &&
    lastSegsRef.current.length > 1
      ? lastSegsRef.current
      : segs;

  const closeSelf = useCallback(
    (why: "user" | "done" | "removed" | "vanished" = "user") => {
      if (closedRef.current) return;
      closedRef.current = true;
      // 埋点：区分「用户点关闭」「任务结束自动关」「任务被移除」「任务表里查不到」
      // 四条路径，排查弹窗提前消失时不用靠猜。
      void invoke("accel_popup_timing", {
        id: taskId,
        phase: why === "user" ? "close-request" : `close-request-${why}`,
        ms: Math.max(0, Date.now() - a.t0),
      }).catch(() => {});
      // 先隐藏，关窗命令只负责后台回收 WebView2。用户点取消/关闭时窗口必须
      // 在同一帧内消失，不能等 Rust 侧的 destroy 走完（Windows 上可达数百毫秒）。
      void win.hide().catch(() => {});
      // 同时带上窗口 label：任务已从占位 id 换绑成真实文件名时，只按 id 关不掉。
      void invoke("accel_popup_close", { id: taskId, label }).catch(() => {});
    },
    [a.t0, label, taskId, win],
  );

  // 这个 id 在任务表里出现过没有：出现过又没了 = 任务被移除，立刻关；
  // 从没出现过 = 可能正撞上「占位 id 换成真实文件名」的那一瞬，不能当场判死。
  const seenRef = useRef(false);
  useEffect(() => {
    if (task) seenRef.current = true;
  }, [task]);

  useEffect(() => {
    if (!ready || task) return;
    if (seenRef.current) {
      closeSelf("removed");
      return;
    }
    // v1.3.2 真机复现过：页面按占位 id 挂上任务屏，此时后端刚好完成换绑，
    // 任务表里只剩新 id，旧实现在这一帧就 closeSelf()，窗口被藏掉再也出不来
    // （同时投递两个任务，第二个的弹窗不见）。先等一小会儿再复核一次：
    // 窗口已换绑 → 什么都不做，外层会用新 id 重新挂载；仍查不到才关。
    let gone = false;
    const timer = window.setTimeout(async () => {
      const bound = await invoke<Assignment | null>("accel_popup_assignment", { label }).catch(
        () => null,
      );
      if (gone) return;
      if (bound && bound.taskId !== taskId) return;
      const list = await invoke<AccelTask[] | null>("accel_list").catch(() => null);
      // 读不到任务表不等于任务没了：这种时候宁可留着窗口，也不误关
      if (gone || !Array.isArray(list)) return;
      if (!list.some((item) => item.id === taskId)) closeSelf("vanished");
    }, VANISH_GRACE_MS);
    return () => {
      gone = true;
      window.clearTimeout(timer);
    };
  }, [ready, task, closeSelf, label, taskId]);

  useEffect(() => {
    // 数据收完（合并中 6）就开始收窗，不再等 sync/rename 完成后的 3。
    // 旧实现等到 COMPLETED 再等 500ms，大文件落盘慢时窗口会多留 1~2 秒。
    const finished = status === STATUS_COMPLETED || status === STATUS_FINALIZING;
    if (!finished || keepOpen) return;
    const timer = window.setTimeout(() => closeSelf("done"), 120);
    return () => window.clearTimeout(timer);
  }, [status, keepOpen, closeSelf]);

  const statusText = (() => {
    switch (status) {
      case STATUS_DOWNLOADING:
        return L.downloading;
      case STATUS_COMPLETED:
        return L.completed;
      case STATUS_FINALIZING:
        return L.merging;
      case STATUS_ERROR:
        return L.failed;
      case STATUS_PAUSED:
        return L.paused;
      case STATUS_PENDING:
        return L.pending;
      default:
        return L.preparing;
    }
  })();

  const statusClass =
    status === STATUS_ERROR
      ? "dlp-val--danger"
      : status === STATUS_COMPLETED
        ? "dlp-val--ok"
        : status === STATUS_PAUSED || status === STATUS_FINALIZING
          ? "dlp-val--warn"
          : "dlp-val--accent";

  // 窗口标题 = 正在下载的文件名（用户要求：链接下载的是哪个文件，窗口就叫哪个名）。
  // 百分比单独放在自绘标题栏的蓝色小徽章里，不挤占文件名。
  const title = t?.fileName || a.name;
  useEffect(() => {
    void win.setTitle(title).catch(() => {});
  }, [title, win]);

  const pctChip =
    status === STATUS_PREPARING || !t
      ? "--"
      : status === STATUS_FINALIZING
        ? "100%"
        : `${pct.toFixed(0)}%`;
  const totalText = t && t.totalBytes > 0 ? formatSizeNDM(t.totalBytes) : L.unknown;
  const downloadedText = t
    ? `${formatSizeNDM(t.downloadedBytes)}  ( ${pct.toFixed(2)} % )`
    : "—";
  // 「最后显示」：暂停后冻结暂停前一刻的速度，并按当前剩余字节算 ETA。
  const frozen = status === STATUS_PAUSED && dataMode === "last" ? lastActiveRef.current : null;
  const liveSpeed = active ? smoothSpeed : 0;
  const speedText = active && liveSpeed > 0
    ? formatSpeedNDM(liveSpeed, a.lang)
    : frozen
      ? formatSpeedNDM(frozen.speedBps, a.lang)
      : "--";
  const etaText =
    active && t && liveSpeed > 0 && t.totalBytes > t.downloadedBytes
      ? formatEta((t.totalBytes - t.downloadedBytes) / liveSpeed, a.lang)
      : frozen && frozen.speedBps > 0 && t && t.totalBytes > t.downloadedBytes
        ? formatEta((t.totalBytes - t.downloadedBytes) / frozen.speedBps, a.lang)
        : "--";
  const threadText = maxThreads > 0 ? `${maxThreads}` : `${L.auto} (${conns})`;
  // NDM 的 Segments 显示的是并发连接数；手选 24 就画 24 格，绝不把内部
  // 2N 个工作段（48）露成条形码，也不让“设置 24、显示 64”再次出现。
  const segCount = Math.max(1, maxThreads || conns || displaySegs.length || 1);
  const buckets = buildSegmentBuckets(
    t?.totalBytes ?? 0,
    segCount,
    displaySegs,
    status === STATUS_COMPLETED,
  );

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

  const pause = () => void run(() => invoke("accel_pause", { id: taskId }));
  const resume = () => void run(() => invoke("accel_resume", { id: taskId }));
  const cancel = () => {
    // 先消失再取消：关窗不等引擎收尾（取消是幂等的，收尾在后台）。
    closeSelf();
    void invoke("accel_cancel", { id: taskId, seq: t?.createdSeq }).catch(() => {});
  };
  const openFile = () =>
    void run(() =>
      invoke("accel_open_file", { path: joinPath(t?.saveDir || "", t?.fileName || a.name) }),
    );
  const openFolder = () =>
    void run(() =>
      invoke("accel_reveal_file", { path: joinPath(t?.saveDir || "", t?.fileName || a.name) }),
    );

  const Row = ({
    label,
    value,
    className,
    title: rowTitle,
  }: {
    label: string;
    value: string;
    className?: string;
    title?: string;
  }) => (
    <div className="dlp-row">
      <span className="dlp-label">{label}</span>
      <span className={`dlp-val ${className || ""}`} title={rowTitle ?? value}>
        {value}
      </span>
    </div>
  );

  const pctTone =
    status === STATUS_ERROR
      ? "is-danger"
      : status === STATUS_COMPLETED
        ? "is-ok"
        : status === STATUS_PAUSED || status === STATUS_FINALIZING
          ? "is-warn"
          : "is-accent";
  const fullUrl = t?.url || a.url;
  // 用户要求：弹窗只显示链接本体，不带 http(s):// 前缀（title 里仍保留完整 URL 便于复制/核对）。
  const displayUrl = fullUrl.replace(/^https?:\/\//i, "");

  return (
    <div className={`dlp ${a.dark ? "dlp--dark" : ""}`}>
      <div className="dlp-title" data-tauri-drag-region>
        <span className="dlp-title__icon" data-tauri-drag-region>
          <img src="/icon.png" alt="" width={16} height={16} draggable={false} />
        </span>
        <span className={`dlp-title__pct ${pctTone}`} data-tauri-drag-region>
          {pctChip}
        </span>
        <span className="dlp-title__name" title={t?.fileName || a.name} data-tauri-drag-region>
          {fileNameForDisplay(t?.fileName || a.name, 40)}
        </span>
        <button type="button" className="dlp-winbtn" aria-label="minimize" onClick={() => void win.minimize()}>
          ─
        </button>
        <button
          type="button"
          className="dlp-winbtn dlp-winbtn--close"
          aria-label="close"
          onClick={() => closeSelf()}
        >
          ✕
        </button>
      </div>

      <div className="dlp-tabs" role="tablist">
        {(
          [
            ["download", L.tabDownload],
            ["options", L.tabOptions],
            ["connections", L.tabConnections],
          ] as const
        ).map(([id, label]) => (
          <button
            key={id}
            type="button"
            role="tab"
            aria-selected={tab === id}
            className="dlp-tab"
            onClick={() => setTab(id)}
          >
            {label}
          </button>
        ))}
      </div>

      <div className="dlp-body">
        <div className="dlp-tabview">
          {tab === "download" && (
            <>
              <div className="dlp-link" title={fullUrl}>
                <span className="dlp-label">{L.link}</span>
                <span className="dlp-link__value">{displayUrl}</span>
              </div>

              <div className="dlp-fields">
                <Row label={L.status} value={statusText} className={statusClass} />
                <Row label={L.size} value={totalText} />
                <Row label={L.downloaded} value={downloadedText} />
                <Row
                  label={L.speed}
                  value={speedText}
                  className={active ? "dlp-val--speed" : undefined}
                />
                <Row label={L.eta} value={etaText} />
                <Row label={L.threads} value={threadText} />
              </div>

              <div
                className={`dlp-progress ${
                  status === STATUS_FINALIZING ? "dlp-progress--merging" : ""
                }`}
              >
                <i
                  style={{
                    width:
                      t && t.totalBytes > 0
                        ? `${status === STATUS_FINALIZING ? 100 : pct}%`
                        : "0%",
                  }}
                />
              </div>

              <div className="dlp-segline">
                Segments : <b>{segCount}</b>
              </div>
              <div className="dlp-segs" aria-hidden>
                {buckets.map((fill, i) => (
                  <span key={i} className={`dlp-seg ${fill >= 0.999 ? "is-done" : ""}`}>
                    <i style={{ width: `${fill * 100}%` }} />
                  </span>
                ))}
              </div>
            </>
          )}

          {tab === "options" && (
            <>
              <div className="dlp-fields">
                <Row label={L.saveDir} value={t?.saveDir || "—"} title={t?.saveDir || ""} />
                <Row label={L.fileName} value={t?.fileName || a.name} title={t?.fileName || a.name} />
                <Row label={L.afterDone} value={keepOpen ? L.keepOpen : L.autoClose} />
                <Row label={L.progressWindow} value={L.independent} />
              </div>
              <div className="dlp-hint">{L.optionsHint}</div>
            </>
          )}

          {tab === "connections" && (
            <>
              <div className="dlp-fields">
                <Row label={L.threads} value={threadText} />
                <Row label={L.currentConns} value={String(conns || "—")} />
                <Row label="Segments" value={String(segCount)} />
              </div>
              <div className="dlp-hint">{L.connHint}</div>
            </>
          )}
        </div>

        {actionError && (
          <div className="dlp-error" title={actionError}>
            {L.failedAction}: {actionError}
          </div>
        )}

        <div className="dlp-actions">
          {status === STATUS_COMPLETED ? (
            <>
              <button type="button" className="dlp-btn" disabled={busy} onClick={openFile}>
                {L.openFile}
              </button>
              <button
                type="button"
                className="dlp-btn dlp-btn--outline"
                disabled={busy}
                onClick={openFolder}
              >
                {L.openFolder}
              </button>
              <button type="button" className="dlp-btn dlp-btn--outline" onClick={() => closeSelf()}>
                {L.close}
              </button>
            </>
          ) : (
            <>
              {status === STATUS_PAUSED || status === STATUS_ERROR ? (
                <button type="button" className="dlp-btn" disabled={busy} onClick={resume}>
                  {status === STATUS_ERROR ? L.retry : L.resume}
                </button>
              ) : (
                <button type="button" className="dlp-btn" disabled={busy} onClick={pause}>
                  {L.pause}
                </button>
              )}
              <button type="button" className="dlp-btn dlp-btn--outline" onClick={cancel}>
                {L.cancel}
              </button>
            </>
          )}
        </div>
      </div>
    </div>
  );
}