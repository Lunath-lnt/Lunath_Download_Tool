"use client";

import { Box, Flex, HStack, IconButton, Text, useColorMode, useColorModeValue } from "@chakra-ui/react";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { LuMinus, LuSquare, LuCopy, LuX, LuMoon, LuSun, LuDownload } from "react-icons/lu";
import { useCallback, useEffect, useState } from "react";
import { useThemeMode } from "@/contexts/theme-mode-context";

/**
 * 窗口标题栏（无系统装饰窗口的自绘顶栏）。
 *
 * - 顶栏空白处按下即拖动窗口（startDragging）
 * - 右侧：主题切换 / 最小化 / 最大化 / 关闭
 * - 最大化状态下图标在"还原"与"最大化"之间切换
 */
export function TitleBar() {
  const iconColor = useColorModeValue("gray.600", "gray.400");
  const hoverColor = useColorModeValue("gray.800", "gray.200");
  // 关闭键悬停统一用这个红：与 index.css 的 .lunath-window-close:hover 同色
  const closeHoverColor = "#e5484d";
  const minimizeHoverBg = useColorModeValue("gray.100", "gray.700");
  const bgColor = useColorModeValue("whiteAlpha.800", "blackAlpha.800");
  const { colorMode } = useColorMode();
  const { setThemeMode } = useThemeMode();
  const [isMaximized, setIsMaximized] = useState(false);

  /** 顶栏按下即拖动窗口；点在按钮/输入框上时不触发 */
  const handleMouseDown = useCallback(async (e: React.MouseEvent) => {
    const target = e.target as HTMLElement;
    if (target.closest("button") || target.closest("input")) {
      return;
    }
    try {
      await getCurrentWindow().startDragging();
    } catch (error) {
      console.error("拖动窗口失败:", error);
    }
  }, []);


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

  // 同步窗口最大化状态（拖拽到屏幕边缘触发最大化时也能同步图标）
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

  const btnProps = {
    className: "lunath-window-btn",
    variant: "solid" as const,
    borderRadius: "full" as const,
    bg: bgColor,
    backdropFilter: "blur(12px) saturate(150%)",
    color: iconColor,
    h: "36px",
    minW: "36px",
    w: "36px",
    _hover: { color: hoverColor, bg: minimizeHoverBg },
    _active: { color: hoverColor, bg: minimizeHoverBg },
  };

  return (
    <Box
      position="fixed"
      top={0}
      left={0}
      right={0}
      h="48px"
      zIndex={999}
      className="lunathbox-titlebar"
      data-scrolled="0"
      data-tauri-drag-region
      onMouseDown={handleMouseDown}
    >
      <Flex justify="space-between" align="center" h="full" pl={4} pr={4}>
        <HStack spacing={2.5} align="center">
          <Flex
            data-tauri-drag-region
            align="center"
            justify="center"
            w="26px"
            h="26px"
            borderRadius="7px"
            bg="linear-gradient(135deg, #4c8dff, #8b5cf6)"
            color="white"
            flexShrink={0}
            onMouseDown={(e) => e.stopPropagation()}
          >
            <LuDownload size={14} />
          </Flex>
          <Text
            fontSize="13px"
            fontWeight="semibold"
            color={iconColor}
            onMouseDown={(e) => e.stopPropagation()}
          >
            Lunath Download Tool
          </Text>
        </HStack>

        <HStack id="window-controls" spacing={2} h="40px" align="center" onMouseDown={(e) => e.stopPropagation()}>
          {/* 浅/深快捷切换 */}
          <IconButton
            icon={colorMode === "dark" ? <LuSun size={17} /> : <LuMoon size={17} />}
            aria-label={colorMode === "dark" ? "切换到浅色模式" : "切换到深色模式"}
            {...btnProps}
            onClick={() => setThemeMode(colorMode === "dark" ? "light" : "dark")}
          />
          <IconButton
            icon={<LuMinus size={18} />}
            aria-label="最小化"
            {...btnProps}
            onClick={handleMinimize}
          />
          <IconButton
            icon={isMaximized ? <LuCopy size={16} /> : <LuSquare size={15} />}
            aria-label={isMaximized ? "还原" : "最大化"}
            {...btnProps}
            onClick={handleToggleMaximize}
          />
          <IconButton
            icon={<LuX size={18} />}
            aria-label="关闭"
            className="lunath-window-btn lunath-window-close"
            variant="solid"
            borderRadius="full"
            bg={bgColor}
            backdropFilter="blur(12px) saturate(150%)"
            color={iconColor}
            h="36px"
            minW="36px"
            w="36px"
            _hover={{ color: "white", bg: closeHoverColor }}
            _active={{ color: "white", bg: closeHoverColor }}
            onClick={handleClose}
          />
        </HStack>
      </Flex>
    </Box>
  );
}
