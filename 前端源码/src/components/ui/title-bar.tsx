"use client";

import { Box, Flex, HStack, Text, useColorMode, useColorModeValue } from "@chakra-ui/react";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { useCallback, useEffect, useState } from "react";
import { useThemeMode } from "@/contexts/theme-mode-context";

/**
 * 窗口标题栏（无系统装饰窗口的自绘顶栏）。
 *
 * 拖动窗口用**原生** `data-tauri-drag-region` 属性，不用 JS 的 onMouseDown +
 * startDragging —— 后者在 WebView2 里必须由用户手势直接触发，经过 React 的
 * 合成事件后经常被判定为「非用户手势」而静默失败，表现为窗口拖不动。
 * 原生属性由 Tauri 在 WebView2 层面直接接管，最稳。
 *
 * 按钮区必须显式 `data-tauri-drag-region` 排除：属性一旦标在父节点上，
 * 浏览器会把它连同子树一起当作拖动区，按钮就点不动了。
 */
export function TitleBar({ onOpenSettings }: { onOpenSettings?: () => void }) {
  const iconColor = useColorModeValue("gray.600", "gray.300");
  const hoverColor = useColorModeValue("gray.800", "white");
  const closeHoverColor = "#e5484d";
  const minimizeHoverBg = useColorModeValue("gray.200", "whiteAlpha.300");
  const bgColor = useColorModeValue("whiteAlpha.800", "blackAlpha.700");
  const { colorMode } = useColorMode();
  const { setThemeMode } = useThemeMode();
  const [isMaximized, setIsMaximized] = useState(false);

  const handleMinimize = async () => {
    try {
      await getCurrentWindow().minimize();
    } catch (error) {
      console.error("最小化失败:", error);
    }
  };

  const handleToggleMaximize = async () => {
    try {
      await getCurrentWindow().toggleMaximize();
    } catch (error) {
      console.error("切换最大化失败:", error);
    }
  };

  const handleClose = async () => {
    try {
      await getCurrentWindow().close();
    } catch (error) {
      console.error("关闭窗口失败:", error);
    }
  };

  // 同步窗口最大化状态（拖到屏幕边缘触发最大化时也要同步图标）
  useEffect(() => {
    const appWindow = getCurrentWindow();
    let unlisten: (() => void) | undefined;
    (async () => {
      try {
        setIsMaximized(await appWindow.isMaximized());
        unlisten = await appWindow.onResized(async () => {
          setIsMaximized(await appWindow.isMaximized());
        });
      } catch (error) {
        console.error("初始化最大化状态失败:", error);
      }
    })();
    return () => {
      unlisten?.();
    };
  }, []);

  const btnStyle = {
    display: "flex" as const,
    alignItems: "center" as const,
    justifyContent: "center" as const,
    w: "34px",
    h: "34px",
    borderRadius: "full",
    bg: bgColor,
    color: iconColor,
    backdropFilter: "blur(12px) saturate(150%)",
    WebkitBackdropFilter: "blur(12px) saturate(150%)",
    border: "1px solid",
    borderColor: useColorModeValue("rgba(15,23,42,0.10)", "rgba(255,255,255,0.14)"),
    cursor: "pointer",
    transition: "background 0.15s ease-out, color 0.15s ease-out, transform 0.15s ease-out",
    _hover: { bg: minimizeHoverBg, color: hoverColor },
    _active: { transform: "scale(0.92)" },
  };

  return (
    <Flex
      className="ldt-titlebar"
      data-tauri-drag-region="deep"
      position="fixed"
      top={0}
      left={0}
      right={0}
      h="44px"
      zIndex={1000}
      align="center"
      justify="space-between"
      pl={4}
      pr={3}
      // 标题栏整条都是拖动区，但按钮区需要排除 —— 见下方 data-tauri-drag-region="false"
      sx={{ pointerEvents: "auto" }}
    >
      <HStack spacing={2.5} align="center">
        {/* 图标：与用户提供的「极简黑色下载图标」同款线条 */}
        <Box w="20px" h="20px" flexShrink={0} color={iconColor} pointerEvents="none">
          <DownloadGlyph />
        </Box>
        <Text
          fontSize="13px"
          fontWeight="semibold"
          color={iconColor}
          userSelect="none"
        >
          Lunath Download Tool
        </Text>
      </HStack>

      {/* 窗口按钮：data-tauri-drag-region="false" 明确排除拖动，否则点不动 */}
      <HStack spacing={1.5} align="center" data-tauri-drag-region="false">
        <Box
          as="button"
          aria-label="设置"
          title="设置"
          onClick={() => onOpenSettings?.()}
          {...btnStyle}
        >
          <SettingsIcon />
        </Box>
        <Box
          as="button"
          aria-label={colorMode === "dark" ? "切换到浅色模式" : "切换到深色模式"}
          title={colorMode === "dark" ? "切换到浅色模式" : "切换到深色模式"}
          onClick={() => setThemeMode(colorMode === "dark" ? "light" : "dark")}
          {...btnStyle}
        >
          {colorMode === "dark" ? (
            <SunIcon />
          ) : (
            <MoonIcon />
          )}
        </Box>
        <Box
          as="button"
          aria-label="最小化"
          title="最小化"
          onClick={handleMinimize}
          {...btnStyle}
        >
          <MinusIcon />
        </Box>
        <Box
          as="button"
          aria-label={isMaximized ? "还原" : "最大化"}
          title={isMaximized ? "还原" : "最大化"}
          onClick={handleToggleMaximize}
          {...btnStyle}
        >
          <SquareIcon maximized={isMaximized} />
        </Box>
        <Box
          as="button"
          aria-label="关闭"
          title="关闭"
          onClick={handleClose}
          {...btnStyle}
          _hover={{ bg: closeHoverColor, color: "white" }}
          _active={{ transform: "scale(0.92)" }}
        >
          <XIcon />
        </Box>
      </HStack>
    </Flex>
  );
}

/** 线性图标，线宽统一 1.6，尺寸 15-16 */
function SunIcon() {
  return (
    <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round">
      <circle cx="12" cy="12" r="4" />
      <path d="M12 2v2M12 20v2M4.93 4.93l1.41 1.41M17.66 17.66l1.41 1.41M2 12h2M20 12h2M6.34 17.66l-1.41 1.41M19.07 4.93l-1.41 1.41" />
    </svg>
  );
}

function MoonIcon() {
  return (
    <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round">
      <path d="M21 12.79A9 9 0 1111.21 3 7 7 0 0021 12.79z" />
    </svg>
  );
}

function MinusIcon() {
  return (
    <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round">
      <path d="M5 12h14" />
    </svg>
  );
}

function SquareIcon({ maximized }: { maximized: boolean }) {
  return (
    <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
      {maximized ? (
        <>
          <rect x="3" y="7" width="12" height="12" rx="1.5" />
          <path d="M9 7V5.5A1.5 1.5 0 0110.5 4H18a2 2 0 012 2v7.5a1.5 1.5 0 01-1.5 1.5H17" />
        </>
      ) : (
        <rect x="4" y="4" width="16" height="16" rx="1.5" />
      )}
    </svg>
  );
}

/** 下载图标：与用户提供的「极简黑色下载图标」同款线条 */
function DownloadGlyph() {
  return (
    <svg width="100%" height="100%" viewBox="0 0 100 100" fill="none" stroke="currentColor" strokeWidth="7" strokeLinecap="round" strokeLinejoin="round">
      <path d="M50 22 L50 56" />
      <path d="M33 40 L50 57 L67 40" />
      <path d="M25 58 L25 70 L75 70 L75 58" />
    </svg>
  );
}

function SettingsIcon() {
  return (
    <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round">
      <circle cx="12" cy="12" r="3" />
      <path d="M19.4 15a1.65 1.65 0 00.33 1.82l.06.06a2 2 0 11-2.83 2.83l-.06-.06a1.65 1.65 0 00-1.82-.33 1.65 1.65 0 00-1 1.51V21a2 2 0 11-4 0v-.09A1.65 1.65 0 008 19.4a1.65 1.65 0 00-1.82.33l-.06.06a2 2 0 11-2.83-2.83l.06-.06A1.65 1.65 0 003.68 15a1.65 1.65 0 00-1.51-1H2a2 2 0 110-4h.09A1.65 1.65 0 003.6 9a1.65 1.65 0 00-.33-1.82l-.06-.06a2 2 0 112.83-2.83l.06.06A1.65 1.65 0 008 4.6a1.65 1.65 0 001-1.51V3a2 2 0 114 0v.09a1.65 1.65 0 001 1.51 1.65 1.65 0 001.82-.33l.06-.06a2 2 0 112.83 2.83l-.06.06A1.65 1.65 0 0019.4 8.6a1.65 1.65 0 001.51 1H21a2 2 0 110 4h-.09a1.65 1.65 0 00-1.51 1z" />
    </svg>
  );
}

function XIcon() {
  return (
    <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round">
      <path d="M6 6l12 12M18 6L6 18" />
    </svg>
  );
}
