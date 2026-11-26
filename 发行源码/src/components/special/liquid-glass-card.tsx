"use client";

import { Box, BoxProps, useColorModeValue } from "@chakra-ui/react";
import { getBorderGlowStyle } from "@/hooks/use-glow-effect";
import { useLiquidGlassRefraction } from "@/components/special/liquid-glass-svg-filter";
import { useMemo } from "react";

interface LiquidGlassCardProps extends BoxProps {
  children: React.ReactNode;
  className?: string;
  /** 强制启用液态玻璃效果（忽略全局开关） */
  forceGlass?: boolean;
}

/**
 * 卡片容器：半透明 + 毛玻璃 + 边缘折射。
 *
 * 壁纸铺出来时卡片透出壁纸并加毛玻璃（.lunath-frost）；
 * 没有壁纸时退回不透明面板底色，保证文字对比度。
 */
export function LiquidGlassCard({
  children,
  className,
  forceGlass = false,
  ...props
}: LiquidGlassCardProps) {
  const { svgSupported } = useLiquidGlassRefraction(forceGlass);

  // 有壁纸时用半透明 + 毛玻璃；没有壁纸用不透明底色
  const glassBg = useColorModeValue("rgba(255,255,255,0.82)", "rgba(20,22,28,0.78)");
  const glassBorder = useColorModeValue("rgba(255,255,255,0.55)", "rgba(255,255,255,0.16)");
  const solidBg = useColorModeValue("rgba(255,255,255,0.92)", "rgba(23,24,28,0.92)");
  const solidBorder = useColorModeValue("gray.200", "rgba(255,255,255,0.09)");
  const glowColor = useColorModeValue("rgba(255,255,255,0.8)", "rgba(255,255,255,0.5)");

  const edgeFilter = svgSupported ? "url(#lunathbox-liquid-glass-filter)" : "none";

  const cardStyles = useMemo(() => {
    const base: any = {
      bg: forceGlass ? glassBg : solidBg,
      borderRadius: "xl" as const,
      border: "1px solid",
      borderColor: forceGlass ? glassBorder : solidBorder,
      transition: "background 0.45s, border-color 0.45s",
    };
    if (forceGlass) {
      // 模糊值由 CSS class .lunath-frost 提供（12px + saturate），
      // 这里只补 Webkit 前缀与兜底值
      base.backdropFilter = "blur(12px) saturate(150%)";
      base.WebkitBackdropFilter = "blur(12px) saturate(150%)";
    }
    return base;
  }, [forceGlass, glassBg, glassBorder, solidBg, solidBorder]);

  const borderGlowStyle = useMemo(() => getBorderGlowStyle(glowColor), [glowColor]);

  return (
    <Box
      className={`jelly-bounce-card${forceGlass ? " lunath-frost" : ""}${className ? ` ${className}` : ""}`}
      {...cardStyles}
      position="relative"
      overflow="visible"
      {...props}
    >
      {/* 边缘折射条 —— 独立叠加层，仅覆盖边缘 10px，卡片内部完全不受影响 */}
      {forceGlass && svgSupported && (
        <>
          <Box position="absolute" top={0} left={0} w="100%" h="10px" zIndex={0}
            backdropFilter={edgeFilter} sx={{ WebkitBackdropFilter: edgeFilter }}
            bg="transparent" pointerEvents="none" />
          <Box position="absolute" bottom={0} left={0} w="100%" h="10px" zIndex={0}
            backdropFilter={edgeFilter} sx={{ WebkitBackdropFilter: edgeFilter }}
            bg="transparent" pointerEvents="none" />
          <Box position="absolute" left={0} top={0} w="10px" h="100%" zIndex={0}
            backdropFilter={edgeFilter} sx={{ WebkitBackdropFilter: edgeFilter }}
            bg="transparent" pointerEvents="none" />
          <Box position="absolute" right={0} top={0} w="10px" h="100%" zIndex={0}
            backdropFilter={edgeFilter} sx={{ WebkitBackdropFilter: edgeFilter }}
            bg="transparent" pointerEvents="none" />
        </>
      )}

      {forceGlass && (
        <Box
          style={borderGlowStyle}
          opacity={1}
          transition="opacity 0.45s cubic-bezier(0.4, 0, 0.2, 1)"
        />
      )}
      {children}
    </Box>
  );
}
