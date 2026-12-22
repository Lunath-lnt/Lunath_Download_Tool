import { Box, useColorMode } from "@chakra-ui/react";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type { CSSProperties, ReactNode } from "react";
import { memo, useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { Link, useLocation, useNavigate } from "react-router-dom";
import { useThemeColor } from "@/contexts/theme-color-context";
import { TitleBar } from "@/components/ui/title-bar";
import { ExitAskDialog } from "@/components/ui/exit-ask-dialog";
import { WallpaperLayer, BG_BLUR_KEY } from "@/components/ui/wallpaper-layer";
import { useFullModeStatus } from "@/lib/full-mode";
import { Bot, ListOrdered, Magnet } from "lucide-react";
import DownloadPage from "@/pages/DownloadPage";
import SettingsPage from "@/pages/SettingsPage";
import AboutPage from "@/pages/AboutPage";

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

const FULL_MODE_SHORTCUTS = [
  { to: "/#fullmode-queue", label: "队列调度", enLabel: "QUEUE", icon: ListOrdered },
  { to: "/settings#fullmode-mcp", label: "MCP 终端", enLabel: "AI AGENT", icon: Bot },
  { to: "/#fullmode-torrent", label: "磁链引擎", enLabel: "BIT TORRENT", icon: Magnet },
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
  paddingBottom = "48px",
  paddingLeft = "270px",
  paddingRight = "32px",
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
      className="lunathbox-page ldt-main-canvas"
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

const PAGE_PATHS = ["/", "/settings", "/about"] as const;
type PagePath = (typeof PAGE_PATHS)[number];

// 保活页面全部无 props：memo 后切页只让 AppShell（导航高亮/显隐切换）重渲染，
// 三页内部几千个节点不再跟着 location 变化白跑一遍 vdom diff（实测长帧主因）。
const DownloadPageKept = memo(DownloadPage);
const SettingsPageKept = memo(SettingsPage);
const AboutPageKept = memo(AboutPage);

function normalizePagePath(pathname: string): PagePath {
  return pathname === "/settings" || pathname === "/about" ? pathname : "/";
}

/**
 * 板块外壳：左侧导航 + 右侧内容。
 *
 * 三个页面常驻挂载（首次访问后保活），切换时只切换显隐：
 * - 外壳（壁纸、标题栏、导航）不再随路由卸载重挂；
 * - 页面内部的滚动位置、子标签、已加载数据原样保留，快速切换不重跑挂载副作用；
 * - 首次访问前不挂载未用页面，不拖慢冷启动。
 */
export function AppShell() {
  const location = useLocation();
  const navigate = useNavigate();
  const s = useSurface();
  const fullMode = useFullModeStatus();
  const activePath = normalizePagePath(location.pathname);

  // 记录已挂载过的页面（首次访问时在渲染期补齐，避免切页先闪一帧空白）
  const [mountedPages, setMountedPages] = useState<Record<string, boolean>>({
    "/": true,
  });
  if (!mountedPages[activePath]) {
    setMountedPages((prev) => ({ ...prev, [activePath]: true }));
  }

  // 每页独立的滚动位置：切走时保留，切回时恢复。
  const activePathRef = useRef<PagePath>(activePath);
  const prevPathRef = useRef<PagePath>(activePath);
  const scrollPosRef = useRef<Record<string, number>>({});
  const pageRefs = useRef<Record<string, HTMLDivElement | null>>({});
  // 页面堆叠容器高度：始终跟随当前激活页的自然高度，隐藏页虽仍参与布局但不撑高滚动区。
  const [stackHeight, setStackHeight] = useState<number | undefined>(undefined);

  const syncStackHeight = useCallback(() => {
    const el = pageRefs.current[activePathRef.current];
    const h = el?.offsetHeight ?? 0;
    if (h > 0) {
      setStackHeight((prev) => (prev === h ? prev : h));
    }
  }, []);

  // 路由切换恢复滚动位置 + 同步堆叠高度；全量模式快捷入口带 hash 时精确定位模块。
  useLayoutEffect(() => {
    activePathRef.current = activePath;
    const frame = document.getElementById("app-main-scroll");
    const prevPath = prevPathRef.current;
    prevPathRef.current = activePath;
    syncStackHeight();
    if (!frame) return;
    const hash = decodeURIComponent(location.hash.replace(/^#/, ""));
    if (!hash) {
      // 同一页内 hash 变化（如 /#fullmode-queue）不重置滚动；真正换页才恢复目标页位置。
      if (prevPath !== activePath) {
        frame.scrollTop = scrollPosRef.current[activePath] ?? 0;
      } else if (location.hash === "") {
        frame.scrollTop = 0;
      }
      return;
    }
    let cancelled = false;
    let retries = 0;
    let timer = 0;
    const scrollToTarget = () => {
      if (cancelled) return;
      const scope = pageRefs.current[activePath] ?? frame;
      let target: HTMLElement | null = null;
      try {
        target = scope.querySelector<HTMLElement>(`#${CSS.escape(hash)}`);
      } catch {
        target = null;
      }
      if (!target) {
        if (retries < 10) {
          retries += 1;
          timer = window.setTimeout(scrollToTarget, 40);
        }
        return;
      }
      const frameRect = frame.getBoundingClientRect();
      const targetRect = target.getBoundingClientRect();
      frame.scrollTo({
        top: Math.max(0, frame.scrollTop + targetRect.top - frameRect.top - 18),
        behavior: "auto",
      });
    };
    const raf = requestAnimationFrame(scrollToTarget);
    return () => {
      cancelled = true;
      cancelAnimationFrame(raf);
      window.clearTimeout(timer);
    };
  }, [activePath, location.hash, syncStackHeight]);

  // 激活页内容高度变化（下载卡片出现/消失、设置项展开等）时同步堆叠高度。
  // 隐藏页始终保持布局（visibility 隐藏而非 display:none），切页只触发绘制，
  // 不再重新排版整页。
  useEffect(() => {
    if (typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(() => {
      syncStackHeight();
    });
    for (const el of Object.values(pageRefs.current)) {
      if (el) ro.observe(el);
    }
    return () => ro.disconnect();
  }, [mountedPages, syncStackHeight]);

  // 持续记录当前页滚动位置（按页隔离，恢复时不会串页）。
  useEffect(() => {
    const frame = document.getElementById("app-main-scroll");
    if (!frame) return;
    const onScroll = () => {
      scrollPosRef.current[activePathRef.current] = frame.scrollTop;
    };
    frame.addEventListener("scroll", onScroll, { passive: true });
    return () => frame.removeEventListener("scroll", onScroll);
  }, []);

  // 启动稳定后在浏览器空闲时段预挂载其余页面（不可见）：
  // 首次切到设置/关于页时不再临时承担整页挂载与首次样式计算，消除首切长帧。
  useEffect(() => {
    const warm = () =>
      setMountedPages((prev) =>
        prev["/settings"] && prev["/about"] ? prev : { ...prev, "/settings": true, "/about": true }
      );
    const w = window as Window & {
      requestIdleCallback?: (cb: () => void, opts?: { timeout: number }) => number;
      cancelIdleCallback?: (id: number) => void;
    };
    if (typeof w.requestIdleCallback === "function") {
      const idleId = w.requestIdleCallback(warm, { timeout: 2500 });
      return () => {
        if (typeof w.cancelIdleCallback === "function") w.cancelIdleCallback(idleId);
      };
    }
    const timer = window.setTimeout(warm, 1200);
    return () => window.clearTimeout(timer);
  }, []);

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
    <Box
      className="ldt-v14-shell"
      data-fullmode={fullMode ? "true" : "false"}
      style={{ "--ldt-accent": s.accent } as CSSProperties}
    >
      {/* 退出询问弹窗：后端在「每次询问」模式下点关闭按钮时发 ldt:ask-exit */}
      <ExitAskDialog />

      {/* 壁纸层：zIndex 0，内容区在其上 */}
      <WallpaperLayer blur={wallpaperBlur} />

      {/* 自绘标题栏：拖动区 + 最小化 / 最大化 / 关闭（fixed zIndex 1000，必须在内容之后）*/}
      <TitleBar onOpenSettings={() => navigate("/settings")} />

      <aside className="ldt-command-rail">
        <div className="ldt-rail-brand">
          <span className="ldt-brand-mark">
            <img src="/icon.png" alt="" />
          </span>
          <span className="ldt-brand-copy">
            <strong>LUNATH</strong>
            <span>DOWNLOAD</span>
          </span>
          <span className="ldt-build-chip">1.4</span>
        </div>

        <div className="ldt-rail-label">CONTROL DECK</div>
        <nav className="ldt-rail-nav" aria-label="主导航">
          {NAV_ITEMS.map((item, index) => {
            const isActive = item.path === location.pathname;
            const Icon = item.icon;
            return (
              <Link
                key={item.path}
                to={item.path}
                aria-label={item.label}
                className={`ldt-rail-link${isActive ? " is-active" : ""}`}
              >
                <span className="ldt-rail-index">0{index + 1}</span>
                <span className="ldt-rail-icon">
                  <Icon size={18} strokeWidth={1.9} />
                </span>
                <span className="ldt-rail-text">
                  <strong>{item.label}</strong>
                  <small>{item.enLabel}</small>
                </span>
                <span className="ldt-rail-signal" />
              </Link>
            );
          })}
        </nav>

        {fullMode && (
          <div className="ldt-rail-expansion">
            <div className="ldt-rail-expansion-head">
              <span>FULL MATRIX</span>
              <small>03 MODULES</small>
            </div>
            <div className="ldt-rail-expansion-list">
              {FULL_MODE_SHORTCUTS.map((item) => {
                const Icon = item.icon;
                const href = new URL(item.to, "http://tauri.localhost");
                const active =
                  location.pathname === href.pathname &&
                  location.hash === href.hash;
                return (
                  <Link
                    key={item.to}
                    to={item.to}
                    className={`ldt-rail-sub-link${active ? " is-active" : ""}`}
                  >
                    <span className="ldt-rail-sub-icon"><Icon size={13} strokeWidth={1.9} /></span>
                    <span className="ldt-rail-sub-copy">
                      <strong>{item.label}</strong>
                      <small>{item.enLabel}</small>
                    </span>
                  </Link>
                );
              })}
            </div>
          </div>
        )}

        <div className="ldt-rail-spacer" />
        <div className="ldt-engine-card">
          <div className="ldt-engine-kicker">ENGINE PROFILE</div>
          <div className="ldt-engine-mode">
            <span className="ldt-engine-dot" />
            {fullMode ? "FULL STACK" : "CORE STACK"}
          </div>
          <div className="ldt-engine-meta">
            {fullMode ? "MCP · BT · QUEUE" : "RANGE · RESUME · SITE LEARN"}
          </div>
        </div>
        <div className="ldt-rail-foot">
          <span>v1.4.0</span>
          <span>RUST / TAURI</span>
        </div>
      </aside>

      <ContentFrame>
        {/* 三页叠放在同一网格单元：隐藏页用 visibility 隐藏但保留布局缓存，
            切页只改可见性 + 容器高度，不触发整页重排。 */}
        <div
          className="ldt-page-stack"
          style={stackHeight !== undefined ? { height: `${stackHeight}px` } : undefined}
        >
          <div
            ref={(el) => {
              pageRefs.current["/"] = el;
            }}
            data-page="/"
            className={`ldt-page-slot${activePath === "/" ? " is-active" : ""}`}
            aria-hidden={activePath !== "/"}
          >
            <DownloadPageKept />
          </div>
          {mountedPages["/settings"] && (
            <div
              ref={(el) => {
                pageRefs.current["/settings"] = el;
              }}
              data-page="/settings"
              className={`ldt-page-slot${activePath === "/settings" ? " is-active" : ""}`}
              aria-hidden={activePath !== "/settings"}
            >
              <SettingsPageKept />
            </div>
          )}
          {mountedPages["/about"] && (
            <div
              ref={(el) => {
                pageRefs.current["/about"] = el;
              }}
              data-page="/about"
              className={`ldt-page-slot${activePath === "/about" ? " is-active" : ""}`}
              aria-hidden={activePath !== "/about"}
            >
              <AboutPageKept />
            </div>
          )}
        </div>
      </ContentFrame>
    </Box>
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
