"use client";

/**
 * NDM 式下载任务弹窗（独立窗口 /dl-popup?id=<taskId>）。
 *
 * 一个任务一个窗口：标题栏文件名、状态/大小/速度/剩余时间、分段块进度条、
 * 暂停/继续/取消。浏览器扩展交来的任务由后端自动开窗，主窗口不被打扰。
 * 任务被移除（accel-task-removed）时窗口自动关闭。
 *
 * 加载速度：后端开窗时注入一层极简骨架（见 src-tauri/src/dl_popup.rs），
 * WebView 首次绘制就有文件名/来源/状态；本页首帧画好后把骨架撤掉。
 * 模块求值/挂载/内容/首帧四个时刻都会回报后端打点（accel_popup_timing），
 * 便于真机量化「窗口出现 → 任务信息可见」。
 */

import { Box, Text, VStack, HStack, Button, IconButton, useColorModeValue } from "@chakra-ui/react";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useSearchParams } from "react-router-dom";
import { invoke } from "@tauri-apps/api/core";
import { join } from "@tauri-apps/api/path";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { useTranslation } from "react-i18next";
import { Minus, X, Pause, Play, RotateCcw, Trash2, FileCheck2, FolderOpen, Gauge, FileText } from "lucide-react";
import { useThemeColor } from "@/contexts/theme-color-context";
import { explainErrorText } from "@/lib/error-explain";
import {
  useAccelTasks,
  useSmoothedTasks,
  formatBytes,
  formatEta,
  formatSpeed,
  STATUS_COMPLETED,
  STATUS_DOWNLOADING,
  STATUS_ERROR,
  STATUS_PAUSED,
  STATUS_PREPARING,
} from "@/lib/accel-shared";

/** 本模块（路由页）被求值的时刻：bundle 已下载、解析并执行到这里 */
const PAGE_EVAL_AT = Date.now();

/** 撤掉后端注入的加载骨架（撤不掉也无妨，它 12s 后自己也会消失） */
function dropSkeleton() {
  const el = document.getElementById("dlp-skel");
  if (el) el.remove();
}

function Row({ label, value, valueColor, title }: { label: string; value: string; valueColor?: string; title?: string }) {
  const labelColor = useColorModeValue("gray.500", "gray.400");
  const fg = useColorModeValue("gray.800", "#f2f4f8");
  return (
    <HStack justify="space-between" align="start">
      <Text fontSize="13px" color={labelColor} flexShrink={0} w="104px">
        {label}
      </Text>
      <Text
        fontSize="13px"
        fontWeight="medium"
        color={valueColor || fg}
        wordBreak="break-all"
        textAlign="right"
        flex={1}
        title={title ?? value}
      >
        {value}
      </Text>
    </HStack>
  );
}

/** 长链接一行摘要：域名 + 末段文件名，完整链接放 title 悬停展示 */
function summarizeUrl(raw: string): string {
  if (!raw) return "";
  try {
    const u = new URL(raw);
    const last = u.pathname.split("/").filter(Boolean).pop();
    return last ? u.host + "/…/" + last : u.host;
  } catch {
    return raw;
  }
}

export default function DlPopupPage() {
  const { t } = useTranslation();
  const [params] = useSearchParams();
  const taskId = params.get("id") || "";
  const urlName = params.get("name") || "";
  const { tasks: taskMap, ready, onRemoved } = useAccelTasks(taskId || undefined);
  // 逐帧平滑快照：后端约 200ms 一帧，直接画会一段一段跳；这里换成 rAF 连续逼近后的任务，
  // 组件后续所有 downloadedBytes/segments 取值都已经是平滑值（status 等非数值字段原样透传）。
  const smoothed = useSmoothedTasks(taskMap);
  const task = (taskId && smoothed[taskId]) || taskMap[taskId];
  const { getActiveColor, getHoverColor, getContrastTextColor } = useThemeColor();
  const themeColor = getActiveColor();
  const contrastText = getContrastTextColor();

  // 暂停/继续失败必须让用户看见明文原因（旧实现 catch(() => {}) 全吞了）
  const [busy, setBusy] = useState<"" | "pause" | "resume">("");
  const [actionError, setActionError] = useState("");

  // 加载耗时打点：t0 由后端开窗时写进 URL
  const t0 = Number(params.get("t0") || 0) || 0;
  const tMount = useMemo(() => Date.now(), []);
  const timingSent = useRef(false);
  useEffect(() => {
    if (!t0) return;
    void invoke("accel_popup_timing", { id: taskId, phase: "bundle", ms: PAGE_EVAL_AT - t0 }).catch(() => {});
    void invoke("accel_popup_timing", { id: taskId, phase: "mount", ms: tMount - t0 }).catch(() => {});
  }, [t0, taskId, tMount]);
  useEffect(() => {
    if (!t0 || !task || timingSent.current) return;
    timingSent.current = true;
    requestAnimationFrame(() =>
      requestAnimationFrame(() => {
        void invoke("accel_popup_timing", { id: taskId, phase: "content", ms: Date.now() - t0 }).catch(() => {});
      }),
    );
  }, [t0, taskId, task]);

  // 首帧画好（真实界面已在屏上）→ 撤掉后端注入的骨架，并记下撤骨架的时刻
  useEffect(() => {
    const raf = requestAnimationFrame(() =>
      requestAnimationFrame(() => {
        dropSkeleton();
        if (t0) {
          void invoke("accel_popup_timing", { id: taskId, phase: "paint", ms: Date.now() - t0 }).catch(() => {});
        }
      }),
    );
    return () => cancelAnimationFrame(raf);
  }, [t0, taskId]);

  const bg = useColorModeValue("#ffffff", "#1c1e24");
  const cardBg = useColorModeValue("rgba(0,0,0,0.03)", "rgba(255,255,255,0.04)");
  const borderColor = useColorModeValue("rgba(0,0,0,0.08)", "rgba(255,255,255,0.09)");
  const trackBg = useColorModeValue("gray.100", "#2a2d36");
  const pendingSegBg = useColorModeValue("gray.200", "#3a3d47");
  const subText = useColorModeValue("gray.500", "gray.400");
  const fg = useColorModeValue("gray.800", "#f2f4f8");
  const titlebarBg = useColorModeValue("rgba(0,0,0,0.02)", "rgba(255,255,255,0.03)");

  const win = useMemo(() => getCurrentWindow(), []);
  // 先 hide 再 close：WebView2 销毁要几百毫秒，等它关完用户看到的就是"点了没反应"。
  // 先隐藏，视觉上立刻消失；销毁在后台继续，不影响下一次开窗。
  const closeWin = useCallback(() => {
    // 先 hide：视觉上立刻消失，不等待 WebView 销毁。
    void win.hide().catch(() => {});
    void win.close().catch(() => {});
  }, [win]);
  const minimizeWin = () => void win.minimize();

  // 「下载后不关闭窗口」是后端设置（settings.json 的 accel_keep_window_open）。
  // 勾选时下载弹窗完成后必须留着，让用户点「打开文件」；取消勾选才自动关。
  const [keepOpen, setKeepOpen] = useState(true);
  useEffect(() => {
    invoke<boolean>("get_keep_open_after_download")
      .then((v) => setKeepOpen(v !== false))
      .catch(() => {});
  }, []);

  /** 统一动作入口：失败一律翻成明文原因挂到界面上，console 留原文便于排查 */
  const runAction = useCallback(
    async (kind: "pause" | "resume" | "cancel" | "open" | "reveal", fn: () => Promise<unknown>) => {
      if (kind === "pause" || kind === "resume") setBusy(kind);
      setActionError("");
      try {
        await fn();
      } catch (e) {
        console.error("[dl-popup] " + kind + " failed:", e);
        setActionError(explainErrorText(e));
      } finally {
        if (kind === "pause" || kind === "resume") setBusy("");
      }
    },
    [],
  );

  // 任务被移除（取消）→ 自动关窗；已完成停留，让用户打开文件
  useEffect(() => {
    if (!taskId) return;
    return onRemoved((id) => {
      if (id === taskId) closeWin();
    });
  }, [taskId, onRemoved, closeWin]);

  // 任务可能已被移除/不存在：提示后自动关窗（首次快照没回来前不算"没了"）
  const removed = Boolean(taskId) && ready && !task;

  // 兜底关窗：占位任务被重注册替换、或移除事件在弹窗注册监听前到达时，
  // 旧弹窗（taskId 已失效）不会收到事件，这里按"任务已不存在"自动关掉。
  useEffect(() => {
    if (!removed) return;
    // 任务已不存在：立即关窗，不再让用户看到 1.2 秒「任务不存在」提示。
    void win.close();
    const timer = 0;
    return () => window.clearTimeout(timer);
  }, [removed, win]);

  // 任务 id 缺失（URL 参数丢失）→ 立即关窗，杜绝空白僵尸窗。
  useEffect(() => {
    if (taskId) return;
    void win.close();
  }, [taskId, win]);

  // 兜底：12 秒仍未加载到任何任务（查询挂死等异常）→ 关窗，不给用户看白板。
  const taskRef = useRef<typeof task>(null);
  taskRef.current = task;
  useEffect(() => {
    const timer = window.setTimeout(() => {
      if (!taskRef.current) void win.close();
    }, 12000);
    return () => window.clearTimeout(timer);
  }, [win]);

  // 下载完成 → 勾选「不关闭窗口」时保留弹窗；未勾选时立即关（旧实现固定等
  // 1.5 秒，导致用户以为关闭慢，且勾选了也照样被关）。
  useEffect(() => {
    if (task?.status !== STATUS_COMPLETED) return;
    if (keepOpen) return;
    // 下载完成且未勾选「保留窗口」：立即关闭下载窗口（不是应用窗口）。
    closeWin();
    const timer = 0;
    return () => window.clearTimeout(timer);
  }, [task?.status, keepOpen, closeWin]);

  // task 已是平滑快照（useSmoothedTasks），这里的 pct 天然逐帧连续，
  // 不再需要组件内自写的 EMA 块；也不要给 width 叠 CSS transition（会和逐帧插值打架）。
  const pct =
    task && task.totalBytes > 0
      ? Math.min(100, (task.downloadedBytes / task.totalBytes) * 100)
      : 0;
  const active = task?.status === STATUS_DOWNLOADING;
  const eta =
    active && task && task.speedBps > 0 && task.totalBytes > task.downloadedBytes
      ? formatEta((task.totalBytes - task.downloadedBytes) / task.speedBps)
      : "--";
  const segs = task?.segments ?? [];
  // 标题：任务快照还没回来时先用后端写进 URL 的文件名，避免标题栏空着
  const titleName = task?.fileName || urlName || taskId || "Lunath Download Tool";

  const statusText = (() => {
    if (!task) return t("downloadAccel.status.preparing");
    switch (task.status) {
      case STATUS_DOWNLOADING:
        return t("downloadAccel.status.downloading");
      case STATUS_COMPLETED:
        return t("downloadAccel.status.completed");
      case STATUS_ERROR:
        return task.errorMessage || t("downloadAccel.status.error");
      case STATUS_PAUSED:
        return t("downloadAccel.status.paused");
      case STATUS_PREPARING:
        return t("downloadAccel.status.preparing");
      default:
        return t("downloadAccel.status.preparing");
    }
  })();
  const statusColor = removed
    ? "#e05a5a"
    : task?.status === STATUS_ERROR
      ? "#e05a5a"
      : task?.status === STATUS_COMPLETED
        ? "#35c86a"
        : active
          ? themeColor
          : "#e8a33d";

  // 准备中也能暂停：后端把暂停意图跨探测阶段保留，不会出现"点了没反应"
  const canPause =
    !!task && (task.status === STATUS_DOWNLOADING || task.status === STATUS_PREPARING);
  const canResume = !!task && (task.status === STATUS_PAUSED || task.status === STATUS_ERROR);

  return (
    <Box w="100vw" h="100vh" bg={bg} overflow="hidden" userSelect="none" display="flex" flexDirection="column">
      {/* 自绘标题栏：可拖拽 + 最小化 + 关闭 */}
      <HStack
        h="40px"
        px={3}
        bg={titlebarBg}
        borderBottom="1px solid"
        borderColor={borderColor}
        spacing={2}
        data-tauri-drag-region
        cursor="default"
      >
        <Gauge size={15} color={active ? themeColor : subText} data-tauri-drag-region />
        {/* 10：文件名前加文件图标，一眼识别这是下载任务窗口 */}
        <FileText size={14} color={subText} data-tauri-drag-region />
        <Text
          fontSize="13px"
          fontWeight="semibold"
          color={fg}
          flex={1}
          isTruncated
          data-tauri-drag-region
          title={titleName}
        >
          {titleName}
        </Text>
        <IconButton
          aria-label="minimize"
          icon={<Minus size={14} />}
          size="xs"
          variant="ghost"
          onClick={minimizeWin}
        />
        <IconButton
          aria-label="close"
          icon={<X size={14} />}
          size="xs"
          variant="ghost"
          _hover={{ bg: "rgba(224,90,90,0.18)", color: "#e05a5a" }}
          onClick={closeWin}
        />
      </HStack>

      <VStack flex={1} minH={0} align="stretch" spacing={0} p={4} pb={3} overflow="hidden">
        {removed ? null : (
          <>
            {/* 不设 flex=1：内容有多高就占多高，避免把操作区顶到窗口底部而中间留一大片空白 */}
            <VStack align="stretch" spacing={4} minH={0} overflowY="auto">
            {/* 信息区 */}
            <VStack align="stretch" spacing={2} bg={cardBg} borderRadius="10px" p={3}>
              <Row
                label={t("downloadAccel.popupUrl")}
                value={summarizeUrl(task?.url || "")}
                title={task?.url || undefined}
              />
              <Row label={t("downloadAccel.popupStatus")} value={statusText} valueColor={statusColor} />
              <Row
                label={t("downloadAccel.popupSize")}
                value={
                  task
                    ? task.totalBytes > 0
                      ? formatBytes(task.downloadedBytes) + " / " + formatBytes(task.totalBytes)
                      : formatBytes(task.downloadedBytes) + " · " + t("downloadAccel.popupSizeUnknown")
                    : "—"
                }
              />
              <Row
                label={t("downloadAccel.popupSpeed")}
                value={active ? formatSpeed(task?.speedBps || 0) : "--"}
                valueColor={active ? themeColor : undefined}
              />
              <Row label={t("downloadAccel.popupEta")} value={eta} />
              <Row
                label={task && ((task.maxSegments || 0) > 0 || (task.activeConns || 0) > 0) ? t("downloadAccel.threadsLabel") : t("downloadAccel.popupSegments")}
                value={
                  task && ((task.maxSegments || 0) > 0 || (task.activeConns || 0) > 0)
                    ? // 手选线程/有真实连接数：只报线程数（不再暴露内部分段数量，
                      // 否则 24 线程会显示成「分段 ×114」，被误读成 114 线程）
                      t("downloadAccel.threadsCount", { count: task.maxSegments || task.activeConns }) +
                      (task.activeConns ? " · " + t("downloadAccel.activeConnections") + " ≈" + task.activeConns : "")
                    : segs.length > 0 && active
                      ? t("downloadAccel.popupSegmentsCount", { count: segs.length }) +
                        (task?.activeConns ? " · " + t("downloadAccel.activeConnections") + " ≈" + task.activeConns : "")
                      : segs.length > 0
                        ? t("downloadAccel.popupSegmentsCount", { count: segs.length })
                        : "--"
                }
              />
            </VStack>

            {/* 分段块进度条（NDM 风格：一块一段） */}
            <Box>
              <Box h="16px" w="100%" bg={trackBg} borderRadius="6px" overflow="hidden" className={task && task.totalBytes <= 0 ? "accel-indeterminate" : undefined}>
                <Box
                  h="100%"
                  w={task && task.totalBytes > 0 ? pct + "%" : "30%"}
                  background={"linear-gradient(90deg, " + getHoverColor() + ", " + themeColor + ")"}
                />
              </Box>
              {segs.length > 1 && (
                <>
                  <HStack spacing={0.5} mt={2} h="14px" w="100%">
                    {segs.map((seg) => {
                      const span = seg.endByte - seg.startByte + 1;
                      const fillPct =
                        span > 0 ? Math.min(100, (seg.downloadedBytes / span) * 100) : 0;
                      const done = fillPct >= 99.5;
                      return (
                        <Box
                          key={seg.index}
                          h="100%"
                          flex={Math.max(span, 1)}
                          bg={pendingSegBg}
                          borderRadius="3px"
                          overflow="hidden"
                        >
                          <Box
                            h="100%"
                            w={fillPct + "%"}
                            bg={themeColor}
                            opacity={done ? 1 : 0.7}
                          />
                        </Box>
                      );
                    })}
                  </HStack>
                </>
              )}
              <Text fontSize="xs" color={subText} mt={2} textAlign="center">
                {task && task.totalBytes > 0 ? pct.toFixed(1) + "%" : t("downloadAccel.popupSizeUnknown")}
              </Text>
            </Box>

            </VStack>
            {/* 操作区：固定在窗口底部，不随内容区滚动 */}
            {actionError && (
              <Text
                fontSize="xs"
                color="#e05a5a"
                pt={2}
                title={actionError}
                noOfLines={3}
                textAlign="center"
              >
                {t("downloadAccel.actionFailed") + "：" + actionError}
              </Text>
            )}
            <HStack spacing={3} justify="center" pt={3} px={1} flexShrink={0}>
              {canPause && (
                <Button
                  size="sm"
                  variant="outline"
                  borderColor={borderColor}
                  color={fg}
                  leftIcon={<Pause size={13} />}
                  isLoading={busy === "pause"}
                  loadingText={t("downloadAccel.pausing")}
                  onClick={() => void runAction("pause", () => invoke("accel_pause", { id: task.id }))}
                >
                  {t("downloadAccel.pause")}
                </Button>
              )}
              {canResume && (
                <Button
                  size="sm"
                  variant="outline"
                  borderColor={borderColor}
                  color={fg}
                  leftIcon={task.status === STATUS_ERROR ? <RotateCcw size={13} /> : <Play size={13} />}
                  isLoading={busy === "resume"}
                  loadingText={t("downloadAccel.resuming")}
                  onClick={() => void runAction("resume", () => invoke("accel_resume", { id: task.id }))}
                >
                  {task.status === STATUS_ERROR ? t("downloadAccel.popupRetry") : t("downloadAccel.resume")}
                </Button>
              )}
              {task?.status === STATUS_COMPLETED && (
                <>
                  <Button
                    size="sm"
                    bg={themeColor}
                    color={contrastText}
                    _hover={{ opacity: 0.85 }}
                    leftIcon={<FileCheck2 size={13} />}
                    onClick={() =>
                      void runAction("open", () =>
                        join(task.saveDir, task.fileName).then((p) => invoke("accel_open_file", { path: p })),
                      )
                    }
                  >
                    {t("downloadAccel.openFile")}
                  </Button>
                  <Button
                    size="sm"
                    variant="outline"
                    borderColor={borderColor}
                    color={fg}
                    leftIcon={<FolderOpen size={13} />}
                    onClick={() =>
                      void runAction("reveal", () =>
                        join(task.saveDir, task.fileName).then((p) => invoke("accel_reveal_file", { path: p })),
                      )
                    }
                  >
                    {t("downloadAccel.openFolder")}
                  </Button>
                </>
              )}
              {task && task.status !== STATUS_COMPLETED && (
                <Button
                  size="sm"
                  variant="ghost"
                  color="#e05a5a"
                  leftIcon={<Trash2 size={13} />}
                  onClick={() => { closeWin(); void invoke("accel_cancel", { id: task.id }).catch(() => {}); }}
                >
                  {t("downloadAccel.cancel")}
                </Button>
              )}
              {(!task || task.status === STATUS_COMPLETED) && (
                <Button size="sm" variant="ghost" color={subText} onClick={closeWin}>
                  {t("downloadAccel.popupClose")}
                </Button>
              )}
            </HStack>
            </>
        )}
      </VStack>
    </Box>
  );
}
