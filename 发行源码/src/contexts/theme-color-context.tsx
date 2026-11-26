"use client";

import { createContext, useContext, useState, ReactNode, useEffect, useCallback, useMemo, useRef } from "react";
import { useToast } from "@chakra-ui/react";
import { useTranslation } from "react-i18next";
import { loadSetting, saveSettings } from "@/lib/settings-persist";
import { hexToRgba, getContrastColor, isValidHexColor, normalizeHexColor } from "@/lib/color-utils";
import { explainErrorText } from "@/lib/error-explain";

export interface ThemeColorConfig {
  primaryColor: string;
  hoverOpacity: number;
  activeOpacity: number;
  borderOpacity: number;
}

export const DEFAULT_THEME_COLOR_CONFIG: ThemeColorConfig = {
  // 品牌蓝（与安装器深空蓝黑 UI 一致；原版默认薄荷绿 #3B82F6）
  primaryColor: "#3B82F6",
  hoverOpacity: 0.2,
  activeOpacity: 0.3,
  borderOpacity: 0.4,
};

// localStorage 键名（与 store 保持一致，用于启动时同步快速读取，避免闪默认色）
const LS_PRIMARY_COLOR = "theme-primary-color";
const LS_HOVER_OPACITY = "theme-hover-opacity";
const LS_ACTIVE_OPACITY = "theme-active-opacity";
const LS_BORDER_OPACITY = "theme-border-opacity";

/** 从 localStorage 同步读取主题色，启动首帧即可拿到自定义值 */
function loadConfigFromLocalStorage(): ThemeColorConfig {
  const cfg: ThemeColorConfig = { ...DEFAULT_THEME_COLOR_CONFIG };
  try {
    const primaryColor = localStorage.getItem(LS_PRIMARY_COLOR);
    if (primaryColor && isValidHexColor(primaryColor)) {
      cfg.primaryColor = normalizeHexColor(primaryColor);
    }
    const applyOpacity = (key: string, target: () => number, set: (v: number) => void) => {
      const raw = localStorage.getItem(key);
      if (raw !== null) {
        const n = Number(raw);
        if (!Number.isNaN(n)) set(Math.max(0, Math.min(1, n)));
      }
    };
    applyOpacity(LS_HOVER_OPACITY, () => cfg.hoverOpacity, (v) => (cfg.hoverOpacity = v));
    applyOpacity(LS_ACTIVE_OPACITY, () => cfg.activeOpacity, (v) => (cfg.activeOpacity = v));
    applyOpacity(LS_BORDER_OPACITY, () => cfg.borderOpacity, (v) => (cfg.borderOpacity = v));
  } catch {
    // localStorage 不可用时忽略，使用默认值
  }
  return cfg;
}

interface ThemeColorContextType {
  config: ThemeColorConfig;
  setPrimaryColor: (color: string) => void;
  setHoverOpacity: (opacity: number) => void;
  setActiveOpacity: (opacity: number) => void;
  setBorderOpacity: (opacity: number) => void;
  resetToDefault: () => void;
  getHoverColor: (isDark?: boolean) => string;
  getActiveColor: () => string;
  getBorderColor: () => string;
  getContrastTextColor: () => string;
}

const ThemeColorContext = createContext<ThemeColorContextType>({
  config: DEFAULT_THEME_COLOR_CONFIG,
  setPrimaryColor: () => {},
  setHoverOpacity: () => {},
  setActiveOpacity: () => {},
  setBorderOpacity: () => {},
  resetToDefault: () => {},
  getHoverColor: () => "rgba(152,221,208,0.2)",
  getActiveColor: () => "#3B82F6",
  getBorderColor: () => "rgba(152,221,208,0.4)",
  getContrastTextColor: () => "#1a1a1a",
});

export function useThemeColor() {
  return useContext(ThemeColorContext);
}

export function ThemeColorProvider({ children }: { children: ReactNode }) {
  const [config, setConfig] = useState<ThemeColorConfig>(loadConfigFromLocalStorage);
  const { t } = useTranslation();
  const toast = useToast();
  const configRef = useRef(config);
  const persistedConfigRef = useRef(config);
  const userChangedRef = useRef(false);
  const saveRequestRef = useRef(0);

  useEffect(() => {
    let cancelled = false;
    async function loadSettings() {
      try {
        const [primaryColor, hoverOpacity, activeOpacity, borderOpacity] = await Promise.all([
          loadSetting<string>("theme-primary-color"),
          loadSetting<number>("theme-hover-opacity"),
          loadSetting<number>("theme-active-opacity"),
          loadSetting<number>("theme-border-opacity"),
        ]);
        if (cancelled || userChangedRef.current) return;
        const next = { ...configRef.current };
        if (primaryColor && isValidHexColor(primaryColor)) {
          next.primaryColor = normalizeHexColor(primaryColor);
        }
        if (typeof hoverOpacity === "number" && Number.isFinite(hoverOpacity)) {
          next.hoverOpacity = Math.max(0, Math.min(1, hoverOpacity));
        }
        if (typeof activeOpacity === "number" && Number.isFinite(activeOpacity)) {
          next.activeOpacity = Math.max(0, Math.min(1, activeOpacity));
        }
        if (typeof borderOpacity === "number" && Number.isFinite(borderOpacity)) {
          next.borderOpacity = Math.max(0, Math.min(1, borderOpacity));
        }
        configRef.current = next;
        persistedConfigRef.current = next;
        setConfig(next);
        try {
          localStorage.setItem(LS_PRIMARY_COLOR, next.primaryColor);
          localStorage.setItem(LS_HOVER_OPACITY, String(next.hoverOpacity));
          localStorage.setItem(LS_ACTIVE_OPACITY, String(next.activeOpacity));
          localStorage.setItem(LS_BORDER_OPACITY, String(next.borderOpacity));
        } catch {}
      } catch (error) {
        if (!cancelled) console.error("Failed to load theme color settings:", error);
      }
    }
    void loadSettings();
    return () => {
      cancelled = true;
    };
  }, []);

  const updateConfig = useCallback((patch: Partial<ThemeColorConfig>) => {
    const next = { ...configRef.current, ...patch };
    configRef.current = next;
    userChangedRef.current = true;
    setConfig(next);
    const request = ++saveRequestRef.current;
    void saveSettings({
      "theme-primary-color": next.primaryColor,
      "theme-hover-opacity": next.hoverOpacity,
      "theme-active-opacity": next.activeOpacity,
      "theme-border-opacity": next.borderOpacity,
    })
      .then(() => {
        persistedConfigRef.current = next;
        if (request !== saveRequestRef.current) return;
        try {
          localStorage.setItem(LS_PRIMARY_COLOR, next.primaryColor);
          localStorage.setItem(LS_HOVER_OPACITY, String(next.hoverOpacity));
          localStorage.setItem(LS_ACTIVE_OPACITY, String(next.activeOpacity));
          localStorage.setItem(LS_BORDER_OPACITY, String(next.borderOpacity));
        } catch {}
      })
      .catch((error) => {
        if (request !== saveRequestRef.current) return;
        const restored = persistedConfigRef.current;
        configRef.current = restored;
        setConfig(restored);
        toast({
          id: "ldt-theme-color",
          title: t("settings.themeColorSaveFailed", { defaultValue: "保存主题颜色失败" }),
          description: explainErrorText(error),
          status: "error",
          duration: 4000,
          isClosable: true,
        });
      });
  }, [t, toast]);

  useEffect(() => {
    const root = document.documentElement;
    root.style.setProperty("--theme-primary", config.primaryColor);
    root.style.setProperty(
      "--theme-primary-hover",
      hexToRgba(config.primaryColor, Math.min(1, config.hoverOpacity + 0.15))
    );
  }, [config]);

  const setPrimaryColor = useCallback((color: string) => {
    if (isValidHexColor(color)) updateConfig({ primaryColor: normalizeHexColor(color) });
  }, [updateConfig]);

  const setHoverOpacity = useCallback((opacity: number) => {
    if (Number.isFinite(opacity)) updateConfig({ hoverOpacity: Math.max(0, Math.min(1, opacity)) });
  }, [updateConfig]);

  const setActiveOpacity = useCallback((opacity: number) => {
    if (Number.isFinite(opacity)) updateConfig({ activeOpacity: Math.max(0, Math.min(1, opacity)) });
  }, [updateConfig]);

  const setBorderOpacity = useCallback((opacity: number) => {
    if (Number.isFinite(opacity)) updateConfig({ borderOpacity: Math.max(0, Math.min(1, opacity)) });
  }, [updateConfig]);

  const resetToDefault = useCallback(() => {
    updateConfig(DEFAULT_THEME_COLOR_CONFIG);
  }, [updateConfig]);

  const getHoverColor = useCallback((isDark: boolean = true) => {
    const opacity = isDark ? config.hoverOpacity + 0.1 : config.hoverOpacity;
    return hexToRgba(config.primaryColor, opacity);
  }, [config.hoverOpacity, config.primaryColor]);

  const getActiveColor = useCallback(() => {
    return config.primaryColor;
  }, [config.primaryColor]);

  const getBorderColor = useCallback(() => {
    return hexToRgba(config.primaryColor, config.borderOpacity);
  }, [config.primaryColor, config.borderOpacity]);

  const getContrastTextColor = useCallback(() => {
    return getContrastColor(config.primaryColor);
  }, [config.primaryColor]);

  // useMemo 稳定 context value，避免每次渲染创建新对象导致所有消费者重渲染
  const value = useMemo(() => ({
    config,
    setPrimaryColor,
    setHoverOpacity,
    setActiveOpacity,
    setBorderOpacity,
    resetToDefault,
    getHoverColor,
    getActiveColor,
    getBorderColor,
    getContrastTextColor,
  }), [config, setPrimaryColor, setHoverOpacity, setActiveOpacity, setBorderOpacity, resetToDefault, getHoverColor, getActiveColor, getBorderColor, getContrastTextColor]);

  return (
    <ThemeColorContext.Provider value={value}>
      {children}
    </ThemeColorContext.Provider>
  );
}
