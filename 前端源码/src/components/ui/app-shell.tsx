"use client";

import { Box, Flex, useColorModeValue } from "@chakra-ui/react";
import { TitleBar } from "@/components/ui/title-bar";
import { WallpaperLayer } from "@/components/ui/wallpaper-layer";
import { SettingsPanel } from "@/components/ui/settings-panel";
import { useEffect, useState, type ReactNode } from "react";

/**
 * 应用外壳：壁纸层 + 自绘标题栏 + 内容区。
 *
 * 标题栏浮在内容之上（48px），内容区顶部留出同样的高度，
 * 页面滚动时标题栏保持原位。
 */
export function AppShell({ children }: { children: ReactNode }) {
  const [bgBlur, setBgBlur] = useState(0);
  const scrollBg = useColorModeValue("rgba(255,255,255,0.72)", "rgba(10,10,10,0.72)");

  // 读取壁纸模糊设置；同时把 data-bg-on 写到 <html> 上，
  // index.css 据此决定要不要开毛玻璃（没壁纸时开模糊纯属白烧 GPU）
  useEffect(() => {
    (async () => {
      try {
        const { store } = await import("@/lib/store");
        const blur = await store.get<number>("accel_bg_blur");
        if (typeof blur === "number" && blur >= 0) setBgBlur(blur);
        // 壁纸始终存在（内置预设），所以 data-bg-on 恒为 1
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
        <Box pt="64px" minH="100%">
          {children}
        </Box>
      </Box>
      <TitleBar />
      <SettingsPanel />
    </Box>
  );
}
