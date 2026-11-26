"use client";

import { Box, BoxProps, useColorModeValue } from "@chakra-ui/react";
import { useMemo } from "react";

interface PanelProps extends BoxProps {
  children: React.ReactNode;
  className?: string;
}

/**
 * 面板（卡片）。
 *
 * **刻意不做毛玻璃**：backdrop-filter 会让卡片边缘发虚、
 * 描边出现锯齿，深色主题下尤其明显（半透明 + 模糊 = 边界糊成一片）。
 * 这里用「实底 + 1px 硬边框 + 极轻投影」，边界清晰，文字对比度可控。
 */
export function Panel({ children, className, ...props }: PanelProps) {
  const bg = useColorModeValue("rgba(255,255,255,0.97)", "rgba(26,28,34,0.97)");
  const border = useColorModeValue("rgba(15,23,42,0.13)", "rgba(255,255,255,0.13)");
  const shadow = useColorModeValue(
    "0 1px 2px rgba(15,23,42,0.06), 0 2px 8px rgba(15,23,42,0.05)",
    "0 1px 2px rgba(0,0,0,0.35), 0 2px 10px rgba(0,0,0,0.28)"
  );

  const styles = useMemo(
    () => ({
      bg,
      border: "1px solid",
      borderColor: border,
      borderRadius: "12px",
      boxShadow: shadow,
      position: "relative" as const,
      overflow: "hidden" as const,
    }),
    [bg, border, shadow]
  );

  return (
    // ldt-card：悬停提亮 + 上抬；ldt-enter：入场淡入上浮（只播一次）
    <Box className={className ? `ldt-card ldt-enter ${className}` : "ldt-card ldt-enter"} {...styles} {...props}>
      {children}
    </Box>
  );
}
