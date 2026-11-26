import {
  Box,
  Text,
  Heading,
  VStack,
  HStack,
  Flex,
  Input,
  Button,
  Badge,
  Progress,
  IconButton,
  Tooltip,
  useColorModeValue,
  useToast,
} from "@chakra-ui/react";
import { useState, useEffect, useCallback, useRef } from "react";
import { invoke } from "@tauri-apps/api/core";
import { join } from "@tauri-apps/api/path";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { useTranslation } from "react-i18next";
import {
  DownloadCloud,
  Pause,
  Play,
  X,
  Link2,
  Gauge,
  CheckCircle2,
  AlertCircle,
  Loader2,
  FileCheck2,
  FolderOpen,
  History,
  Trash2,
  Layers,
  Copy,
  ChevronDown,
  ChevronUp,
  Info,
} from "lucide-react";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { enqueueSettingWrite, loadSetting, saveSetting } from "@/lib/settings-persist";
import { Panel } from "@/components/ui/panel";
import { averageSpeed, dropSpeedStats, flushSpeedStats, getSpeedStats, recordSpeed } from "@/lib/speed-stats";
import { CustomSelect } from "@/components/special/custom-select";
import {
  buildSegmentBuckets,
  fileNameForDisplay,
  formatSpeed,
  friendlyStartError,
  useSmoothedTasks,
  STATUS_FINALIZING,
} from "@/lib/accel-shared";
import { explainErrorText } from "@/lib/error-explain";
import { useThemeColor } from "@/contexts/theme-color-context";
import {
  ACCEL_THREAD_OPTIONS,
  ACCEL_THREADS_DEFAULT,
  loadAccelThreads,
  saveAccelThreads,
} from "@/lib/accel-threads";
import {
  clearDownloadHistory,
  fetchDownloadHistory,
  formatHistoryElapsed,
  formatHistorySize,
  formatHistoryTime,

  type DownloadHistoryItem,
} from "@/lib/download-history";

interface SegmentDto {
  index: number;
  startByte: number;
  endByte: number;
  downloadedBytes: number;
}

interface AccelTask {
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
  maxSegments?: number;
  createdSeq?: number;
}

const STATUS_PENDING = 0;
const STATUS_DOWNLOADING = 1;
const STATUS_PAUSED = 2;
const STATUS_COMPLETED = 3;
const STATUS_ERROR = 4;
const STATUS_PREPARING = 5;

/** 显示速度的指数平滑时间常数（秒） */
const SPEED_SMOOTH_TAU_SEC = 0.8;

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

function formatEta(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds <= 0) return "--";
  const s = Math.round(seconds);
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const sec = s % 60;
  if (h > 0) return `${h}:${String(m).padStart(2, "0")}:${String(sec).padStart(2, "0")}`;
  if (m > 0) return `${m}:${String(sec).padStart(2, "0")}`;
  return `0:${String(sec).padStart(2, "0")}`;
}

export default function DownloadPage() {
  const { t, i18n } = useTranslation();
  const speedLang: "zh" | "en" = i18n.language?.startsWith("zh") ? "zh" : "en";
  const toast = useToast();
  const { getActiveColor, getHoverColor, getContrastTextColor } = useThemeColor();

  const textColor = useColorModeValue("gray.800", "#ffffff");
  const subTextColor = useColorModeValue("gray.500", "gray.400");
  const trackBg = useColorModeValue("gray.100", "#222222");
  const pendingSegBg = useColorModeValue("gray.200", "#333333");

  const themeColor = getActiveColor();
  const contrastText = getContrastTextColor();

  const [url, setUrl] = useState("");
  // 线程档位：0 = 自动（引擎按文件大小自适应，上限 64）；其余为手动锁定连接数
  const [threads, setThreads] = useState(ACCEL_THREADS_DEFAULT);
  const [tasks, setTasks] = useState<Record<string, AccelTask>>({});
  // rAF 逐帧平滑快照：列表里的进度条/分段块/字节数全部改用 dispTasks 绘制，
  // 状态、速度、错误等非数值字段原样透传，不影响任何判断逻辑。
  const dispTasks = useSmoothedTasks(tasks);
  const [starting, setStarting] = useState(false);
  const [error, setError] = useState("");
  // 失败任务：展开查看原始报错（同一时间只展开一条，null = 全部收起）
  const [expandedErrorRaw, setExpandedErrorRaw] = useState<string | null>(null);
  const prevSegmentsRef = useRef<Record<string, SegmentDto[]>>({});
  // 已取消/被移除的任务 id：旧 runner 可能还有一帧迟到进度，收到也不能
  // 再把卡片加回列表（用户投诉：取消后任务还在，继续按钮无效）。
  const removedIdsRef = useRef<Set<string>>(new Set());
  // 速度读数平滑：后端 800ms 窗口本身就在抖，26 条连接每段收尾时读数还会
  // 掉一截，直接显示就是「数字一直跳」。按时间常数 ~0.8s 做指数平滑，
  // 波动感下来、真实趋势还在。
  const smoothSpeedRef = useRef<Record<string, { v: number; at: number }>>({});

  // 历史下载记录
  const [history, setHistory] = useState<DownloadHistoryItem[]>([]);
  const [historyLoading, setHistoryLoading] = useState(true);
  const [clearingHistory, setClearingHistory] = useState(false);
  // 32：历史记录单条展开（同一时间只展开一条，-1 = 全部收起）
  const [expandedHistory, setExpandedHistory] = useState<number>(-1);

  // 剪贴板里的下载链接（NDM 式：复制链接后自动识别并填入）
  const [clipboardUrl, setClipboardUrl] = useState<string>("");

  // 下载位置（settings.json 的 accel_save_dir；空 = 系统下载目录）
  const [saveDir, setSaveDir] = useState<string | null>(null);
  // 进度展示模式：弹窗 / 悬浮窗 / 关闭（与 Rust 侧 dl_popup 同源）
  const [progressMode, setProgressMode] = useState<"popup" | "off">("popup");
  const touchedConfigRef = useRef(new Set<string>());
  const threadsRequestRef = useRef(0);
  const persistedThreadsRef = useRef(ACCEL_THREADS_DEFAULT);
  const progressRequestRef = useRef(0);
  const persistedProgressModeRef = useRef<"popup" | "off">("popup");

  useEffect(() => {
    void loadSetting<string | null>("accel_save_dir")
      .then((v) => {
        if (!touchedConfigRef.current.has("saveDir") && typeof v === "string" && v.trim()) {
          setSaveDir(v);
        }
      })
      .catch((error) => console.error("读取下载位置失败:", error));
    void loadSetting<string>("accel_progress_mode")
      .then((v) => {
        if (touchedConfigRef.current.has("progressMode")) return;
        const restored = v === "off" ? "off" : "popup";
        persistedProgressModeRef.current = restored;
        setProgressMode(restored);
      })
      .catch((error) => console.error("读取进度展示模式失败:", error));
  }, []);

  /**
   * 剪贴板链接识别（NDM 的核心交互：复制链接 → 界面自动识别 → 一键开始）。
   *
   * 只在「输入框是空的、且当前没有正在编辑的链接」时才提示，
   * 不打断用户手输的流程。剪贴板读取在桌面端受系统权限控制，
   * 失败就安静跳过（用户没复制链接时本来也不需要它）。
   */
  useEffect(() => {
    let cancelled = false;
    const check = async () => {
      try {
        const { readText } = await import("@tauri-apps/plugin-clipboard-manager");
        const text = (await readText()).trim();
        if (cancelled) return;
        if (!/^https?:\/\//i.test(text)) return;
        // 只取第一行，避免剪贴板里是一大段文本时把整段塞进来
        const first = text.split(/\s+/)[0];
        setClipboardUrl(first);
      } catch {
        // 读不到剪贴板（权限/非桌面端）就当没有
      }
    };
    void check();
    // 窗口获得焦点时再查一次：用户往往是切回来才复制完链接
    const onFocus = () => void check();
    window.addEventListener("focus", onFocus);
    return () => {
      cancelled = true;
      window.removeEventListener("focus", onFocus);
    };
  }, []);

  const handlePickSaveDir = async () => {
    const picked = await openDialog({ directory: true, multiple: false }).catch(() => null);
    if (typeof picked !== "string" || !picked.trim()) return;
    touchedConfigRef.current.add("saveDir");
    try {
      await saveSetting("accel_save_dir", picked);
      setSaveDir(picked);
      toast({ id: "ldt-dl",
        title: t("downloadAccel.saveDirSaved"),
        status: "success",
        duration: 1800,
        isClosable: true,
      });
    } catch (e) {
      toast({ id: "ldt-dl",
        title: t("downloadAccel.saveDirSaveFailed", {
          defaultValue: "保存下载位置失败",
        }),
        description: explainErrorText(e),
        status: "error",
        duration: 4000,
        isClosable: true,
      });
    }
  };

  // 历史记录刷新：完成/取消后立刻拉一次，避免"任务卡还在活动区、历史区还没更新"
  const refreshHistory = useCallback(async () => {
    try {
      const rows = await fetchDownloadHistory();
      setHistory(rows);
      setHistoryLoading(false);
    } catch {
      // 读不到历史不影响下载本身
    }
  }, []);

  // 终态外的空分段快照不覆盖已有布局（暂停/错误/重启扫描等场景）
  const upsertTask = useCallback((snap: AccelTask) => {
    if (removedIdsRef.current.has(snap.id)) return;
    // 速度统计（峰值/最低/平均）：只在真正下载中采样，准备/暂停帧不算
    if (snap.status === STATUS_DOWNLOADING) {
      const p = snap.totalBytes > 0 ? snap.downloadedBytes / snap.totalBytes : undefined;
      recordSpeed(snap.id, snap.speedBps, p);
    }
    // 终态帧落一次盘：已完成 / 失败（取消的任务直接从列表移除，不在这里）
    if (snap.status === STATUS_COMPLETED || snap.status === STATUS_ERROR) flushSpeedStats();
    if (snap.status === STATUS_COMPLETED) {
      // 完成后历史区已经有同一条记录，活动任务区不再保留这张卡（用户截图里
      // 红圈标出的"多余记录"就是它）。留一个很短的动画时间让 100% 可见。
      void refreshHistory();
      window.setTimeout(() => {
        setTasks((prev) => {
          if (prev[snap.id]?.status !== STATUS_COMPLETED) return prev;
          const next = { ...prev };
          delete next[snap.id];
          delete prevSegmentsRef.current[snap.id];
          delete smoothSpeedRef.current[snap.id];
          return next;
        });
      }, 400);
    }
    setTasks((prev) => {
      const old = prev[snap.id];
      const segs =
        (!snap.segments || snap.segments.length === 0) &&
        old &&
        old.segments.length > 0 &&
        snap.status !== STATUS_COMPLETED
          ? old.segments
          : snap.segments;
      const enriched = { ...snap, segments: segs };
      if (snap.status === STATUS_DOWNLOADING && snap.speedBps > 0) {
        const now = Date.now();
        const s = smoothSpeedRef.current[snap.id];
        if (!s || snap.speedBps <= 0) {
          smoothSpeedRef.current[snap.id] = { v: snap.speedBps, at: now };
        } else {
          const dt = Math.max(0.05, (now - s.at) / 1000);
          const alpha = 1 - Math.exp(-dt / SPEED_SMOOTH_TAU_SEC);
          const v = s.v + (snap.speedBps - s.v) * alpha;
          smoothSpeedRef.current[snap.id] = { v, at: now };
          enriched.speedBps = Math.round(v);
        }
      }

      const prevSegs = prevSegmentsRef.current[snap.id];
      // v1.3.0：优先用引擎回填的真实连接数。旧逻辑拿「本帧有字节增长的分段数」
      // 推算，动态拆分会把 32 线程显示成 146 线程；只有后端还没给出真实值时
      // （老快照/单流任务）才退回推算。
      let activeConns = snap.activeConns ?? 0;
      if (activeConns <= 0 && prevSegs && segs.length > 0) {
        activeConns = segs.filter((s) => {
          const p = prevSegs.find((ps) => ps.index === s.index);
          return !p || s.downloadedBytes > p.downloadedBytes;
        }).length;
      }
      if (segs.length > 0) {
        prevSegmentsRef.current[snap.id] = segs;
      }
      return { ...prev, [snap.id]: { ...enriched, activeConns } };
    });
  }, [refreshHistory]);

  // 恢复上次选择的线程数（用户手动设过才恢复，没设过保持「自动」）
  useEffect(() => {
    let cancelled = false;
    loadAccelThreads().then((setting) => {
      if (cancelled || touchedConfigRef.current.has("threads")) return;
      persistedThreadsRef.current = setting.value;
      setThreads(setting.value);
    }).catch((error) => console.error("读取线程设置失败:", error));
    return () => {
      cancelled = true;
    };
  }, []);

  // 历史下载记录：进页面拉一次
  useEffect(() => {
    void refreshHistory();
  }, [refreshHistory]);

  useEffect(() => {
    // 后端返回 null（浏览器模式/命令未实现）时按空列表处理，
    // 否则 for...of 直接抛 TypeError 把整页带崩。
    invoke<AccelTask[] | null>("accel_list")
      .then((list) => {
        if (!Array.isArray(list)) return;
        setTasks((prev) => {
          const next = { ...prev };
          for (const item of list) if (!next[item.id]) next[item.id] = item;
          return next;
        });
      })
      .catch(() => {});

    invoke<AccelTask[] | null>("accel_scan_unfinished")
      .then((list) => {
        if (!Array.isArray(list)) return;
        setTasks((prev) => {
          const next = { ...prev };
          for (const item of list) if (!next[item.id]) next[item.id] = item;
          return next;
        });
      })
      .catch(() => {});

    const unlistenProgress = listen<AccelTask>("accel-progress", (e) =>
      upsertTask(e.payload)
    );
    // 弹窗里点了「取消」/ 任务被彻底移除时，主列表也必须同步消失。
    // 旧实现只监听 progress，弹窗取消后主列表仍留着那张卡（用户投诉）。
    const unlistenRemoved = listen<string>("accel-task-removed", (e) => {
      const id = e.payload;
      removedIdsRef.current.add(id);
      setTasks((prev) => {
        if (!prev[id]) return prev;
        const next = { ...prev };
        delete next[id];
        delete prevSegmentsRef.current[id];
        return next;
      });
      dropSpeedStats(id);
      void refreshHistory();
    });
    return () => {
      unlistenProgress.then((fn: UnlistenFn) => fn());
      unlistenRemoved.then((fn: UnlistenFn) => fn());
    };
  }, [refreshHistory, upsertTask]);

  // 用户改线程数：立刻记住（含主动选回「自动」），下次进页面恢复
  const handleThreadsChange = useCallback((next: number) => {
    touchedConfigRef.current.add("threads");
    const request = ++threadsRequestRef.current;
    setThreads(next);
    void saveAccelThreads(next)
      .then(() => {
        persistedThreadsRef.current = next;
      })
      .catch((e) => {
        if (request !== threadsRequestRef.current) return;
        setThreads(persistedThreadsRef.current);
        toast({
          id: "ldt-dl",
          title: t("downloadAccel.threadsSaveFailed", {
            defaultValue: "保存线程设置失败",
          }),
          description: explainErrorText(e),
          status: "error",
          duration: 4000,
          isClosable: true,
        });
    });
  }, [t, toast]);

  const handleStart = async () => {
    if (!url.trim() || starting) return;
    setStarting(true);
    setError("");
    try {
      const snap = await invoke<AccelTask>("accel_start", {
        url: url.trim(),
        fileName: null,
        saveDir: null,
        maxSegments: threads,
      });
      removedIdsRef.current.delete(snap.id);
      upsertTask(snap);
      setUrl("");
    } catch (e) {
      setError(friendlyStartError(e));
    } finally {
      setStarting(false);
    }
  };

  const handlePause = async (id: string) => {
    await invoke("accel_pause", { id }).catch(() => {});
  };

  const handleResume = async (id: string) => {
    try {
      await invoke("accel_resume", { id });
    } catch (e) {
      // 旧实现吞掉错误，点了“继续”界面毫无反应；把后端原因直接给用户。
      toast({
        id: "ldt-dl",
        title: explainErrorText(e),
        status: "error",
        duration: 5000,
        isClosable: true,
      });
    }
  };

  /** 历史详情独立窗口：至少包含最高分段、峰值/最低/平均速度与 URL。 */
  const openHistoryDetail = async (item: DownloadHistoryItem) => {
    const stats = getSpeedStats(item.id);
    const avgFromStats = averageSpeed(stats);
    // 后端记录的「传输字节 / 传输耗时」是权威平均速；前端采样只作旧记录兜底。
    const avgBps =
      item.avgBps && item.avgBps > 0
        ? item.avgBps
        : avgFromStats > 0
          ? avgFromStats
          : item.elapsedSec > 0 && item.size > 0
            ? item.size / item.elapsedSec
            : 0;
    const params = new URLSearchParams({
      id: item.id,
      fileName: item.fileName,
      url: item.url,
      size: String(item.size),
      elapsedSec: String(item.elapsedSec),
      finishedAt: String(item.finishedAt),
      status: item.status,
      saveDir: item.saveDir,
      peak: String(Math.round(stats?.peak || 0)),
      low: String(Math.round(stats?.low || 0)),
      avg: String(Math.round(avgBps)),
      maxSeg: String(item.maxSegments || 0),
      peakConns: String(item.peakConns || 0),
      elapsedMs: String(item.elapsedMs || item.elapsedSec * 1000 || 0),
    });
    try {
      await invoke("history_open", { query: params.toString() });
    } catch (e) {
      toast({
        id: "ldt-dl",
        title: explainErrorText(e),
        status: "error",
        duration: 4000,
        isClosable: true,
      });
    }
  };

  const handleCancel = (id: string) => {
    removedIdsRef.current.add(id);
    // 先让卡片消失，再让后端去取消/写历史。取消是用户直接操作，
    // 任何 IPC/DB 延迟都不该体现在界面上（v1.3.0 实测 1s+ 才消失）。
    setTasks((prev) => {
      const next = { ...prev };
      delete next[id];
      delete prevSegmentsRef.current[id];
      return next;
    });
    const seq = tasks[id]?.createdSeq;
    void invoke("accel_cancel", { id, seq })
      .catch(() => {})
      // 取消也会写一条历史；后端返回时历史已落盘，此时再刷新。
      .finally(() => void refreshHistory());
  };

  // 清空历史记录
  const handleClearHistory = async () => {
    if (clearingHistory) return;
    setClearingHistory(true);
    try {
      await clearDownloadHistory();
      setHistory([]);
      toast({ id: "ldt-dl", 
        title: t("downloadAccel.historyCleared"),
        status: "success",
        duration: 2000,
        isClosable: true,
      });
    } catch {
      toast({ id: "ldt-dl", 
        title: t("downloadAccel.historyClearFailed"),
        status: "error",
        duration: 2500,
        isClosable: true,
      });
    } finally {
      setClearingHistory(false);
    }
  };

  // 打开历史记录里的文件 / 所在文件夹
  const handleOpenHistoryFile = async (item: DownloadHistoryItem) => {
    if (!item.saveDir || !item.fileName) return;
    try {
      const p = await join(item.saveDir, item.fileName);
      await invoke("accel_open_file", { path: p });
    } catch {
      toast({ id: "ldt-dl", 
        title: t("downloadAccel.historyOpenFailed"),
        status: "error",
        duration: 2500,
        isClosable: true,
      });
    }
  };

  const handleRevealHistoryFile = async (item: DownloadHistoryItem) => {
    if (!item.saveDir || !item.fileName) return;
    try {
      const p = await join(item.saveDir, item.fileName);
      await invoke("accel_reveal_file", { path: p });
    } catch {
      toast({ id: "ldt-dl", 
        title: t("downloadAccel.historyOpenFailed"),
        status: "error",
        duration: 2500,
        isClosable: true,
      });
    }
  };

  const statusBadge = (status: number) => {
    switch (status) {
      case STATUS_DOWNLOADING:
        return (
          <Badge colorScheme="green" borderRadius="full" px={2}>
            <HStack spacing={1}>
              <Loader2 size={11} className="ldt-spin" />
              <Text>{t("downloadAccel.status.downloading")}</Text>
            </HStack>
          </Badge>
        );
      case STATUS_COMPLETED:
        return (
          <Badge bg={themeColor} color={contrastText} borderRadius="full" px={2}>
            <HStack spacing={1}>
              <CheckCircle2 size={11} />
              <Text>{t("downloadAccel.status.completed")}</Text>
            </HStack>
          </Badge>
        );
      case STATUS_ERROR:
        return (
          <Badge colorScheme="red" borderRadius="full" px={2}>
            <HStack spacing={1}>
              <AlertCircle size={11} />
              <Text>{t("downloadAccel.status.error")}</Text>
            </HStack>
          </Badge>
        );
      case STATUS_PREPARING:
        return (
          <Badge colorScheme="blue" borderRadius="full" px={2}>
            {t("downloadAccel.status.preparing")}
          </Badge>
        );
      case STATUS_PAUSED:
        return (
          <Badge colorScheme="orange" borderRadius="full" px={2}>
            {t("downloadAccel.status.paused")}
          </Badge>
        );
      case STATUS_PENDING:
        return (
          <Badge colorScheme="gray" borderRadius="full" px={2}>
            {t("downloadAccel.status.pending")}
          </Badge>
        );
      default:
        return null;
    }
  };

  const segmentBar = (task: AccelTask) => {
    const count = Math.max(
      1,
      task.maxSegments || task.activeConns || task.segments.length || 1,
    );
    const buckets = buildSegmentBuckets(
      task.totalBytes,
      count,
      task.segments,
      task.status === STATUS_COMPLETED,
    );
    return (
      <HStack spacing="1px" w="100%" h="3">
        {buckets.map((fill, i) => (
          <Box
            key={i}
            flex="1"
            h="100%"
            bg={pendingSegBg}
            borderRadius="sm"
            overflow="hidden"
          >
            <Box
              className="ldt-bar"
              h="100%"
              w={`${fill * 100}%`}
              bg={themeColor}
              opacity={fill >= 0.995 ? 1 : 0.65}
            />
          </Box>
        ))}
      </HStack>
    );
  };

  const taskCard = (task: AccelTask) => {
    // 已完成一律按 100% 画：避免收尾帧先到、字节帧后到导致"已完成但进度条只到一半"。
    const pct =
      task.status === STATUS_COMPLETED
        ? 100
        : task.totalBytes > 0
          ? Math.min(100, (task.downloadedBytes / task.totalBytes) * 100)
          : 0;
    const active = task.status === STATUS_DOWNLOADING;
    // 引擎给的原始报错 -> 明文说明（是什么错 + 为什么 + 怎么办）
    const failureText = task.errorMessage ? explainErrorText(task.errorMessage) : "";
    return (
      <VStack align="stretch" spacing={3}>
        <HStack justify="space-between">
          <HStack minW={0} flex={1}>
            <Gauge size={16} color={active ? themeColor : subTextColor} style={{ flexShrink: 0 }} />
            <Text
              fontWeight="semibold"
              fontSize="md"
              color={textColor}
              isTruncated
              maxW="420px"
              title={task.fileName}
            >
              {fileNameForDisplay(task.fileName, 44)}
            </Text>
            {statusBadge(task.status)}
          </HStack>
          <HStack spacing={1}>
            {(task.status === STATUS_DOWNLOADING ||
              task.status === STATUS_PENDING) && (
              <Tooltip label={t("downloadAccel.pause")} hasArrow>
                <IconButton
                  aria-label="pause"
                  icon={<Pause size={14} />}
                  size="xs"
                  variant="ghost"
                  onClick={() => handlePause(task.id)}
                />
              </Tooltip>
            )}
            {(task.status === STATUS_PAUSED || task.status === STATUS_ERROR) && (
              <Tooltip label={task.status === STATUS_ERROR ? t("downloadAccel.popupRetry") : t("downloadAccel.resume")} hasArrow>
                <IconButton
                  aria-label="resume"
                  icon={<Play size={14} />}
                  size="xs"
                  variant="ghost"
                  colorScheme="green"
                  onClick={() => handleResume(task.id)}
                />
              </Tooltip>
            )}
            {task.status === STATUS_COMPLETED && (
              <>
                <Tooltip label={t("downloadAccel.openFile")} hasArrow>
                  <IconButton
                    aria-label="open file"
                    icon={<FileCheck2 size={14} />}
                    size="xs"
                    variant="ghost"
                    onClick={async () => {
                      try {
                        const p = await join(task.saveDir, task.fileName);
                        await invoke("accel_open_file", { path: p });
                      } catch (e) {
                        toast({ id: "ldt-dl", 
                          title: explainErrorText(e),
                          status: "error",
                          duration: 2500,
                          isClosable: true,
                        });
                      }
                    }}
                  />
                </Tooltip>
                <Tooltip label={t("downloadAccel.openFolder")} hasArrow>
                  <IconButton
                    aria-label="open folder"
                    icon={<FolderOpen size={14} />}
                    size="xs"
                    variant="ghost"
                    onClick={async () => {
                      try {
                        const p = await join(task.saveDir, task.fileName);
                        await invoke("accel_reveal_file", { path: p });
                      } catch (e) {
                        toast({ id: "ldt-dl", 
                          title: explainErrorText(e),
                          status: "error",
                          duration: 2500,
                          isClosable: true,
                        });
                      }
                    }}
                  />
                </Tooltip>
              </>
            )}
            {task.status === STATUS_COMPLETED ? (
              <Tooltip label={t("downloadAccel.removeTask")} hasArrow>
                <IconButton
                  aria-label="remove task"
                  icon={<X size={14} />}
                  size="xs"
                  variant="ghost"
                  colorScheme="red"
                  onClick={() => handleCancel(task.id)}
                />
              </Tooltip>
            ) : (
              <Tooltip label={t("downloadAccel.cancel")} hasArrow>
                <IconButton
                  aria-label="cancel"
                  icon={<X size={14} />}
                  size="xs"
                  variant="ghost"
                  colorScheme="red"
                  onClick={() => handleCancel(task.id)}
                />
              </Tooltip>
            )}
          </HStack>
        </HStack>

        {segmentBar(task)}

        <Progress
          className={active ? "ldt-progress-active" : undefined}
          value={pct}
          size="sm"
          borderRadius="full"
          hasStripe={active}
          sx={{
            "& > div": {
              background: `linear-gradient(90deg, ${getHoverColor()}, ${themeColor})`,
              // 平滑由 rAF 逐帧插值驱动，关闭 Chakra 自带的宽度过渡
              transition: "none",
            },
          }}
          bg={trackBg}
        />

        <HStack justify="space-between">
          <HStack spacing={3} sx={{ fontVariantNumeric: "tabular-nums" }}>
            <Text fontSize="xs" color={subTextColor}>
              {formatBytes(task.downloadedBytes)} / {task.totalBytes > 0 ? formatBytes(task.totalBytes) : "?"}
            </Text>
            {active && (
              <Text fontSize="xs" fontWeight="bold" color={themeColor}>
                {formatSpeed(task.speedBps, speedLang)}
              </Text>
            )}
            {task.status === STATUS_FINALIZING && (
              <Text fontSize="xs" fontWeight="bold" color={themeColor}>
                {t("downloadAccel.finalizing", { defaultValue: "合并中…" })}
              </Text>
            )}
            {active && task.speedBps > 0 && task.totalBytes > task.downloadedBytes && (
              <Text fontSize="xs" color={subTextColor}>
                {t("downloadAccel.eta")} {formatEta((task.totalBytes - task.downloadedBytes) / task.speedBps)}
              </Text>
            )}
            {(task.maxSegments || task.activeConns) ? (
              <Text fontSize="xs" fontWeight="semibold" color={themeColor}>
                {t("downloadAccel.threadsLabel")} {task.maxSegments || task.activeConns}
              </Text>
            ) : null}
            {/* 峰值 / 最低：用户要看的是"稳不稳"，所以实时把这两个数摆在速度旁边 */}
            {(() => {
              const s = getSpeedStats(task.id);
              if (!s) return null;
              return (
                <>
                  {s.peak > 0 && (
                    <Text fontSize="xs" color={subTextColor}>
                      {t("downloadAccel.historyDetail.peak")} {formatSpeed(s.peak, speedLang)}
                    </Text>
                  )}
                  {s.low > 0 && (
                    <Text fontSize="xs" color={subTextColor}>
                      {t("downloadAccel.historyDetail.low")} {formatSpeed(s.low, speedLang)}
                    </Text>
                  )}
                </>
              );
            })()}
          </HStack>
          {task.errorMessage && (
            <VStack align="flex-end" spacing={1} maxW="460px">
              <Text fontSize="xs" color="red.400" textAlign="right" lineHeight="1.6">
                {failureText}
              </Text>
              <Button
                size="2xs"
                h="16px"
                px={1}
                minW={0}
                fontWeight="normal"
                variant="ghost"
                color={subTextColor}
                onClick={() =>
                  setExpandedErrorRaw((prev) => (prev === task.id ? null : task.id))
                }
              >
                {expandedErrorRaw === task.id
                  ? t("downloadAccel.errorHideRaw")
                  : t("downloadAccel.errorShowRaw")}
              </Button>
              {expandedErrorRaw === task.id && (
                <Text
                  fontSize="10px"
                  color={subTextColor}
                  textAlign="right"
                  wordBreak="break-all"
                  whiteSpace="pre-wrap"
                  lineHeight="1.6"
                >
                  {t("downloadAccel.errorRawPrefix")}
                  {task.errorMessage}
                </Text>
              )}
            </VStack>
          )}
        </HStack>
      </VStack>
    );
  };

  // 分隔线颜色（历史区与任务区共用）
  const dividerColor = useColorModeValue(
    "rgba(0,0,0,0.08)",
    "rgba(255,255,255,0.10)"
  );

  // 历史记录行（32：收起时一行摘要，点击展开看 URL/时间等详情，每项可复制）
  const copyHistoryField = async (label: string, value: string) => {
    try {
      await navigator.clipboard.writeText(value);
      toast({ id: "ldt-dl", 
        title: `${label} ${t("downloadAccel.historyDetail.copied")}`,
        status: "success",
        duration: 1400,
        isClosable: true,
      });
    } catch {
      toast({ id: "ldt-dl", 
        title: t("downloadAccel.historyDetail.copyFailed"),
        status: "error",
        duration: 1400,
        isClosable: true,
      });
    }
  };

  const historyRow = (item: DownloadHistoryItem, index: number) => {
    const expanded = expandedHistory === index;
    const badge =
      item.status === "completed" ? (
        <Badge bg={themeColor} color={contrastText} borderRadius="full" px={2}>
          {t("downloadAccel.historyStatus.completed")}
        </Badge>
      ) : item.status === "cancelled" ? (
        <Badge colorScheme="orange" borderRadius="full" px={2}>
          {t("downloadAccel.historyStatus.cancelled")}
        </Badge>
      ) : (
        <Badge colorScheme="red" borderRadius="full" px={2}>
          {t("downloadAccel.historyStatus.failed")}
        </Badge>
      );
    // 速度统计是本机采样出来的（后端只存终态），有就展示，没有就给「—」
    const stats = getSpeedStats(item.id);
    const avgBps =
      averageSpeed(stats) > 0
        ? averageSpeed(stats)
        : item.elapsedSec > 0
          ? item.size / item.elapsedSec
          : 0;
    const detailRows: Array<{ label: string; value: string; mono?: boolean }> = [
      {
        label: t("downloadAccel.historyDetail.avg"),
        value: avgBps > 0 ? formatSpeed(avgBps, speedLang) : "—",
      },
      {
        label: t("downloadAccel.historyDetail.peak"),
        value: stats && stats.peak > 0 ? formatSpeed(stats.peak, speedLang) : "—",
      },
      {
        label: t("downloadAccel.historyDetail.low"),
        value: stats && stats.low > 0 ? formatSpeed(stats.low, speedLang) : "—",
      },
      { label: t("downloadAccel.historyDetail.size"), value: formatHistorySize(item.size) },
      { label: t("downloadAccel.historyDetail.elapsed"), value: formatHistoryElapsed(item.elapsedSec) },
      { label: t("downloadAccel.historyDetail.finishedAt"), value: formatHistoryTime(item.finishedAt) },
      { label: t("downloadAccel.historyDetail.saveDir"), value: item.saveDir },
      { label: t("downloadAccel.historyDetail.link"), value: item.url },
    ];
    return (
      <Box
        pt={index === 0 ? 0 : 3}
        pb={index === history.length - 1 ? 0 : 3}
        borderTop={index > 0 ? "1px solid" : undefined}
        borderColor={index > 0 ? dividerColor : undefined}
      >
        <HStack justify="space-between" align="center" spacing={3}>
          <HStack
            className="ldt-row"
            minW={0}
            flex={1}
            spacing={2}
            cursor="pointer"
            onClick={() => setExpandedHistory(expanded ? -1 : index)}
          >
            {expanded ? (
              <ChevronUp size={14} color={subTextColor} style={{ flexShrink: 0 }} />
            ) : (
              <ChevronDown size={14} color={subTextColor} style={{ flexShrink: 0 }} />
            )}
            <FileCheck2 size={14} color={subTextColor} style={{ flexShrink: 0 }} />
            <Text
              fontSize="sm"
              fontWeight="semibold"
              color={textColor}
              isTruncated
              maxW="300px"
              title={item.fileName}
            >
              {fileNameForDisplay(item.fileName, 40)}
            </Text>
            {badge}
          </HStack>
          <HStack spacing={1} flexShrink={0}>
            <Text fontSize="xs" color={subTextColor} whiteSpace="nowrap">
              {formatHistorySize(item.size)} · {formatHistoryTime(item.finishedAt)}
            </Text>
            <Tooltip label={t("downloadAccel.historyDetail.details")} hasArrow>
              <IconButton
                aria-label="history details"
                icon={<Info size={14} />}
                size="xs"
                variant="ghost"
                onClick={() => void openHistoryDetail(item)}
              />
            </Tooltip>
            <Tooltip label={t("downloadAccel.openFile")} hasArrow>
              <IconButton
                aria-label="open file"
                icon={<FileCheck2 size={14} />}
                size="xs"
                variant="ghost"
                onClick={() => handleOpenHistoryFile(item)}
              />
            </Tooltip>
            <Tooltip label={t("downloadAccel.openFolder")} hasArrow>
              <IconButton
                aria-label="open folder"
                icon={<FolderOpen size={14} />}
                size="xs"
                variant="ghost"
                onClick={() => handleRevealHistoryFile(item)}
              />
            </Tooltip>
          </HStack>
        </HStack>
        {expanded && (
          <VStack align="stretch" spacing={1} mt={2} pl={6}>
            {detailRows
              .filter((row) => row.value)
              .map((row) => (
                <HStack key={row.label} spacing={2} align="center">
                  <Text fontSize="xs" color={subTextColor} flexShrink={0} w="64px">
                    {row.label}
                  </Text>
                  <Text
                    fontSize="xs"
                    color={textColor}
                    isTruncated
                    flex={1}
                    wordBreak="break-all"
                    title={row.value}
                  >
                    {row.value}
                  </Text>
                  <IconButton
                    aria-label={`copy ${row.label}`}
                    icon={<Copy size={12} />}
                    size="2xs"
                    variant="ghost"
                    onClick={() => void copyHistoryField(row.label, row.value)}
                  />
                </HStack>
              ))}
          </VStack>
        )}
      </Box>
    );
  };

  const historySection = (
    <Panel>
      {/* pb 留出滚动到列表末尾时的缓冲，最后一行徽章不再被窗口底边切掉 */}
      <VStack align="stretch" spacing={0} p={4} pb={6}>
        <HStack justify="space-between" mb={history.length > 0 ? 3 : 0}>
          <HStack spacing={2}>
            <History size={15} color={themeColor} />
            <Text fontSize="sm" fontWeight="semibold" color={textColor}>
              {t("downloadAccel.historyTitle")}
            </Text>
          </HStack>
          {history.length > 0 && (
            <Button
              size="xs"
              variant="ghost"
              color={subTextColor}
              leftIcon={<Trash2 size={12} />}
              isLoading={clearingHistory}
              onClick={handleClearHistory}
            >
              {t("downloadAccel.historyClear")}
            </Button>
          )}
        </HStack>
        {historyLoading ? (
          <Text fontSize="xs" color={subTextColor}>
            {t("downloadAccel.historyLoading")}
          </Text>
        ) : history.length === 0 ? (
          <Text fontSize="xs" color={subTextColor}>
            {t("downloadAccel.historyEmpty")}
          </Text>
        ) : (
          history.map((item, i) => historyRow(item, i))
        )}
      </VStack>
    </Panel>
  );

  const taskList = Object.values(dispTasks)
    // 已完成的任务只在历史区出现一份（活动区再列一张就是重复记录）
    .filter((t) => t.status !== STATUS_COMPLETED)
    .sort((a, b) => {
    // 进行中的排前面，新建任务不会被旧进度沉底；同档内按进度
    const rank = (s: number) => (s === STATUS_DOWNLOADING || s === STATUS_PREPARING || s === STATUS_PENDING ? 1 : 0);
    if (rank(b.status) !== rank(a.status)) return rank(b.status) - rank(a.status);
    return (
      b.downloadedBytes / Math.max(1, b.totalBytes) -
      a.downloadedBytes / Math.max(1, a.totalBytes)
    );
  });

  return (
    <VStack align="stretch" spacing={5} pb={10} px={8} maxW="1200px" mx="auto">
      <HStack align="center" minH="44px">
        <DownloadCloud size={24} color={themeColor} />
        <Heading size="lg" color={textColor} letterSpacing="-0.01em">
          {t("sidebar.downloadAccelerator")}
        </Heading>
      </HStack>

      {/* 下载位置：应用内统一配置，浏览器扩展交来的任务也落在这里 */}
      <Panel>
        <Box p={5}>
          <HStack justify="space-between" align="center" spacing={3}>
            <HStack spacing={2} minW={0}>
              <FolderOpen size={15} color={themeColor} style={{ flexShrink: 0 }} />
              <VStack align="start" spacing={0} minW={0}>
                <Text fontSize="sm" fontWeight="semibold" color={textColor}>
                  {t("downloadAccel.saveDirTitle")}
                </Text>
                <Text
                  fontSize="xs"
                  color={subTextColor}
                  isTruncated
                  title={saveDir || ""}
                  sx={{ minWidth: 0, overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }}
                >
                  {saveDir || t("downloadAccel.saveDirDefault")}
                </Text>
              </VStack>
            </HStack>
            <HStack spacing={2} flexShrink={0}>
              {saveDir && (
                <Button
                  size="xs"
                  variant="ghost"
                  color={subTextColor}
                  onClick={async () => {
                    try {
                      await saveSetting("accel_save_dir", null);
                      setSaveDir(null);
                      toast({ id: "ldt-dl",
                        title: t("downloadAccel.saveDirReset"),
                        status: "success",
                        duration: 1800,
                        isClosable: true,
                      });
                    } catch (e) {
                      toast({ id: "ldt-dl",
                        title: t("downloadAccel.saveDirSaveFailed", {
                          defaultValue: "保存下载位置失败",
                        }),
                        description: explainErrorText(e),
                        status: "error",
                        duration: 4000,
                        isClosable: true,
                      });
                    }
                  }}
                >
                  {t("downloadAccel.saveDirResetBtn")}
                </Button>
              )}
              <Button
                size="xs"
                leftIcon={<FolderOpen size={12} />}
                bg={themeColor}
                color={contrastText}
                _hover={{ opacity: 0.85 }}
                onClick={handlePickSaveDir}
              >
                {t("downloadAccel.saveDirChange")}
              </Button>
            </HStack>
          </HStack>
        </Box>
      </Panel>

      {/* 进度展示：弹窗（NDM 式）/ 鼠标穿透悬浮窗 / 关闭 */}
      <Panel>
        <Box p={5}>
          <HStack justify="space-between" align="center" spacing={3}>
            <HStack spacing={2} minW={0}>
              <Layers size={15} color={themeColor} style={{ flexShrink: 0 }} />
              <VStack align="start" spacing={0} minW={0}>
                <Text fontSize="sm" fontWeight="semibold" color={textColor}>
                  {t("downloadAccel.progressModeTitle")}
                </Text>
                <Text fontSize="xs" color={subTextColor}>
                  {progressMode === "popup"
                    ? t("downloadAccel.progressModePopupDesc")
                    : t("downloadAccel.progressModeOffDesc")}
                </Text>
              </VStack>
            </HStack>
            <HStack spacing={1} flexShrink={0} bg={trackBg} borderRadius="8px" p={1}>
              {(["popup", "off"] as const).map((m) => {
                const selected = progressMode === m;
                const label =
                  m === "popup"
                    ? t("downloadAccel.progressModePopup")
                    : t("downloadAccel.progressModeOff");
                return (
                  <Box
                    key={m}
                    as="button"
                    px={3}
                    py={1.5}
                    borderRadius="6px"
                    fontSize="xs"
                    fontWeight="medium"
                    color={selected ? contrastText : subTextColor}
                    bg={selected ? themeColor : "transparent"}
                    transition="all 150ms ease-out"
                    _hover={{ opacity: selected ? 0.85 : 1 }}
                    onClick={async () => {
                      touchedConfigRef.current.add("progressMode");
                      const request = ++progressRequestRef.current;
                      setProgressMode(m);
                      try {
                        await enqueueSettingWrite(() => invoke("accel_progress_mode_set", { mode: m }));
                        persistedProgressModeRef.current = m;
                        if (request !== progressRequestRef.current) return;
                        toast({ id: "ldt-dl",  title: t("downloadAccel.progressModeSaved"), status: "success", duration: 1500, isClosable: true });
                      } catch (e) {
                        if (request !== progressRequestRef.current) return;
                        setProgressMode(persistedProgressModeRef.current);
                        toast({ id: "ldt-dl",
                          title: t("downloadAccel.progressModeSaveFailed", {
                            defaultValue: "保存进度展示设置失败",
                          }),
                          description: explainErrorText(e),
                          status: "error",
                          duration: 4000,
                          isClosable: true,
                        });
                      }
                    }}
                  >
                    {label}
                  </Box>
                );
              })}
            </HStack>
          </HStack>
        </Box>
      </Panel>

      <Panel>
        <Box p={5}>
          <HStack spacing={3}>
            <Input
              className="ldt-input"
              placeholder="https://example.com/file.zip"
              value={url}
              onChange={(e) => setUrl(e.target.value)}
              size="md"
              flex={1}
              borderColor={useColorModeValue("rgba(15,23,42,0.18)", "rgba(255,255,255,0.25)")}
              _placeholder={{ color: subTextColor }}
              _focus={{ borderColor: themeColor, boxShadow: `0 0 0 1px ${themeColor}` }}
              onKeyDown={(e) => e.key === "Enter" && handleStart()}
            />
            <CustomSelect
              value={String(threads)}
              onChange={(v) => handleThreadsChange(Number(v))}
              options={ACCEL_THREAD_OPTIONS.map((n) => ({
                value: String(n),
                label: n === 0 ? t("downloadAccel.threadsAuto") : t("downloadAccel.threadsCount", { count: n }),
              }))}
              width="150px"
              height="42px"
            />
            <Button
              className="ldt-button"
              leftIcon={<Link2 size={15} />}
              bg={themeColor}
              color={contrastText}
              _hover={{ opacity: 0.85 }}
              _disabled={{ bg: useColorModeValue("gray.300", "whiteAlpha.200"), color: subTextColor, opacity: 1, cursor: "not-allowed" }}
              isLoading={starting}
              onClick={handleStart}
              isDisabled={!url.trim()}
              px={6}
            >
              {t("downloadAccel.start")}
            </Button>
          </HStack>
          {error && (
            <Text fontSize="xs" color="red.400" mt={2}>
              {error}
            </Text>
          )}
          {clipboardUrl && clipboardUrl !== url.trim() && (
            <Flex
              mt={3}
              pt={3}
              borderTop="1px solid"
              borderColor={useColorModeValue("rgba(15,23,42,0.08)", "rgba(255,255,255,0.10)")}
              align="center"
              gap={3}
            >
              <Link2 size={13} color={subTextColor} style={{ flexShrink: 0 }} />
              <Text fontSize="xs" color={subTextColor} flex={1} minW={0} isTruncated title={clipboardUrl}>
                {t("downloadAccel.clipboardFound")}
              </Text>
              <Button
                size="xs"
                variant="outline"
                borderColor={useColorModeValue("rgba(15,23,42,0.15)", "rgba(255,255,255,0.18)")}
                onClick={() => setUrl(clipboardUrl)}
              >
                {t("downloadAccel.clipboardUse")}
              </Button>
            </Flex>
          )}
        </Box>
      </Panel>

      {taskList.length > 0 && (
        <Panel>
          <VStack align="stretch" spacing={0} p={4}>
            {taskList.map((task, i) => (
              <Box
                key={task.id}
                pt={i === 0 ? 0 : 4}
                pb={i === taskList.length - 1 ? 0 : 4}
                borderTop={i > 0 ? "1px solid" : undefined}
                borderColor={i > 0 ? dividerColor : undefined}
                className="ldt-stagger"
                style={{ "--ldt-i": i } as React.CSSProperties}
              >
                {taskCard(task)}
              </Box>
            ))}
          </VStack>
        </Panel>
      )}

      {historySection}
    </VStack>
  );
}

