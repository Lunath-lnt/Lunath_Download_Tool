/**
 * 下载历史详情独立窗口。
 *
 * 所有数据由主窗口通过查询参数带入（历史记录来自后端 JSON，峰值/最低/平均
 * 来自主窗口的 localStorage 采样；URL 原样展示）。窗口自带细标题栏，
 * 与下载弹窗同一套视觉。
 */
import { useEffect, useMemo, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import { fileNameForDisplay } from "@/lib/accel-shared";
import "../popup/popup.css";
import "./history.css";

const T = {
  zh: {
    title: "下载详情",
    file: "文件",
    speed: "速度",
    connections: "连接",
    link: "链接",
    fileName: "文件名",
    status: "状态",
    size: "文件大小",
    saveDir: "保存位置",
    finishedAt: "完成时间",
    elapsed: "用时",
    avg: "平均速度",
    peak: "峰值速度",
    low: "最低速度",
    threads: "线程设置",
    maxSeg: "最高分段",
    auto: "自动",
    completed: "已完成",
    cancelled: "已取消",
    failed: "失败",
    openFile: "打开文件",
    openFolder: "打开所在目录",
    close: "关闭",
    copy: "复制链接",
    copied: "已复制",
    noData: "—",
    second: "秒",
    minute: "分",
    hour: "小时",
  },
  en: {
    title: "Download details",
    file: "File",
    speed: "Speed",
    connections: "Connections",
    link: "URL",
    fileName: "File name",
    status: "Status",
    size: "File size",
    saveDir: "Save to",
    finishedAt: "Finished",
    elapsed: "Elapsed",
    avg: "Average",
    peak: "Peak",
    low: "Lowest",
    threads: "Threads",
    maxSeg: "Max segments",
    auto: "Auto",
    completed: "Completed",
    cancelled: "Cancelled",
    failed: "Failed",
    openFile: "Open file",
    openFolder: "Show in folder",
    close: "Close",
    copy: "Copy URL",
    copied: "Copied",
    noData: "—",
    second: "s",
    minute: "min",
    hour: "h",
  },
};

function formatSize(n: number): string {
  if (!Number.isFinite(n) || n <= 0) return "0 B";
  const units = ["B", "KB", "MB", "GB", "TB"];
  let v = n;
  let i = 0;
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024;
    i++;
  }
  return i === 0 ? `${Math.round(v)} B` : `${v.toFixed(3)} ${units[i]}`;
}

function formatSpeedSI(bps: number): string {
  if (!bps || bps <= 0 || !Number.isFinite(bps)) return "0 KB/s";
  const units = ["B/s", "KB/s", "MB/s", "GB/s"];
  let v = bps;
  let i = 0;
  while (v >= 1000 && i < units.length - 1) {
    v /= 1000;
    i++;
  }
  return `${v >= 100 || i === 0 ? Math.round(v) : v.toFixed(1)} ${units[i]}`;
}

function formatDuration(sec: number, lang: "zh" | "en"): string {
  const L = T[lang];
  if (!Number.isFinite(sec) || sec <= 0) return `0 ${L.second}`;
  if (sec < 60) return `${sec.toFixed(1)}${L.second}`;
  const s = Math.round(sec);
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const rest = s % 60;
  if (h > 0) return `${h}${L.hour} ${m}${L.minute}`;
  return rest > 0 ? `${m}${L.minute} ${rest}${L.second}` : `${m}${L.minute}`;
}

function joinPath(dir: string, name: string): string {
  const sep = dir.includes("/") && !dir.includes("\\") ? "/" : "\\";
  return dir.endsWith(sep) ? dir + name : dir + sep + name;
}

export function HistoryApp() {
  const q = useMemo(() => new URLSearchParams(window.location.search), []);
  const lang: "zh" | "en" = q.get("lang") === "en" ? "en" : "zh";
  const L = T[lang];
  const dark = q.get("theme") === "dark";
  const win = useMemo(() => getCurrentWindow(), []);
  const [busy, setBusy] = useState(false);
  const [copied, setCopied] = useState(false);

  const fileName = q.get("fileName") || q.get("id") || "";
  const url = q.get("url") || "";
  const saveDir = q.get("saveDir") || "";
  const status = q.get("status") || "failed";
  const size = Number(q.get("size")) || 0;
  const elapsedMs = Number(q.get("elapsedMs")) || 0;
  const elapsed = elapsedMs > 0 ? elapsedMs / 1000 : Number(q.get("elapsedSec")) || 0;
  const finishedAt = Number(q.get("finishedAt")) || 0;
  const peak = Number(q.get("peak")) || 0;
  const low = Number(q.get("low")) || 0;
  const avgParam = Number(q.get("avg")) || 0;
  const maxSeg = Number(q.get("maxSeg")) || 0;
  const peakConns = Number(q.get("peakConns")) || 0;
  const avg = avgParam > 0 ? avgParam : size > 0 && elapsed > 0 ? size / elapsed : 0;
  const maxSegmentShown = peakConns > 0 ? peakConns : maxSeg;

  useEffect(() => {
    document.body.classList.toggle("dark", dark);
    document.documentElement.style.colorScheme = dark ? "dark" : "light";
    void win.setTitle(L.title).catch(() => {});
  }, [dark, L.title, win]);

  const statusText =
    status === "completed" ? L.completed : status === "cancelled" ? L.cancelled : L.failed;
  const statusClass =
    status === "completed"
      ? "dlp-val--ok"
      : status === "cancelled"
        ? "dlp-val--warn"
        : "dlp-val--danger";

  const path = saveDir && fileName ? joinPath(saveDir, fileName) : "";

  const run = async (fn: () => Promise<unknown>) => {
    setBusy(true);
    try {
      await fn();
    } finally {
      setBusy(false);
    }
  };

  const copyUrl = async () => {
    if (!url) return;
    try {
      await writeText(url);
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1400);
    } catch {
      /* 剪贴板失败不阻塞查看 */
    }
  };

  const Row = ({ label, value, className }: { label: string; value: string; className?: string }) => (
    <div className="dlp-row">
      <span className="dlp-label">{label}</span>
      <span className={`dlp-val ${className || ""}`} title={value}>
        {value}
      </span>
    </div>
  );

  return (
    <div className={`dlp ${dark ? "dlp--dark" : ""}`}>
      <div className="dlp-title" data-tauri-drag-region>
        <span className="dlp-title__icon" data-tauri-drag-region>
          <img src="/icon.png" alt="" width={16} height={16} draggable={false} />
        </span>
        <span className="dlp-title__name" data-tauri-drag-region title={fileName}>
          {L.title} · {fileNameForDisplay(fileName || L.noData, 38)}
        </span>
        <button type="button" className="dlp-winbtn" aria-label="minimize" onClick={() => void win.minimize()}>
          ─
        </button>
        <button
          type="button"
          className="dlp-winbtn dlp-winbtn--close"
          aria-label="close"
          onClick={() => void win.close()}
        >
          ✕
        </button>
      </div>

      <div className="his-body">
        <div className="his-head">
          <div className="his-name" title={fileName}>
            {fileNameForDisplay(fileName || L.noData, 52)}
          </div>
          <div className={`his-badge his-badge--${status}`}>{statusText}</div>
        </div>

        <div className="his-stats">
          <div className="his-stat">
            <span className="his-stat__label">{L.avg}</span>
            <span className="his-stat__value his-stat__value--accent">
              {avg > 0 ? formatSpeedSI(avg) : L.noData}
            </span>
          </div>
          <div className="his-stat">
            <span className="his-stat__label">{L.peak}</span>
            <span className="his-stat__value">{peak > 0 ? formatSpeedSI(peak) : L.noData}</span>
          </div>
          <div className="his-stat">
            <span className="his-stat__label">{L.low}</span>
            <span className="his-stat__value">{low > 0 ? formatSpeedSI(low) : L.noData}</span>
          </div>
        </div>

        <div className="dlp-card">
          <Row label={L.size} value={size > 0 ? formatSize(size) : L.noData} />
          <Row label={L.saveDir} value={saveDir || L.noData} />
          <Row label={L.finishedAt} value={finishedAt > 0 ? new Date(finishedAt).toLocaleString() : L.noData} />
          <Row label={L.elapsed} value={elapsed > 0 ? formatDuration(elapsed, lang) : L.noData} />
          <Row
            label={L.threads}
            value={maxSeg > 0 ? String(maxSeg) : L.auto}
          />
          <Row
            label={L.maxSeg}
            value={maxSegmentShown > 0 ? String(maxSegmentShown) : L.noData}
            className="dlp-val--accent"
          />
        </div>

        <div className="his-linkbox">
          <div className="his-linkbox__head">
            <span>{L.link}</span>
            <button type="button" className="his-copy" onClick={() => void copyUrl()}>
              {copied ? L.copied : L.copy}
            </button>
          </div>
          <div className="his-link" title={url}>
            {url || L.noData}
          </div>
        </div>

        <div className="dlp-actions his-actions">
          {status === "completed" && path && (
            <>
              <button
                type="button"
                className="dlp-btn"
                disabled={busy}
                onClick={() => void run(() => invoke("accel_open_file", { path }))}
              >
                {L.openFile}
              </button>
              <button
                type="button"
                className="dlp-btn dlp-btn--outline"
                disabled={busy}
                onClick={() => void run(() => invoke("accel_reveal_file", { path }))}
              >
                {L.openFolder}
              </button>
            </>
          )}
          <button type="button" className="dlp-btn dlp-btn--outline" onClick={() => void win.close()}>
            {L.close}
          </button>
        </div>
      </div>
    </div>
  );
}