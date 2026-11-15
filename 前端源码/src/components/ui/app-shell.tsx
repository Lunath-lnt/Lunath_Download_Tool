"use client";

import { Box, useColorModeValue } from "@chakra-ui/react";
import { TitleBar } from "@/components/ui/title-bar";
import { WallpaperLayer } from "@/components/ui/wallpaper-layer";
import { SettingsPanel } from "@/components/ui/settings-panel";
import { useEffect, useState, type ReactNode } from "react";

/**
 * 应用外壳：壁纸层 + 自绘标题栏 + 内容区。
 *
 * 标题栏浮在内容之上（44px），内容区顶部留出同样的高度。
 * 设置抽屉的开关状态放在这里，由标题栏的齿轮按钮触发 ——
 * 之前齿轮做成独立的 position:fixed 悬浮按钮，会压在标题栏的主题按钮上，
 * 两个按钮互相遮挡，点哪个都没反应。
 */
export function AppShell({ children }: { children: ReactNode }) {
  const [bgBlur, setBgBlur] = useState(0);
  const [settingsOpen, setSettingsOpen] = useState(false);

  // 读取壁纸模糊设置；同时把 data-bg-on 写到 <html> 上，
  // index.css 据此决定要不要开毛玻璃（没壁纸时开模糊纯属白烧 GPU）
  useEffect(() => {
    (async () => {
      try {
        const { store } = await import("@/lib/store");
        const blur = await store.get<number>("accel_bg_blur");
        if (typeof blur === "number" && blur >= 0) setBgBlur(blur);
        document.documentElement.setAttribute("data-bg-on", "1");
      } catch {
        document.documentElement.setAttribute("data-bg-on", "1");
      }
    })();
  }, []);

  return (
    <Box position="fixed" inset={0} overflow="hidden">
      <WallpaperLayer blur={bgBlur} />
      {/* 内容层：背景透明，让壁纸透上来 */}
      <Box position="relative" zIndex={1} h="100%" overflowY="auto" id="app-main-scroll">
        <Box pt="60px" minH="100%">
          {children}
        </Box>
      </Box>
      <TitleBar onOpenSettings={() => setSettingsOpen(true)} />
      <SettingsPanel open={settingsOpen} onOpenChange={setSettingsOpen} />
    </Box>
  );
}
