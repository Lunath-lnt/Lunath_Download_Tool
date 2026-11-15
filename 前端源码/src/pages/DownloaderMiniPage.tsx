"use client";

/**
 * 分体式下载器小窗（--downloader 启动模式，NDM 主窗口形态）。
 *
 * 开机自启可选「仅启动下载器」：不加载完整主界面，直接进这个紧凑窗口 ——
 * 顶部链接栏 + 线程档位 + 任务列表 + 历史记录，右上角提供「打开完整版」入口。
 * 主窗口关灯规则一致：点关闭 = 退出（后端 wire_main_window 已按模式切换）。
 */

import {
  Box,
  Text,
  HStack,
  VStack,
  Input,
  Button,
  Badge,
  IconButton,
  Tooltip,
  useColorModeValue,
} from "@chakra-ui/react";
import { useCallback, useEffect, useMemo, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { join } from "@tauri-apps/api/path";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { store } from "@/lib/store";
import { useTranslation } from "react-i18next";
import {
  Minus,
  X,
  Link2,
  Pause,
  Play,
  Trash2,
  DownloadCloud,
  CheckCircle2,
  AlertCircle,
  Loader2,
  FileCheck2,
  RotateCcw,
  FolderOpen,
  History,
} from "lucide-react";
import { useThemeColor } from "@/contexts/theme-color-context";
import { ACCEL_THREAD_OPTIONS, loadAccelThreads, saveAccelThreads } from "@/lib/accel-threads";
import { CustomSelect } from "@/components/special/custom-select";
import {
  clearDownloadHistory,
  fetchDownloadHistory,
  formatHistoryElapsed,
  formatHistorySize,
  formatHistoryTime,
  type DownloadHistoryItem,
} from "@/lib/download-history";
import {
  useAccelTasks,
  formatBytes,
  formatEta,
  formatSpeed,
  STATUS_COMPLETED,
  STATUS_DOWNLOADING,
  STATUS_ERROR,
  STATUS_PAUSED,
  STATUS_PREPARING,
  STATUS_PENDING,
  friendlyStartError,
} from "@/lib/accel-shared";

export default function DownloaderMiniPage() {
  const { t } = useTranslation();
  const { getActiveColor, getContrastTextColor } = useThemeColor();
  const themeColor = getActiveColor();
  const contrastText = getContrastTextColor();

  const bg = useColorModeValue("#f7f8fa", "#17181c");
  const cardBg = useColorModeValue("#ffffff", "#22242b");
  const borderColor = useColorModeValue("rgba(0,0,0,0.08)", "rgba(255,255,255,0.09)");
  const titlebarBg = useColorModeValue("#ffffff", "#1c1e24");
  const fg = useColorModeValue("gray.800", "#f2f4f8");
  const subText = useColorModeValue("gray.500", "gray.400");
  const trackBg = useColorModeValue("gray.100", "#2a2d36");
  const pendingSegBg = useColorModeValue("gray.200", "#3a3d47");

  const win = useMemo(() => getCurrentWindow(), []);
  const [url, setUrl] = useState("");
  const [threads, setThreads] = useState(0);
  const [starting, setStarting] = useState(false);
  const [error, setError] = useState("");
  const [modeOffHint, setModeOffHint] = useState(false);
  const { tasks } = useAccelTasks();
  const [history, setHistory] = useState<DownloadHistoryItem[]>([]);

  const refreshHistory = useCallback(
    async () => setHistory(await fetchDownloadHistory().catch(() => [])),
    []
  );

  // 进度展示模式选了「不展示」时提醒用户去哪看进度（下载时任何窗口都不会弹）
  useEffect(() => {
    store.get<string>("accel_progress_mode").then((v) => setModeOffHint(v === "off")).catch(() => {});
  }, []);

  useEffect(() => {
    loadAccelThreads().then((s) => setThreads(s.value)).catch(() => {});
    refreshHistory();
  }, [refreshHistory]);

  const handleStart = useCallback(async () => {
    const target = url.trim();
    if (!target || starting) return;
    if (!/^https?:\/\//i.test(target)) {
      setError(t("downloadAccel.miniInvalidUrl"));
      return;
    }
    setStarting(true);
    setError("");
    try {
      await invoke("accel_start", { url: target, fileName: null, saveDir: null, maxSegments: threads });
      setUrl("");
    } catch (e) {
      setError(friendlyStartError(e));
    } finally {
      setStarting(false);
    }
  }, [url, starting, threads]);

  const taskList = Object.values(tasks).sort((a, b) => {
    // 进行中的排前面，其余按进度
    const rank = (s: number) => (s === STATUS_DOWNLOADING || s === STATUS_PREPARING ? 1 : 0);
    return rank(b.status) - rank(a.status);
  });

  const hasActive = taskList.some(
    (tk) => tk.status === STATUS_DOWNLOADING || tk.status === STATUS_PREPARING || tk.status === STATUS_PAUSED
  );

  // 终态签名（完成/失败，含取消移除后从列表消失）变化时刷新历史
  const finalKey = taskList
    .filter((tk) => tk.status === STATUS_COMPLETED || tk.status === STATUS_ERROR)
    .map((tk) => `${tk.id}:${tk.status}`)
    .sort()
    .join("|");
  useEffect(() => {
    if (!finalKey) return;
    void refreshHistory();
  }, [finalKey, refreshHistory]);



  return (
    <Box w="100vw" h="100vh" bg={bg} overflow="hidden" userSelect="none" display="flex" flexDirection="column">
      {/* 标题栏 */}
      <HStack
        h="42px"
        px={3}
        bg={titlebarBg}
        borderBottom="1px solid"
        borderColor={borderColor}
        data-tauri-drag-region
        flexShrink={0}
      >
        <DownloadCloud size={15} color={themeColor} data-tauri-drag-region />
        <Text fontSize="13px" fontWeight="bold" color={fg} data-tauri-drag-region>
          {t("downloadAccel.miniTitle")}
        </Text>
        <Text fontSize="11px" color={subText} data-tauri-drag-region>
          Lunath Download Tool
        </Text>
        <HStack flex={1} justify="flex-end" spacing={1}>

          <IconButton
            aria-label="minimize"
            icon={<Minus size={14} />}
            size="xs"
            variant="ghost"
            onClick={() => void win.minimize()}
          />
          <IconButton
            aria-label="close"
            icon={<X size={14} />}
            size="xs"
            variant="ghost"
            _hover={{ bg: "rgba(224,90,90,0.18)", color: "#e05a5a" }}
            onClick={() => {
              if (hasActive && !window.confirm(t("downloadAccel.miniCloseConfirm"))) return;
              void win.close();
            }}
          />
        </HStack>
      </HStack>

      {/* 新建下载：固定在标题栏下，不随任务/历史滚动，长列表也一直在 */}
      <VStack align="stretch" spacing={2} px={3} pt={3} flexShrink={0}>
        <HStack spacing={2}>
          <Input
            placeholder={t("downloadAccel.miniUrlPlaceholder")}
            value={url}
            onChange={(e) => setUrl(e.target.value)}
            size="sm"
            flex={1}
            _focus={{ borderColor: themeColor, boxShadow: `0 0 0 1px ${themeColor}` }}
            onKeyDown={(e) => e.key === "Enter" && void handleStart()}
          />
          <CustomSelect
            value={String(threads)}
            onChange={(v) => {
              const n = Number(v);
              setThreads(n);
              void saveAccelThreads(n);
            }}
            options={ACCEL_THREAD_OPTIONS.map((n) => ({
              value: String(n),
              label: n === 0 ? t("downloadAccel.threadsAuto") : t("downloadAccel.threadsCount", { count: n }),
            }))}
            width="140px"
          />
          <Button
            size="sm"
            leftIcon={<Link2 size={13} />}
            bg={themeColor}
            color={contrastText}
            _hover={{ opacity: 0.85 }}
            isLoading={starting}
            isDisabled={!url.trim()}
            onClick={() => void handleStart()}
            px={4}
            flexShrink={0}
          >
            {t("downloadAccel.start")}
          </Button>
        </HStack>
        {error && (
          <Text fontSize="xs" color="red.400" noOfLines={2}>
            {error}
          </Text>
        )}
        {modeOffHint && (
          <Text fontSize="xs" color={subText} noOfLines={2}>
            {t("downloadAccel.miniModeOffHint")}
          </Text>
        )}
      </VStack>

      {/* 任务与历史：滚动区 */}
      <VStack align="stretch" spacing={3} px={3} pb={3} flex={1} overflowY="auto" minW={0}>
        {/* 任务列表 */}
        {taskList.length === 0 ? (
          <VStack spacing={2} py={8} opacity={0.7}>
            <DownloadCloud size={26} color={subText} />
            <Text fontSize="xs" color={subText}>
              {t("downloadAccel.miniEmpty")}
            </Text>
          </VStack>
        ) : (
          <VStack align="stretch" spacing={2}>
            {taskList.map((task) => {
              const pct =
                task.totalBytes > 0 ? Math.min(100, (task.downloadedBytes / task.totalBytes) * 100) : 0;
              const active = task.status === STATUS_DOWNLOADING;
              const segs = task.segments.length
                ? task.segments
                : [
                    {
                      index: 0,
                      startByte: 0,
                      endByte: task.totalBytes - 1,
                      downloadedBytes: task.downloadedBytes,
                    },
                  ];
              return (
                <Box key={task.id} bg={cardBg} border="1px solid" borderColor={borderColor} borderRadius="10px" p={3}>
                  <HStack justify="space-between" spacing={2}>
                    <Text fontSize="13px" fontWeight="semibold" color={fg} isTruncated maxW="55%" title={task.fileName}>
                      {task.fileName}
                    </Text>
                    <HStack spacing={1} flexShrink={0}>
                      {task.status === STATUS_COMPLETED && (
                        <>
                          <IconButton
                            aria-label="open"
                            icon={<FileCheck2 size={12} />}
                            size="xs"
                            variant="ghost"
                            onClick={() =>
                              void join(task.saveDir, task.fileName)
                                .then((p) => invoke("accel_open_file", { path: p }))
                                .catch(() => {})
                            }
                          />
                          <IconButton
                            aria-label="folder"
                            icon={<FolderOpen size={12} />}
                            size="xs"
                            variant="ghost"
                            onClick={() =>
                              void join(task.saveDir, task.fileName)
                                .then((p) => invoke("accel_reveal_file", { path: p }))
                                .catch(() => {})
                            }
                          />
                        </>
                      )}
                      {task.status === STATUS_DOWNLOADING && (
                        <IconButton
                          aria-label="pause"
                          icon={<Pause size={12} />}
                          size="xs"
                          variant="ghost"
                          onClick={() => void invoke("accel_pause", { id: task.id }).catch(() => {})}
                        />
                      )}
                      {(task.status === STATUS_PAUSED || task.status === STATUS_ERROR) && (
                        <IconButton
                          aria-label={task.status === STATUS_ERROR ? "retry" : "resume"}
                          icon={task.status === STATUS_ERROR ? <RotateCcw size={12} /> : <Play size={12} />}
                          size="xs"
                          variant="ghost"
                          colorScheme="green"
                          onClick={() => void invoke("accel_resume", { id: task.id }).catch(() => {})}
                        />
                      )}
                      <IconButton
                        aria-label="cancel"
                        icon={<Trash2 size={12} />}
                        size="xs"
                        variant="ghost"
                        colorScheme="red"
                        onClick={() => void invoke("accel_cancel", { id: task.id }).catch(() => {})}
                      />
                    </HStack>
                  </HStack>
                  <HStack spacing={0.5} h="8px" mt={2} w="100%">
                    {segs.map((seg) => {
                      const span = seg.endByte - seg.startByte + 1;
                      const fillPct = span > 0 ? Math.min(100, (seg.downloadedBytes / span) * 100) : 0;
                      return (
                        <Box
                          key={seg.index}
                          h="100%"
                          flex={Math.max(span, 1)}
                          bg={pendingSegBg}
                          borderRadius="2px"
                          overflow="hidden"
                        >
                          <Box
                            h="100%"
                            w={`${fillPct}%`}
                            bg={themeColor}
                            opacity={fillPct >= 99.5 ? 1 : 0.7}
                            transition="width 500ms linear"
                          />
                        </Box>
                      );
                    })}
                  </HStack>
                  <HStack justify="space-between" mt={1.5}>
                    <HStack spacing={2}>
                      {task.status === STATUS_DOWNLOADING && <Loader2 size={11} className="spin" color={themeColor} />}
                      {task.status === STATUS_COMPLETED && <CheckCircle2 size={11} color="#35c86a" />}
                      {task.status === STATUS_ERROR && <AlertCircle size={11} color="#e05a5a" />}
                      <Text fontSize="11px" color={subText}>
                        {task.status === STATUS_DOWNLOADING
                          ? formatSpeed(task.speedBps)
                          : task.status === STATUS_ERROR
                            ? (task.errorMessage || t("downloadAccel.status.error")).slice(0, 60)
                            : task.status === STATUS_PENDING
                              ? t("downloadAccel.status.pending")
                              : t(`downloadAccel.status.${task.status === STATUS_COMPLETED ? "completed" : task.status === STATUS_PAUSED ? "paused" : "preparing"}`)}
                      </Text>
                    </HStack>
                    <Text fontSize="11px" color={subText}>
                      {formatBytes(task.downloadedBytes)}
                      {task.totalBytes > 0
                        ? ` / ${formatBytes(task.totalBytes)} · ${pct.toFixed(0)}%`
                        : ` · ${t("downloadAccel.miniSizeUnknown")}`}
                      {active && task.speedBps > 0 && task.totalBytes > task.downloadedBytes && (
                        <> · {t("downloadAccel.eta")} {formatEta((task.totalBytes - task.downloadedBytes) / task.speedBps)}</>
                      )}
                    </Text>
                  </HStack>
                  {/* 大进度条 */}
                  <Box h="3px" w="100%" bg={trackBg} borderRadius="2px" overflow="hidden" mt={1}>
                    <Box
                      h="100%"
                      w={`${pct}%`}
                      bg={themeColor}
                      borderRadius="2px"
                      transition="width 500ms linear"
                    />
                  </Box>
                </Box>
              );
            })}
          </VStack>
        )}

        {/* 历史记录（最近 8 条） */}
        {history.length > 0 && (
          <Box bg={cardBg} border="1px solid" borderColor={borderColor} borderRadius="10px" p={3}>
            <HStack justify="space-between" mb={2}>
              <HStack spacing={1.5}>
                <History size={13} color={subText} />
                <Text fontSize="12px" fontWeight="semibold" color={subText}>
                  {t("downloadAccel.historyTitle")}
                </Text>
              </HStack>
              <Button
                size="xs"
                variant="ghost"
                color={subText}
                leftIcon={<Trash2 size={11} />}
                onClick={async () => {
                  await clearDownloadHistory().catch(() => {});
                  setHistory([]);
                }}
              >
                {t("downloadAccel.historyClear")}
              </Button>
            </HStack>
            <VStack align="stretch" spacing={1.5}>
              {history.slice(0, 8).map((item) => (
                <HStack key={`${item.fileName}-${item.finishedAt}`} justify="space-between" spacing={2}>
                  <HStack spacing={1.5} minW={0}>
                    <Badge
                      bg={item.status === "completed" ? themeColor : undefined}
                      color={item.status === "completed" ? contrastText : undefined}
                      colorScheme={item.status === "completed" ? undefined : item.status === "cancelled" ? "orange" : "red"}
                      borderRadius="full"
                      px={1.5}
                      fontSize="10px"
                      flexShrink={0}
                    >
                      {t(`downloadAccel.historyStatus.${item.status}`)}
                    </Badge>
                    <Text fontSize="11px" color={fg} isTruncated maxW="200px" title={item.fileName}>
                      {item.fileName}
                    </Text>
                  </HStack>
                  <HStack spacing={2} flexShrink={0}>
                    <Text fontSize="10px" color={subText}>
                      {formatHistorySize(item.size)} · {formatHistoryElapsed(item.elapsedSec)} · {formatHistoryTime(item.finishedAt)}
                    </Text>
                    <IconButton
                      aria-label="open file"
                      icon={<FileCheck2 size={11} />}
                      size="xs"
                      variant="ghost"
                      isDisabled={!item.saveDir}
                      onClick={() =>
                        void join(item.saveDir || "", item.fileName)
                          .then((p) => invoke("accel_open_file", { path: p }))
                          .catch(() => {})
                      }
                    />
                    <IconButton
                      aria-label="reveal"
                      icon={<FolderOpen size={11} />}
                      size="xs"
                      variant="ghost"
                      isDisabled={!item.saveDir}
                      onClick={() =>
                        void join(item.saveDir || "", item.fileName)
                          .then((p) => invoke("accel_reveal_file", { path: p }))
                          .catch(() => {})
                      }
                    />
                  </HStack>
                </HStack>
              ))}
            </VStack>
          </Box>
        )}
      </VStack>
    </Box>
  );
}

