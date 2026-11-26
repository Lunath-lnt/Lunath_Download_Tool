"use client";

import { Box, useColorMode } from "@chakra-ui/react";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";

/**
 * 壁纸层。
 *
 * 随包内置四张预设壁纸，用户可在设置里换。
 * 用 <img> 而不是 CSS background-image：CSS value 有约 2MB 上限，
 * 大图 data URL 会被截断导致只剩黑色；同时 <img> 能拿到 onError，断图可回落。
 */

/** 随包内置壁纸（首启动离线也不黑屏） */
export const OFFLINE_BACKGROUND = "/backgrounds/preset1.webp";

/** 可选壁纸列表 */
export const PRESET_BACKGROUNDS: { id: number; name: string; path: string }[] = [
  { id: 1, name: "预设1", path: "/backgrounds/preset1.webp" },
  { id: 2, name: "预设2", path: "/backgrounds/preset2.webp" },
  { id: 3, name: "预设3", path: "/backgrounds/preset3.webp" },
  { id: 4, name: "预设4", path: "/backgrounds/preset4.webp" },
];

/** settings.json 里的壁纸设置键 */
export const BG_INDEX_KEY = "accel_bg_index";
export const BG_BLUR_KEY = "accel_bg_blur";

interface WallpaperLayerProps {
  /** 跟随用户的背景模糊设置 */
  blur: number;
  /** 叠加在壁纸上的可读性遮罩强度：0=不压暗，1=完全压暗 */
  dim?: number;
}

export function WallpaperLayer({ blur: blurProp, dim = 1 }: WallpaperLayerProps) {
  const [blur, setBlur] = useState(blurProp);
  useEffect(() => setBlur(blurProp), [blurProp]);
  const { colorMode } = useColorMode();
  const [index, setIndex] = useState(0);
  const [broken, setBroken] = useState<Record<string, boolean>>({});
  const readyRef = useRef(false);

  // 恢复上次选的壁纸
  useEffect(() => {
    (async () => {
      try {
        const { store } = await import("@/lib/store");
        const saved = await store.get<number>(BG_INDEX_KEY);
        if (typeof saved === "number" && saved >= 0 && saved < PRESET_BACKGROUNDS.length) {
          setIndex(saved);
        }
      } catch {
        // store 不可用时用默认壁纸
      }
    })();
  }, []);

  // 壁纸取不到就顺延到下一张，全挂了用内置兜底
  const usable = useMemo(
    () => PRESET_BACKGROUNDS.filter((p) => !broken[p.path]),
    [broken]
  );
  const src = usable.length > 0 ? usable[index % usable.length].path : OFFLINE_BACKGROUND;

  useEffect(() => {
    if (index > 0 && index >= usable.length) setIndex(0);
  }, [index, usable.length]);

  // 设置面板换壁纸/改模糊时派发事件，这里直接响应（不用等 store 往返）
  useEffect(() => {
    const onWallpaper = (e: Event) => {
      const i = (e as CustomEvent<number>).detail;
      if (typeof i === "number" && i >= 0 && i < PRESET_BACKGROUNDS.length) setIndex(i);
    };
    const onBlur = (e: Event) => {
      const v = (e as CustomEvent<number>).detail;
      if (typeof v === "number" && v >= 0) setBlur(v);
    };
    window.addEventListener("wallpaper-changed", onWallpaper);
    window.addEventListener("wallpaper-blur-changed", onBlur);
    return () => {
      window.removeEventListener("wallpaper-changed", onWallpaper);
      window.removeEventListener("wallpaper-blur-changed", onBlur);
    };
  }, []);

  const dark = colorMode === "dark";
  // 遮罩压得比壁纸本身重一些：卡片是半透明的，底下太亮会透得读不清字。
  // 浅色主题额外加一层去饱和，避免壁纸的彩色内容抢走文字注意力。
  //
  // 2026-11-15 实测后加深：原来的 0.62/0.78 压不住浅色壁纸，
  // 截图里人物图直接透到正文后面，文字对比度不够（用户说的"周围模糊不清"）。
  //
  // 2026-11-19 暗色模式"阴间"投诉：0.62/0.76 遮罩下浅色壁纸仍是发灰发亮的
  // 一片，与深色卡片拼在一起像补丁。暗色下把壁纸直接压成近黑纹理
  // （img 先 brightness/saturate 变暗，遮罩再抬到 0.80/0.92），
  // 整体观感回归统一深色调。
  const scrim = dark
    ? `linear-gradient(180deg, rgba(6,8,13,${0.8 * dim}) 0%, rgba(4,6,10,${0.92 * dim}) 100%)`
    : `linear-gradient(180deg, rgba(243,245,249,${0.86 * dim}) 0%, rgba(238,241,246,${0.93 * dim}) 100%)`;

  return (
    <Box
      position="fixed"
      inset={0}
      zIndex={0}
      overflow="hidden"
      pointerEvents="none"
      transform="translateZ(0)"
    >
      <Box key={src} position="absolute" inset={0}>
        <img
          loading="eager"
          src={src}
          alt=""
          decoding="async"
          ref={(node) => {
            if (node && node.complete && node.naturalWidth > 0) readyRef.current = true;
          }}
          onError={() => setBroken((prev) => ({ ...prev, [src]: true }))}
          style={{
            width: "100%",
            height: "100%",
            objectFit: "cover",
            display: "block",
            // 暗色：亮度、饱和一起压，让壁纸退成暗纹理而不是发亮的照片
            filter: `${blur > 0 ? `blur(${blur}px) ` : ""}${dark ? "brightness(0.55) saturate(0.7)" : "saturate(0.82)"}`,
            // 模糊会把边缘吃进去一圈，放大一点补回来
            transform: blur > 0 ? "scale(1.06)" : undefined,
            willChange: blur > 0 ? "filter" : undefined,
          }}
        />
      </Box>
      <Box position="absolute" inset={0} bg={scrim} />
    </Box>
  );
}

/** 供设置页调用：写入壁纸下标 */
export async function saveWallpaperIndex(index: number): Promise<void> {
  try {
    const { saveSetting } = await import("@/lib/settings-persist");
    await saveSetting(BG_INDEX_KEY, index);
  } catch (e) {
    console.error("保存壁纸设置失败:", e);
  }
}
