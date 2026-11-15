"use client";

/**
 * 下载悬浮窗（独立窗口 /accel-float，鼠标穿透）。
 *
 * 后端创建窗口后立刻 set_ignore_cursor_events(true)：整块区域完全不响应
 * 鼠标（点击/滚轮全部穿到下层），只做展示 —— 总速度、任务数、每个活动
 * 任务的迷你进度条。常驻右下角，托盘/设置里可开关。
 */

import { Box, Text, HStack, useColorModeValue } from "@chakra-ui/react";
import { useEffect, useMemo, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { useTranslation } from "react-i18next";
import { DownloadCloud } from "lucide-react";
import { useThemeColor } from "@/contexts/theme-color-context";
import {
  useAccelTasks,
  formatSpeed,
  STATUS_DOWNLOADING,
  STATUS_PREPARING,
} from "@/lib/accel-shared";

interface MiniTask {
  fileName: string;
  pct: number;
  speedBps: number;
  paused?: boolean;
}

export default function AccelFloatPage() {
  const { t } = useTranslation();
  const { getActiveColor } = useThemeColor();
  const themeColor = getActiveColor();
  const fg = useColorModeValue("#f2f4f8", "#f2f4f8");
  const muted = "rgba(242,244,248,0.55)";
  const track = "rgba(255,255,255,0.14)";

  // 透明窗固定深色底（亮色模式下悬浮在壁纸上也要能看清）
  const bg = "rgba(22,24,30,0.82)";
  const border = "rgba(255,255,255,0.12)";

  const [tasks, setTasks] = useState<Record<string, MiniTask>>({});
  // 回填已有任务快照：中途开悬浮窗也能看到进行中/暂停中的任务
  const { tasks: snapshot } = useAccelTasks();
  useEffect(() => {
    for (const s of Object.values(snapshot)) {
      const paused = s.status !== STATUS_DOWNLOADING && s.status !== STATUS_PREPARING;
      setTasks((prev) => {
        if (prev[s.id]) return prev;
        const next = { ...prev };
        next[s.id] = {
          fileName: s.fileName,
          pct: s.totalBytes > 0 ? Math.min(100, (s.downloadedBytes / s.totalBytes) * 100) : 0,
          speedBps: paused ? 0 : s.speedBps,
          paused,
        };
        return next;
      });
    }
  }, [snapshot]);

  useEffect(() => {
    const un = listen<{
      id: string;
      fileName: string;
      totalBytes: number;
      downloadedBytes: number;
      speedBps: number;
      status: number;
      segments: { index: number; startByte: number; endByte: number; downloadedBytes: number }[];
    }>("accel-progress", (e) => {
      const s = e.payload;
      const active = s.status === STATUS_DOWNLOADING || s.status === STATUS_PREPARING;
      setTasks((prev) => {
        const next = { ...prev };
        if (active) {
          const pct =
            s.totalBytes > 0
              ? Math.min(100, (s.downloadedBytes / s.totalBytes) * 100)
              : 0;
          next[s.id] = { fileName: s.fileName, pct, speedBps: s.speedBps };
        } else {
          delete next[s.id];
        }
        // 悬浮窗最多画 4 条，多了保留速度最快的前 4
        const arr = Object.entries(next);
        if (arr.length > 4) {
          arr.sort((a, b) => b[1].speedBps - a[1].speedBps);
          const keep = new Set(arr.slice(0, 4).map(([id]) => id));
          for (const id of Object.keys(next)) if (!keep.has(id)) delete next[id];
        }
        return next;
      });
    });
    const unRemoved = listen<string>("accel-task-removed", (e) => {
      setTasks((prev) => {
        const next = { ...prev };
        delete next[e.payload];
        return next;
      });
    });
    return () => {
      un.then((fn) => fn()).catch(() => {});
      unRemoved.then((fn) => fn()).catch(() => {});
    };
  }, []);

  const list = useMemo(() => Object.values(tasks), [tasks]);
  // 300x78 的悬浮窗只装得下 2 行任务条，超出的折叠成 "+N"（计数按真实总数，含被裁剪项）
  const shown = useMemo(() => list.slice(0, 2), [list]);
  const overflow = Math.max(0, list.length - shown.length);
  const totalSpeed = list.reduce((a, t) => a + t.speedBps, 0);
  const idle = list.length === 0;

  return (
    <Box
      w="100vw"
      h="100vh"
      p="6px"
      bg="transparent"
      overflow="hidden"
      userSelect="none"
      style={{ WebkitAppRegion: "no-drag" } as React.CSSProperties}
    >
      <Box
        bg={bg}
        border="1px solid"
        borderColor={border}
        borderRadius="12px"
        px={3}
        py={2}
        backdropFilter="blur(14px)"
        boxShadow="0 6px 24px rgba(0,0,0,0.35)"
      >
        <HStack spacing={2} mb={idle ? 0 : 1}>
          <DownloadCloud size={14} color={totalSpeed > 0 ? themeColor : muted} />
          <Text fontSize="13px" fontWeight="bold" color={totalSpeed > 0 ? fg : muted}>
            {idle ? t("downloadAccel.floatIdle") : formatSpeed(totalSpeed)}
          </Text>
          {!idle && (
            <Text fontSize="11px" color={muted} ml="auto">
              {t("downloadAccel.floatTaskCount", { count: list.length })}
            </Text>
          )}
        </HStack>
        {!idle && (
          <VStackSimple gap="3px">
            {shown.map((tk) => (
              <Box key={tk.fileName} w="100%">
                <Text
                  fontSize="11px"
                  color={tk.paused ? muted : fg}
                  isTruncated
                  maxW="270px"
                  title={tk.fileName}
                  lineHeight="1.2"
                >
                  {tk.fileName}
                </Text>
                <Box h="4px" w="100%" bg={track} borderRadius="2px" overflow="hidden" mt="1px">
                  <Box
                    h="100%"
                    w={`${tk.pct}%`}
                    bg={themeColor}
                    borderRadius="2px"
                    transition="width 500ms linear"
                  />
                </Box>
              </Box>
            ))}
            {overflow > 0 && (
              <Text fontSize="10px" color={muted}>
                +{overflow}
              </Text>
            )}
          </VStackSimple>
        )}
      </Box>
    </Box>
  );
}

/** 迷你竖排（避免引入 Chakra VStack 的默认间距配置） */
function VStackSimple({ children, gap }: { children: React.ReactNode; gap: string }) {
  return <div style={{ display: "flex", flexDirection: "column", gap }}>{children}</div>;
}
