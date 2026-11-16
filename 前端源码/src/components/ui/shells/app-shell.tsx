import { Box, Flex, Text, useColorMode } from "@chakra-ui/react";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type { ReactNode } from "react";
import { useEffect, useState } from "react";
import { Link, useLocation, useNavigate } from "react-router-dom";
import { useThemeColor } from "@/contexts/theme-color-context";
import { TitleBar } from "@/components/ui/title-bar";
import { ExitAskDialog } from "@/components/ui/exit-ask-dialog";
import { WallpaperLayer, BG_BLUR_KEY } from "@/components/ui/wallpaper-layer";

/**
 * 板块外壳：左侧分组导航 + 右侧内容区。
 *
 * 借鉴主程序的 console-shell 骨架，但针对本项目重做：
 * - 导航是**实心半透明面板 + 1px 硬边框**，不是模糊玻璃 ——
 *   模糊会让边界发虚、描边出现锯齿，文字也糊。
 * - 内容区是**固定高度滚动容器**（h=100vh + overflowY=auto），
 *   而不是全屏 fixed 叠层 —— 后者会让卡片边缘被裁、滚动条压住内容。
 * - 卡片用实底 + 1px 边框，不叠 backdrop-filter。
 */

export interface NavItem {
  path: string;
  label: string;
  enLabel: string;
  icon: React.ComponentType<{ size?: number; strokeWidth?: number }>;
}

export const NAV_ITEMS: NavItem[] = [
  { path: "/", label: "下载", enLabel: "DOWNLOAD", icon: DownloadIcon },
  { path: "/settings", label: "设置", enLabel: "SETTINGS", icon: SettingsIcon },
  { path: "/about", label: "关于", enLabel: "ABOUT", icon: InfoIcon },
];

/** 顶栏下方固定条的通用外观 */
export function useSurface() {
  const { colorMode } = useColorMode();
  const { config } = useThemeColor();
  const dark = colorMode === "dark";
  return {
    dark,
    accent: config.primaryColor,
    // 面板：深色下压得更实，避免壁纸透过来把字吃掉
    panel: dark ? "rgba(18,20,26,0.94)" : "rgba(250,251,253,0.96)",
    border: dark ? "rgba(255,255,255,0.13)" : "rgba(15,23,42,0.11)",
    text: dark ? "rgba(255,255,255,0.88)" : "rgba(15,23,42,0.88)",
    muted: dark ? "rgba(255,255,255,0.52)" : "rgba(15,23,42,0.55)",
  };
}

/** 内容滚动容器：固定视口高度 + 自绘细滚动条 */
export function ContentFrame({
  children,
  paddingTop = "72px",
  paddingBottom = "40px",
  paddingLeft = "252px",
  paddingRight = "40px",
  maxWidth,
}: {
  children: ReactNode;
  paddingTop?: string;
  paddingBottom?: string;
  paddingLeft?: string;
  paddingRight?: string;
  maxWidth?: string;
}) {
  const { config } = useThemeColor();
  return (
    <Box
      id="app-main-scroll"
      className="lunathbox-page"
      tabIndex={-1}
      outline="none"
      position="relative"
      zIndex={1}
      pt={paddingTop}
      pb={paddingBottom}
      pl={paddingLeft}
      pr={paddingRight}
      overflowY="auto"
      overflowX="hidden"
      h="100vh"
      sx={{
        scrollbarGutter: "stable",
        "&::-webkit-scrollbar": { width: "8px", height: "8px" },
        "&::-webkit-scrollbar-track": { background: "transparent" },
        "&::-webkit-scrollbar-thumb": {
          background: darken(config.primaryColor),
          borderRadius: "4px",
          minHeight: "40px",
        },
      }}
    >
      <Box position="relative" minHeight="100%" maxWidth={maxWidth} mx="auto">
        {children}
      </Box>
    </Box>
  );
}

/** 主题色压暗一档，用作滚动条等次要元素 */
function darken(hex: string): string {
  const m = /^#?([0-9a-f]{6})$/i.exec(hex);
  if (!m) return hex;
  const n = parseInt(m[1], 16);
  const r = Math.floor(((n >> 16) & 255) * 0.75);
  const g = Math.floor(((n >> 8) & 255) * 0.75);
  const b = Math.floor((n & 255) * 0.75);
  return `rgb(${r},${g},${b})`;
}

/**
 * 板块外壳：左侧导航 + 右侧内容。
 */
export function AppShell({ children }: { children: ReactNode }) {
  const location = useLocation();
  const navigate = useNavigate();
  const s = useSurface();

  // 壁纸模糊值：从 settings.json 读（键 accel_bg_blur），设置页改动通过事件同步
  const [wallpaperBlur, setWallpaperBlur] = useState(0);
  useEffect(() => {
    let cancelled = false;
    (async () => {
      try {
        const { store } = await import("@/lib/store");
        const v = await store.get<number>(BG_BLUR_KEY);
        if (!cancelled && typeof v === "number" && v >= 0) setWallpaperBlur(v);
      } catch {
        // store 不可用时用默认值 0（不模糊）
      }
    })();
    return () => {
      cancelled = true;
    };
  }, []);

  /**
   * 托盘菜单导航：后端发 "ldt:navigate"，payload 是字符串路径（如 "/settings"）。
   * 卸载时 unlisten，避免热更新/卸载后事件打到已销毁的组件上。
   */
  useEffect(() => {
    let unlisten: UnlistenFn | null = null;
    let cancelled = false;

    listen<string>("ldt:navigate", (event) => {
      const path = typeof event.payload === "string" ? event.payload.trim() : "";
      if (path) navigate(path);
    })
      .then((fn) => {
        if (cancelled) {
          fn();
          return;
        }
        unlisten = fn;
      })
      .catch((error) => console.error("监听 ldt:navigate 失败:", error));

    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, [navigate]);

  return (
    <>
      {/* 退出询问弹窗：后端在「每次询问」模式下点关闭按钮时发 ldt:ask-exit */}
      <ExitAskDialog />

      {/* 壁纸层：zIndex 0，内容区在其上 */}
      <WallpaperLayer blur={wallpaperBlur} />

      {/* 自绘标题栏：拖动区 + 最小化 / 最大化 / 关闭（fixed zIndex 1000，必须在内容之后）*/}
      <TitleBar onOpenSettings={() => navigate("/settings")} />

      {/* 左侧导航：实心面板 + 硬边框 */}
      <Flex
        position="fixed"
        top="0"
        left="0"
        bottom="0"
        w="220px"
        direction="column"
        px={4}
        pt="60px"
        pb={6}
        overflowY="auto"
        bg={s.panel}
        borderRight="1px solid"
        borderColor={s.border}
        zIndex={997}
        className="lunath-console-nav"
        sx={{ scrollbarWidth: "none", "&::-webkit-scrollbar": { width: 0 } }}
      >
        <Text fontSize="10px" letterSpacing="0.18em" color={s.accent} mb={2} fontWeight="600">
          LUNATH//DOWNLOAD
        </Text>
        <Box h="1px" bg={s.border} mb={5} />

        {NAV_ITEMS.map((item) => {
          const isActive = item.path === location.pathname;
          const Icon = item.icon;
          return (
            <Link key={item.path} to={item.path} aria-label={item.label}>
              <Flex
                as="span"
                align="center"
                gap={3}
                px={3}
                py="9px"
                mb={1}
                borderRadius="8px"
                border="1px solid"
                borderColor={isActive ? s.accent : "transparent"}
                bg={isActive ? "rgba(59,111,245,0.10)" : "transparent"}
                color={isActive ? s.accent : s.text}
                className="ldt-nav-item"
                _hover={{ bg: isActive ? "rgba(59,111,245,0.14)" : s.dark ? "rgba(255,255,255,0.05)" : "rgba(15,23,42,0.045)" }}
              >
                <Icon size={17} strokeWidth={1.8} />
                <Box>
                  <Text fontSize="13px" fontWeight={isActive ? 600 : 400} lineHeight="1.2">
                    {item.label}
                  </Text>
                  <Text fontSize="9.5px" letterSpacing="0.1em" color={s.muted} lineHeight="1.3">
                    {item.enLabel}
                  </Text>
                </Box>
              </Flex>
            </Link>
          );
        })}
      </Flex>

      <ContentFrame>{children}</ContentFrame>
    </>
  );
}

/* ── 线性图标，统一 1.8 线宽 ── */
function DownloadIcon({ size = 20, strokeWidth = 1.8 }: { size?: number; strokeWidth?: number }) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth={strokeWidth} strokeLinecap="round" strokeLinejoin="round">
      <path d="M12 3v12" />
      <path d="M7.5 10.5L12 15l4.5-4.5" />
      <path d="M4 19h16" />
    </svg>
  );
}

function SettingsIcon({ size = 20, strokeWidth = 1.8 }: { size?: number; strokeWidth?: number }) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth={strokeWidth} strokeLinecap="round" strokeLinejoin="round">
      <circle cx="12" cy="12" r="3" />
      <path d="M19.4 15a1.65 1.65 0 00.33 1.82l.06.06a2 2 0 11-2.83 2.83l-.06-.06a1.65 1.65 0 00-1.82-.33 1.65 1.65 0 00-1 1.51V21a2 2 0 11-4 0v-.09A1.65 1.65 0 008 19.4a1.65 1.65 0 00-1.82.33l-.06.06a2 2 0 11-2.83-2.83l.06-.06A1.65 1.65 0 003.68 15a1.65 1.65 0 00-1.51-1H2a2 2 0 110-4h.09A1.65 1.65 0 003.6 9a1.65 1.65 0 00-.33-1.82l-.06-.06a2 2 0 112.83-2.83l.06.06A1.65 1.65 0 008 4.6a1.65 1.65 0 001-1.51V3a2 2 0 114 0v.09a1.65 1.65 0 001 1.51 1.65 1.65 0 001.82-.33l.06-.06a2 2 0 112.83 2.83l-.06.06A1.65 1.65 0 0019.4 8.6a1.65 1.65 0 001.51 1H21a2 2 0 110 4h-.09a1.65 1.65 0 00-1.51 1z" />
    </svg>
  );
}

function InfoIcon({ size = 20, strokeWidth = 1.8 }: { size?: number; strokeWidth?: number }) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth={strokeWidth} strokeLinecap="round" strokeLinejoin="round">
      <circle cx="12" cy="12" r="9" />
      <path d="M12 16v-5M12 8h.01" />
    </svg>
  );
}
