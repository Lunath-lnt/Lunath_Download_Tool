"use client";

import {
  Box,
  Button,
  Flex,
  HStack,
  Input,
  Progress,
  Text,
  VStack,
  useColorModeValue,
  useToast,
} from "@chakra-ui/react";
import { invoke } from "@tauri-apps/api/core";
import { ArrowDown, ArrowUp, Magnet, Pause, Play, Trash2 } from "lucide-react";
import { useCallback, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { Panel } from "@/components/ui/panel";
import { CustomSelect } from "@/components/special/custom-select";
import { explainErrorText } from "@/lib/error-explain";
import { formatSpeed } from "@/lib/accel-shared";

interface QueueStatus {
  limit: number;
  strategy: string;
  activeIds: string[];
  pending: {
    id: string;
    fileName: string;
    totalBytes: number;
    downloadedBytes: number;
    queueOrder: number;
  }[];
}

interface TorrentTask {
  id: number;
  name: string;
  state: string;
  progressBytes: number;
  totalBytes: number;
  uploadedBytes: number;
  downloadBps: number;
  uploadBps: number;
  finished: boolean;
  outputFolder: string;
  error?: string | null;
}

function formatBytes(n: number) {
  if (!Number.isFinite(n) || n <= 0) return "0 B";
  const units = ["B", "KB", "MB", "GB", "TB"];
  let value = n;
  let i = 0;
  while (value >= 1024 && i < units.length - 1) {
    value /= 1024;
    i += 1;
  }
  return `${value >= 100 || i === 0 ? Math.round(value) : value.toFixed(1)} ${units[i]}`;
}

export function FullModeDownloadPanel() {
  const { t, i18n } = useTranslation();
  const zh = i18n.language?.startsWith("zh");
  const toast = useToast();
  const textColor = useColorModeValue("gray.800", "#f2f4f8");
  const subText = useColorModeValue("gray.500", "gray.400");
  const divider = useColorModeValue("gray.200", "rgba(255,255,255,0.10)");
  const track = useColorModeValue("gray.100", "whiteAlpha.100");
  const torrentAccent = useColorModeValue("#c2410c", "#fb923c");
  const [queue, setQueue] = useState<QueueStatus | null>(null);
  const [limitText, setLimitText] = useState("5");
  const [torrents, setTorrents] = useState<TorrentTask[]>([]);
  const [busyId, setBusyId] = useState<string | number | null>(null);

  const showError = useCallback(
    (error: unknown) =>
      toast({
        id: "ldt-dl",
        title: explainErrorText(error),
        status: "error",
        duration: 4000,
        isClosable: true,
      }),
    [toast],
  );

  const refresh = useCallback(async () => {
    try {
      const q = await invoke<QueueStatus>("accel_get_queue_settings");
      setQueue(q);
      setLimitText((current) => (document.activeElement?.id === "ldt-queue-limit" ? current : String(q.limit)));
    } catch {
      // 队列读取失败时保留上一帧，不阻塞下载页其它功能。
    }
    try {
      setTorrents(await invoke<TorrentTask[]>("bt_list"));
    } catch {
      // 全量模式刚切换或 BT 会话初始化中，下一轮再试。
    }
  }, []);

  useEffect(() => {
    void refresh();
    const timer = window.setInterval(() => void refresh(), 1800);
    return () => window.clearInterval(timer);
  }, [refresh]);

  const saveLimit = async () => {
    const value = Math.max(1, Math.min(30, Math.round(Number(limitText) || 5)));
    setLimitText(String(value));
    try {
      await invoke("accel_set_max_concurrent", { limit: value });
      await refresh();
    } catch (e) {
      showError(e);
    }
  };

  const setStrategy = async (strategy: string) => {
    try {
      await invoke("accel_set_queue_strategy", { strategy });
      await refresh();
    } catch (e) {
      showError(e);
    }
  };

  const move = async (id: string, direction: "up" | "down") => {
    try {
      await invoke("accel_queue_move", { id, direction });
      await refresh();
    } catch (e) {
      showError(e);
    }
  };

  const torrentAction = async (id: number, action: "pause" | "resume" | "delete") => {
    setBusyId(id);
    try {
      if (action === "delete") {
        await invoke("bt_delete", { id, deleteFiles: false });
      } else {
        await invoke(action === "pause" ? "bt_pause" : "bt_resume", { id });
      }
      await refresh();
    } catch (e) {
      showError(e);
    } finally {
      setBusyId(null);
    }
  };

  const stateLabel = (task: TorrentTask) => {
    if (task.finished) return zh ? "已完成" : "Completed";
    if (task.state === "paused") return zh ? "已暂停" : "Paused";
    if (task.state === "error") return zh ? "失败" : "Error";
    if (task.state === "initializing") return zh ? "准备中" : "Initializing";
    return zh ? "下载中" : "Downloading";
  };

  return (
    <>
      <Panel id="fullmode-queue" className="ldt-fullmode-module ldt-queue-module">
        <Box p={5}>
          <Text className="ldt-module-kicker">QUEUE SCHEDULER / 01</Text>
          <HStack justify="space-between" align="center" spacing={4} mb={4}>
            <Box minW={0}>
              <Text fontSize="sm" fontWeight="600" color={textColor}>
                {zh ? "下载队列与并发" : "Download queue and concurrency"}
              </Text>
              <Text fontSize="xs" color={subText}>
                {zh
                  ? `运行中 ${queue?.activeIds.length || 0} / ${queue?.limit || limitText}`
                  : `Active ${queue?.activeIds.length || 0} / ${queue?.limit || limitText}`}
              </Text>
            </Box>
            <HStack spacing={2} flexShrink={0}>
              <Input
                id="ldt-queue-limit"
                value={limitText}
                w="68px"
                h="34px"
                textAlign="center"
                inputMode="numeric"
                color={textColor}
                borderColor={divider}
                onChange={(e) => setLimitText(e.target.value.replace(/[^0-9]/g, ""))}
                onBlur={() => void saveLimit()}
                onKeyDown={(e) => e.key === "Enter" && e.currentTarget.blur()}
                aria-label={zh ? "同时下载数量" : "Concurrent downloads"}
              />
              <CustomSelect
                value={queue?.strategy || "fifo"}
                onChange={(value) => void setStrategy(value)}
                options={[
                  { value: "fifo", label: zh ? "先入先下" : "FIFO" },
                  { value: "lifo", label: zh ? "后入先下" : "LIFO" },
                  { value: "name", label: zh ? "按名称" : "By name" },
                  { value: "size", label: zh ? "大文件优先" : "Largest first" },
                  { value: "custom", label: zh ? "手动顺序" : "Manual" },
                ]}
                width="138px"
                height="34px"
              />
            </HStack>
          </HStack>

          {queue && queue.activeIds.length > 0 && (
            <Text fontSize="xs" color={subText} mb={2} wordBreak="break-all">
              {zh ? "运行中：" : "Active: "}
              {queue.activeIds.join(" · ")}
            </Text>
          )}

          {queue?.pending.length ? (
            <VStack align="stretch" spacing={0}>
              {queue.pending.map((item, index) => (
                <Flex
                  key={item.id}
                  align="center"
                  gap={2}
                  py={2}
                  borderTop={index === 0 ? "none" : "1px solid"}
                  borderColor={divider}
                >
                  <Text fontSize="xs" color={subText} w="22px" flexShrink={0}>
                    {index + 1}
                  </Text>
                  <Box minW={0} flex={1}>
                    <Text fontSize="xs" fontWeight="600" color={textColor} isTruncated title={item.fileName}>
                      {item.fileName}
                    </Text>
                    <Text fontSize="11px" color={subText}>
                      {formatBytes(item.downloadedBytes)} /{" "}
                      {item.totalBytes > 0 ? formatBytes(item.totalBytes) : "?"}
                    </Text>
                  </Box>
                  <Button
                    size="xs"
                    variant="ghost"
                    aria-label="move queue item up"
                    isDisabled={index === 0}
                    onClick={() => void move(item.id, "up")}
                  >
                    <ArrowUp size={13} />
                  </Button>
                  <Button
                    size="xs"
                    variant="ghost"
                    aria-label="move queue item down"
                    isDisabled={index === queue.pending.length - 1}
                    onClick={() => void move(item.id, "down")}
                  >
                    <ArrowDown size={13} />
                  </Button>
                </Flex>
              ))}
            </VStack>
          ) : (
            <Text fontSize="xs" color={subText}>
              {zh ? "等待队列为空" : "Waiting queue is empty"}
            </Text>
          )}
        </Box>
      </Panel>

      <Panel id="fullmode-torrent" className="ldt-fullmode-module ldt-torrent-module">
        <Box p={5}>
          <Text className="ldt-module-kicker">P2P ENGINE / 02</Text>
          <HStack spacing={2} mb={3}>
            <Magnet size={16} color={torrentAccent} />
            <Text fontSize="sm" fontWeight="700" color={textColor}>
              {zh ? "BitTorrent / 磁链任务" : "BitTorrent / magnet tasks"}
            </Text>
          </HStack>
          {torrents.length === 0 ? (
            <Box className="ldt-module-empty">
              <span><Magnet size={18} /></span>
              <Text fontSize="xs" color={subText}>
                {zh
                  ? "当前没有磁链任务；在上方粘贴 magnet:? 即可进入 P2P 队列。"
                  : "No magnet tasks yet. Paste a magnet:? link above to enter the P2P queue."}
              </Text>
            </Box>
          ) : (
            <VStack align="stretch" spacing={0}>
              {torrents.map((task, index) => {
                const pct =
                  task.totalBytes > 0
                    ? Math.min(100, (task.progressBytes / task.totalBytes) * 100)
                    : task.finished
                      ? 100
                      : 0;
                const busy = busyId === task.id;
                return (
                  <Box
                    key={task.id}
                    py={3}
                    borderTop={index === 0 ? "none" : "1px solid"}
                    borderColor={divider}
                  >
                    <Flex align="center" gap={2}>
                      <Text fontSize="xs" fontWeight="600" color={textColor} flex={1} minW={0} isTruncated title={task.name}>
                        {task.name}
                      </Text>
                      <Text fontSize="11px" color={subText} flexShrink={0}>
                        {stateLabel(task)}
                      </Text>
                      {task.state === "paused" ? (
                        <Button
                          size="xs"
                          variant="ghost"
                          aria-label="resume torrent"
                          isLoading={busy}
                          onClick={() => void torrentAction(task.id, "resume")}
                        >
                          <Play size={13} />
                        </Button>
                      ) : (
                        <Button
                          size="xs"
                          variant="ghost"
                          aria-label="pause torrent"
                          isLoading={busy}
                          onClick={() => void torrentAction(task.id, "pause")}
                        >
                          <Pause size={13} />
                        </Button>
                      )}
                      <Button
                        size="xs"
                        variant="ghost"
                        colorScheme="red"
                        aria-label="remove torrent"
                        isLoading={busy}
                        onClick={() => void torrentAction(task.id, "delete")}
                      >
                        <Trash2 size={13} />
                      </Button>
                    </Flex>
                    <Progress
                      mt={2}
                      value={pct}
                      size="xs"
                      borderRadius="full"
                      bg={track}
                      colorScheme={task.state === "error" ? "red" : "blue"}
                    />
                    <HStack mt={1.5} spacing={3}>
                      <Text fontSize="11px" color={subText}>
                        {formatBytes(task.progressBytes)} / {formatBytes(task.totalBytes)}
                      </Text>
                      {task.downloadBps > 0 && (
                        <Text fontSize="11px" color="blue.400">
                          ↓ {formatSpeed(task.downloadBps, zh ? "zh" : "en")}
                        </Text>
                      )}
                      {task.uploadBps > 0 && (
                        <Text fontSize="11px" color={subText}>
                          ↑ {formatSpeed(task.uploadBps, zh ? "zh" : "en")}
                        </Text>
                      )}
                    </HStack>
                    {task.error && (
                      <Text fontSize="11px" color="red.400" mt={1} wordBreak="break-all">
                        {task.error}
                      </Text>
                    )}
                  </Box>
                );
              })}
            </VStack>
          )}
        </Box>
      </Panel>
    </>
  );
}
