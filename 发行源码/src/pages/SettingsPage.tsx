"use client";

import {
  Box,
  Button,
  Flex,
  HStack,
  Input,
  Switch,
  Text,
  VStack,
  useColorModeValue,
  useToast,
  type UseToastOptions,
} from "@chakra-ui/react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { ExternalLink, Puzzle, RotateCcw, ShieldCheck } from "lucide-react";
import { openUrl } from "@tauri-apps/plugin-opener";
import { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Panel } from "@/components/ui/panel";
import { CustomSelect } from "@/components/special/custom-select";
import { loadSetting, saveSetting } from "@/lib/settings-persist";
import { useThemeMode } from "@/contexts/theme-mode-context";
import { useThemeColor } from "@/contexts/theme-color-context";
import { explainErrorText } from "@/lib/error-explain";
import {
  fromBps,
  loadSpeedLimit,
  saveSpeedLimit,
  toBps,
  type SpeedLimitUnit,
} from "@/lib/speed-limit";

/** 退出行为：close = 直接退出；tray = 最小化到托盘；ask = 每次询问 */
type ExitBehavior = "close" | "tray" | "ask";

/** 微软 Edge 加载项商店页（审核已通过，v1.3.0 起为唯一推荐安装方式）。 */
const EXTENSION_STORE_URL =
  "https://microsoftedge.microsoft.com/addons/detail/lunath_download_expand/cbmdmclfflfoljmgbplpgmlflhhppmon";

/**
 * 设置页。
 *
 * 分组：
 * 1. 启动（开机自启动 + 静默自启动）
 * 2. 下载（下载后不关闭窗口 + 全局限速）
 * 3. 退出与托盘（关闭程序 / 最小化到托盘 / 每次询问）
 * 4. 浏览器扩展（一键安装：定位扩展目录并复制路径）
 * 5. 语言与外观（界面语言 + 深色模式）
 */
export default function SettingsPage() {
  const { t } = useTranslation();
  // 设置页所有提示共用同一个 toast id：Chakra 默认会把同 id 的提示叠成
  // 一列（截图里「已保存退出方式」叠了七层）。这里先 update 再 create，
  // 同一个提示永远只有一条，新消息替换旧的。
  const rawToast = useToast();
  const toast = useCallback(
    (options: UseToastOptions) => {
      const { id: maybeId, ...rest } = options;
      const id = maybeId ?? "ldt-settings";
      if (rawToast.isActive(id)) {
        // update 的入参类型是 Omit<UseToastOptions, "id">，不能再塞 id。
        rawToast.update(id, rest);
      } else {
        rawToast({ ...rest, id });
      }
    },
    [rawToast],
  );
  const { themeMode, setThemeMode } = useThemeMode();

  const [autostart, setAutostart] = useState(false);
  const [silent, setSilent] = useState(false);
  const [keepOpen, setKeepOpen] = useState(true);
  // 站点学习：按域名记住连接数上限/正面起步规模；关闭后不学也不用（旧数据保留）
  const [siteLearning, setSiteLearning] = useState(true);
  const [lang, setLang] = useState<"zh" | "en">("zh");
  const [busy, setBusy] = useState(false);
  // 全局限速（NDM 式）：对所有并发任务生效。v1.3.0 起为「任意数值 + 单位」。
  const [, setSpeedLimit] = useState(0);
  const [limitValue, setLimitValue] = useState("0");
  const [limitUnit, setLimitUnit] = useState<SpeedLimitUnit>("MB");
  // 下载窗口暂停时的数据显示：realtime = 实时（暂停显示 --）；
  // last = 冻结暂停前一刻的速度与按该速度算出的剩余时间。
  const [popupDataMode, setPopupDataMode] = useState<"realtime" | "last">("realtime");
  // 「重置站点学习」已从下载页搬到这里：它是一次性维护动作，不该占主界面
  const [resetDone, setResetDone] = useState(false);
  // 扩展状态（安装/接管/连接分开）
  const [extStatus, setExtStatus] = useState<{
    bridge_running: boolean;
    port: number;
    ping_age_sec: number;
    extracted: boolean;
    installed: boolean;
    takeover: boolean;
    policy_installed: boolean;
    external_registered: boolean;
    ext_id: string;
    version: string;
    browser: string;
    dir: string;
    // v1.3.2：最近一次心跳自报的扩展版本（空 = 没心跳，或心跳来自不带版本号的旧版副本）
    ping_version: string;
    // 浏览器里最近一次与桥接交互的是旧版扩展副本
    legacy_ext: boolean;
  } | null>(null);
  // 关闭窗口时的行为
  const [exitBehavior, setExitBehavior] = useState<ExitBehavior>("close");
  // 退出行为复核：保存后立刻向程序核对「实际生效的是不是刚选的」，
  // 结果直接显示在按钮下方，不用真去关一次窗口才知道。
  const [exitVerify, setExitVerify] = useState<{ ok: boolean; detail: string } | null>(null);
  // 功能自检：设置落盘、退出行为、桥接、主窗口、下载目录、引擎、扩展逐项实测
  const [selfCheckRunning, setSelfCheckRunning] = useState(false);
  const [selfCheckItems, setSelfCheckItems] = useState<{ id: string; ok: boolean; detail: string }[] | null>(null);

  // 浏览器扩展：安装与启用拆成两个独立动作
  const [extInstalling, setExtInstalling] = useState(false);
  const [extVerifying, setExtVerifying] = useState(false);
  // 图文教程弹层（设置页按钮展开，不常驻）
  const [extResult, setExtResult] = useState<{
    ok: boolean;
    message: string;
    reused: boolean;
    crx_written: boolean;
    warnings: string[];
  } | null>(null);
  const [extVerify, setExtVerify] = useState<{
    ok: boolean;
    checks: { name: string; ok: boolean; detail: string }[];
  } | null>(null);
  // 错峰启动秒数（0 = 立即；开机自启时传给 --startup-delay）
  const [startupDelay, setStartupDelay] = useState(0);

  const textColor = useColorModeValue("gray.800", "#f2f4f8");
  const subTextColor = useColorModeValue("gray.500", "gray.400");
  const divider = useColorModeValue("gray.200", "rgba(255,255,255,0.10)");
  const fieldBg = useColorModeValue("white", "#15161a");
  const segmentedBg = useColorModeValue("gray.100", "whiteAlpha.100");
  const okColor = useColorModeValue("green.600", "green.300");
  const warnColor = useColorModeValue("orange.600", "orange.300");
  const errorColor = useColorModeValue("red.500", "red.300");
  const { getActiveColor } = useThemeColor();
  const themeColor = getActiveColor();
  // lucide 的 color 需要真实 CSS 颜色；Chakra 的 "gray.500" 不是合法颜色，
  // 传进去会导致图标不绘制、只留一块空白（用户截图里的错位就是这个）。
  const iconMuted = useColorModeValue("#718096", "#a0aec0");
  const touchedSettingsRef = useRef(new Set<string>());
  const settingRequestsRef = useRef<Record<string, number>>({});
  const persistedPopupModeRef = useRef<"realtime" | "last">("realtime");
  const persistedExitBehaviorRef = useRef<ExitBehavior>("close");
  /** 正在保存的退出方式：连点同一个按钮不再重复保存/叠提示。 */
  const exitSaveRef = useRef<ExitBehavior | null>(null);
  const persistedKeepOpenRef = useRef(true);
  const persistedSiteLearningRef = useRef(true);
  const [settingsReady, setSettingsReady] = useState(false);

  useEffect(() => {
    (async () => {
      try {
        const [a, s, k, l, eb, d, sl] = await Promise.all([
          invoke<boolean>("get_autostart"),
          invoke<boolean>("get_autostart_silent"),
          invoke<boolean>("get_keep_open_after_download"),
          invoke<string>("get_ui_language"),
          // 单独兜底：老后端没有这条命令时也不能连带其它设置读不出来
          invoke<string>("get_exit_behavior").catch(() => "close"),
          invoke<number>("get_autostart_delay").catch(() => 0),
          invoke<boolean>("get_site_learning").catch(() => true),
        ]);
        if (!touchedSettingsRef.current.has("siteLearning")) {
          persistedSiteLearningRef.current = sl;
          setSiteLearning(sl);
        }
        if (!touchedSettingsRef.current.has("autostart")) {
          setAutostart(a);
          setSilent(s);
          setStartupDelay(Number.isFinite(Number(d)) ? Number(d) : 0);
        }
        if (!touchedSettingsRef.current.has("keepOpen")) {
          persistedKeepOpenRef.current = k;
          setKeepOpen(k);
        }
        if (!touchedSettingsRef.current.has("language")) setLang(l === "en" ? "en" : "zh");
        if (!touchedSettingsRef.current.has("exitBehavior")) {
          const restored: ExitBehavior = eb === "tray" || eb === "ask" ? eb : "close";
          persistedExitBehaviorRef.current = restored;
          setExitBehavior(restored);
          // 进页面就核一次：设置里写的和程序实际要做的必须是同一件事
          invoke<{ ok: boolean; detail: string }>("verify_exit_behavior", { expected: restored })
            .then(setExitVerify)
            .catch(() => setExitVerify(null));
        }
        const savedLimit = await loadSpeedLimit();
        if (!touchedSettingsRef.current.has("speedLimit")) {
          setSpeedLimit(savedLimit);
          const shown = fromBps(savedLimit);
          setLimitValue(shown.value);
          setLimitUnit(shown.unit);
          lastAppliedRef.current = savedLimit;
        }
        setSettingsReady(true);
      } catch (e) {
        console.error("读取设置失败:", e);
        setSettingsReady(false);
      }
    })();
  }, []);

  /** 开机自启：开关变化时重写注册表，并同步保存静默/错峰选项 */
  const applyAutostart = useCallback(
    async (enable: boolean, silentMode: boolean, delay: number = startupDelay) => {
      touchedSettingsRef.current.add("autostart");
      const request = (settingRequestsRef.current.autostart ?? 0) + 1;
      settingRequestsRef.current.autostart = request;
      setBusy(true);
      const safeDelay = Math.max(0, Math.min(300, Math.round(delay) || 0));
      try {
        await invoke("set_autostart", {
          enable,
          silent: silentMode,
          delaySec: safeDelay,
        });
        if (request !== settingRequestsRef.current.autostart) return;
        setAutostart(enable);
        setSilent(silentMode);
        setStartupDelay(safeDelay);
        toast({
          id: "ldt-settings",
          containerStyle: { maxW: "380px" },
          title: t("settings.autostartSaved"),
          status: "success",
          duration: 1800,
          isClosable: true,
        });
      } catch (e) {
        if (request === settingRequestsRef.current.autostart) {
          toast({ id: "ldt-settings", containerStyle: { maxW: "380px" }, title: explainErrorText(e), status: "error", duration: 3500, isClosable: true });
        }
      } finally {
        if (request === settingRequestsRef.current.autostart) setBusy(false);
      }
    },
    [startupDelay, toast, t]
  );

  const applyKeepOpen = useCallback(
    async (enable: boolean) => {
      touchedSettingsRef.current.add("keepOpen");
      const request = (settingRequestsRef.current.keepOpen ?? 0) + 1;
      settingRequestsRef.current.keepOpen = request;
      setKeepOpen(enable);
      try {
        await saveSetting("accel_keep_window_open", enable);
        persistedKeepOpenRef.current = enable;
        if (request !== settingRequestsRef.current.keepOpen) return;
      } catch (e) {
        if (request !== settingRequestsRef.current.keepOpen) return;
        setKeepOpen(persistedKeepOpenRef.current);
        toast({ id: "ldt-settings", containerStyle: { maxW: "380px" }, title: explainErrorText(e), status: "error", duration: 3000, isClosable: true });
      }
    },
    [toast]
  );

  const applySiteLearning = useCallback(
    async (enable: boolean) => {
      touchedSettingsRef.current.add("siteLearning");
      const request = (settingRequestsRef.current.siteLearning ?? 0) + 1;
      settingRequestsRef.current.siteLearning = request;
      setSiteLearning(enable);
      try {
        // 走后端命令：除了写 settings.json，还要把开关同步进引擎的静态状态。
        await invoke("set_site_learning", { enable });
        persistedSiteLearningRef.current = enable;
        if (request !== settingRequestsRef.current.siteLearning) return;
      } catch (e) {
        if (request !== settingRequestsRef.current.siteLearning) return;
        setSiteLearning(persistedSiteLearningRef.current);
        toast({ id: "ldt-settings", containerStyle: { maxW: "380px" }, title: explainErrorText(e), status: "error", duration: 3000, isClosable: true });
      }
    },
    [toast]
  );

  useEffect(() => {
    void loadSetting<string>("accel_popup_data_mode")
      .then((v) => {
        if (touchedSettingsRef.current.has("popupDataMode")) return;
        const restored = v === "last" ? "last" : "realtime";
        persistedPopupModeRef.current = restored;
        setPopupDataMode(restored);
      })
      .catch((error) => console.error("读取下载窗口数据显示方式失败:", error));
  }, []);

  const applyPopupDataMode = useCallback(async (mode: "realtime" | "last") => {
    touchedSettingsRef.current.add("popupDataMode");
    const request = (settingRequestsRef.current.popupDataMode ?? 0) + 1;
    settingRequestsRef.current.popupDataMode = request;
    setPopupDataMode(mode);
    try {
      await saveSetting("accel_popup_data_mode", mode);
      persistedPopupModeRef.current = mode;
      if (request !== settingRequestsRef.current.popupDataMode) return;
    } catch (e) {
      if (request !== settingRequestsRef.current.popupDataMode) return;
      setPopupDataMode(persistedPopupModeRef.current);
      toast({
        id: "ldt-settings",
        containerStyle: { maxW: "380px" },
        title: t("settings.popupDataModeSaveFailed", {
          defaultValue: "保存下载窗口数据显示方式失败",
        }),
        description: explainErrorText(e),
        status: "error",
        duration: 4000,
        isClosable: true,
      });
    }
  }, [t, toast]);

  /** 全局限速：写盘 + 立刻推给引擎；失败回滚输入并显示明确原因。 */
  const applySpeedLimit = useCallback(async (bps: number) => {
    touchedSettingsRef.current.add("speedLimit");
    const request = (settingRequestsRef.current.speedLimit ?? 0) + 1;
    settingRequestsRef.current.speedLimit = request;
    try {
      await saveSpeedLimit(bps);
      lastAppliedRef.current = bps;
      if (request !== settingRequestsRef.current.speedLimit) return;
      setSpeedLimit(bps);
    } catch (e) {
      if (request !== settingRequestsRef.current.speedLimit) return;
      const previous = lastAppliedRef.current;
      if (previous !== null) {
        const shown = fromBps(previous);
        setLimitValue(shown.value);
        setLimitUnit(shown.unit);
      }
      toast({
        id: "ldt-settings",
        containerStyle: { maxW: "380px" },
        title: t("settings.speedLimitSaveFailed", {
          defaultValue: "保存或应用限速设置失败",
        }),
        description: explainErrorText(e),
        status: "error",
        duration: 4500,
        isClosable: true,
      });
    }
  }, [t, toast]);

  /** 输入框提交：空/非法 → 回到不限速；否则按当前单位换算成 bytes/sec。 */
  const commitSpeedLimit = useCallback(() => {
    if (speedTimerRef.current !== null) {
      clearTimeout(speedTimerRef.current);
      speedTimerRef.current = null;
    }
    if (limitValue.trim() === "" || limitValue === ".") {
      setLimitValue("0");
      void applySpeedLimit(0);
      return;
    }
    const n = Number(limitValue);
    const bps = toBps(n, limitUnit);
    void applySpeedLimit(bps);
    if (bps === 0) setLimitValue("0");
  }, [applySpeedLimit, limitUnit, limitValue]);

  // 输入即生效（400ms 防抖）：不等失焦，避免"输了数字没存上"。
  // 失焦/回车仍会立即提交一次，两者幂等。
  const lastAppliedRef = useRef<number | null>(null);
  const speedTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  // 设置还没从磁盘读回来之前，不能让初始 "0" 的 400ms 防抖先写盘/推引擎，
  // 否则慢机上打开设置页会把已保存的限速清成“不限速”。
  useEffect(() => {
    if (!settingsReady) return;
    const bps = toBps(Number(limitValue), limitUnit);
    if (lastAppliedRef.current === bps) return;
    const timer = setTimeout(() => {
      speedTimerRef.current = null;
      void applySpeedLimit(bps);
    }, 400);
    speedTimerRef.current = timer;
    return () => clearTimeout(timer);
  }, [limitValue, limitUnit, applySpeedLimit, settingsReady]);

  const applyLanguage = useCallback(
    async (next: "zh" | "en") => {
      touchedSettingsRef.current.add("language");
      const request = (settingRequestsRef.current.language ?? 0) + 1;
      settingRequestsRef.current.language = request;
      try {
        await saveSetting("ui_language", next);
        if (request !== settingRequestsRef.current.language) return;
        setLang(next);
        // 主题模式与界面语言是两件事：语言只改文案，不动配色。
        const { default: i18n } = await import("@/lib/i18n");
        if (request !== settingRequestsRef.current.language) return;
        await i18n.changeLanguage(next);
      } catch (e) {
        if (request !== settingRequestsRef.current.language) return;
        toast({ id: "ldt-settings", containerStyle: { maxW: "380px" }, title: explainErrorText(e), status: "error", duration: 3000, isClosable: true });
      }
    },
    [toast]
  );

  /** 退出行为：点选即时更新，保存后立刻复核；失败回滚并弹明文说明 */
  const applyExitBehavior = useCallback(
    async (next: ExitBehavior) => {
      // 连点同一个按钮 / 点已经生效的选项：不重复保存、不重复弹提示。
      if (exitSaveRef.current === next) return;
      if (next === exitBehavior && next === persistedExitBehaviorRef.current) return;
      exitSaveRef.current = next;
      touchedSettingsRef.current.add("exitBehavior");
      const request = (settingRequestsRef.current.exitBehavior ?? 0) + 1;
      settingRequestsRef.current.exitBehavior = request;
      setExitBehavior(next);
      setExitVerify(null);
      try {
        await saveSetting("exit_behavior", next);
        persistedExitBehaviorRef.current = next;
        if (request !== settingRequestsRef.current.exitBehavior) return;
        // 保存成功 ≠ 生效：读回持久化值、确认关闭事件处理器和托盘图标都在
        const verified = await invoke<{ ok: boolean; detail: string }>("verify_exit_behavior", {
          expected: next,
        });
        if (request !== settingRequestsRef.current.exitBehavior) return;
        setExitVerify(verified);
        toast({
          id: "ldt-settings",
          containerStyle: { maxW: "380px" },
          title: verified.ok ? t("settings.exitBehaviorSaved") : t("settings.exitBehaviorVerifyFailed"),
          description: verified.ok ? undefined : verified.detail,
          status: verified.ok ? "success" : "error",
          duration: verified.ok ? 1600 : 6000,
          isClosable: true,
        });
      } catch (e) {
        if (request !== settingRequestsRef.current.exitBehavior) return;
        setExitBehavior(persistedExitBehaviorRef.current);
        toast({ id: "ldt-settings", containerStyle: { maxW: "380px" }, title: explainErrorText(e), status: "error", duration: 3500, isClosable: true });
      } finally {
        if (exitSaveRef.current === next) exitSaveRef.current = null;
      }
    },
    [exitBehavior, t, toast]
  );

  // 关窗口那一刻托盘图标补建失败：程序会留在前台并广播这个事件，这里把原因摊开
  useEffect(() => {
    const unlisten = listen<{ message: string }>("ldt:tray-unavailable", (event) => {
      const detail = event.payload?.message || t("settings.trayUnavailable");
      setExitVerify({ ok: false, detail });
      toast({
        id: "ldt-tray",
        containerStyle: { maxW: "380px" },
        title: t("settings.trayUnavailable"),
        description: detail,
        status: "error",
        duration: 6500,
        isClosable: true,
      });
    });
    return () => {
      void unlisten.then((fn) => fn());
    };
  }, [t, toast]);

  /** 功能自检：每一项都是实际写/读/查，不是看内存值 */
  const runSelfCheck = useCallback(async () => {
    if (selfCheckRunning) return;
    setSelfCheckRunning(true);
    try {
      const items = await invoke<{ id: string; ok: boolean; detail: string }[]>("run_self_check");
      setSelfCheckItems(items);
      const failed = items.filter((it) => !it.ok).length;
      toast({
        id: "ldt-settings",
        containerStyle: { maxW: "380px" },
        title: failed ? t("settings.selfCheckFailed", { count: failed }) : t("settings.selfCheckOk"),
        status: failed ? "warning" : "success",
        duration: 3200,
        isClosable: true,
      });
    } catch (e) {
      toast({ id: "ldt-settings", containerStyle: { maxW: "380px" }, title: explainErrorText(e), status: "error", duration: 4000, isClosable: true });
    } finally {
      setSelfCheckRunning(false);
    }
  }, [selfCheckRunning, t, toast]);

  // 扩展状态查询可能偶发卡在注册表/文件扫描上；用单飞锁避免 5 秒轮询
  // 层层叠加，把 Tauri IPC 线程池堵满（表现为进设置页越来越卡/卡死）。
  const extStatusInFlight = useRef(false);
  /** 查一次扩展状态；后端命令未就绪时保持 null（界面显示 —） */
  const refreshExtStatus = useCallback(async () => {
    if (extStatusInFlight.current) return;
    extStatusInFlight.current = true;
    try {
      const s = await invoke<{
        bridge_running: boolean;
        port: number;
        ping_age_sec: number;
        extracted: boolean;
        installed: boolean;
        takeover: boolean;
        policy_installed: boolean;
        external_registered: boolean;
        ext_id: string;
        version: string;
        browser: string;
        dir: string;
        ping_version: string;
        legacy_ext: boolean;
      }>("extension_status");
      setExtStatus(s);
    } catch {
      setExtStatus(null);
    } finally {
      extStatusInFlight.current = false;
    }
  }, []);

  // 状态每 5 秒刷一次：用户装完扩展切回来看，不用手点也能看到"已连接"
  useEffect(() => {
    void refreshExtStatus();
    const timer = window.setInterval(() => void refreshExtStatus(), 5000);
    return () => window.clearInterval(timer);
  }, [refreshExtStatus]);

  /** 安装后核验：文件/密钥/CRX/清单/注册表/策略/桥接/心跳逐项出结果。 */
  const verifyExtension = useCallback(
    async (showToast = true) => {
      setExtVerifying(true);
      try {
        const r = await invoke<{
          ok: boolean;
          checks: { name: string; ok: boolean; detail: string }[];
        }>("extension_verify");
        setExtVerify(r);
        if (showToast) {
          toast({
            id: "ldt-settings",
            containerStyle: { maxW: "380px" },
            title: r?.ok ? t("settings.extVerifyOk") : t("settings.extVerifyPartial"),
            status: r?.ok ? "success" : "warning",
            duration: 3200,
            isClosable: true,
          });
        }
        await refreshExtStatus();
      } catch (e) {
        console.error("扩展核验失败:", e);
        toast({ id: "ldt-settings", containerStyle: { maxW: "380px" }, title: explainErrorText(e), status: "error", duration: 4000, isClosable: true });
      } finally {
        setExtVerifying(false);
      }
    },
    [refreshExtStatus, t, toast],
  );

  /**
   * 安装 / 修复：释放文件 → 签名 → 同版本完整性检查 → 注册表 → 策略。
   * 与「启用接管」是两个独立动作；安装完成后自动核验。
   */
  const installExtension = useCallback(async () => {
    if (extInstalling) return;
    setExtInstalling(true);
    setExtResult(null);
    try {
      const r = await invoke<{
        ok: boolean;
        message: string;
        reused: boolean;
        crx_written: boolean;
        warnings: string[];
      }>("extension_install");
      setExtResult(r);
      toast({ id: "ldt-settings", containerStyle: { maxW: "380px" }, 
        title: r?.message || t("settings.extensionInstalled"),
        status: r?.ok ? "success" : "warning",
        duration: 4200,
        isClosable: true,
      });
      // v1.2.0：安装后自动检测（⑩），核验结果落到下方清单；不通过时 Rust 侧已回滚
      await verifyExtension(false);
    } catch (e) {
      console.error("安装浏览器扩展失败:", e);
      setExtResult({ ok: false, message: explainErrorText(e), reused: false, crx_written: false, warnings: [] });
      toast({ id: "ldt-settings", containerStyle: { maxW: "380px" }, title: explainErrorText(e), status: "error", duration: 4500, isClosable: true });
    } finally {
      setExtInstalling(false);
    }
  }, [extInstalling, t, toast, verifyExtension]);

  /** 启用 / 停用接管：只改应用层开关，扩展后台通过桥接同步，不重装。 */
  const setExtensionTakeover = useCallback(
    async (enabled: boolean) => {
      try {
        await invoke("extension_set_takeover", { enabled });
        setExtStatus((s) => (s ? { ...s, takeover: enabled } : s));
        toast({
          id: "ldt-settings",
          containerStyle: { maxW: "380px" },
          title: enabled ? t("settings.extensionEnabled") : t("settings.extensionDisabled"),
          status: "success",
          duration: 2200,
          isClosable: true,
        });
      } catch (e) {
        toast({ id: "ldt-settings", containerStyle: { maxW: "380px" }, title: explainErrorText(e), status: "error", duration: 3500, isClosable: true });
      }
    },
    [t, toast],
  );

  const Row = ({
    title,
    desc,
    checked,
    onChange,
    disabled,
  }: {
    title: string;
    desc: string;
    checked: boolean;
    onChange: (v: boolean) => void;
    disabled?: boolean;
  }) => (
    <Flex className="ldt-row" align="center" justify="space-between" gap={6} py={4}>
      <Box minW={0}>
        <Text fontSize="13.5px" fontWeight="500" color={textColor} mb={1}>
          {title}
        </Text>
        <Text fontSize="12px" color={subTextColor} lineHeight="1.55">
          {desc}
        </Text>
      </Box>
      <Switch
        isChecked={checked}
        onChange={(e) => onChange(e.target.checked)}
        isDisabled={disabled}
        colorScheme="blue"
        flexShrink={0}
        size="md"
      />
    </Flex>
  );

  // 只有两档：默认中文 + 可切英文。不提供"跟随系统"——
  // Windows 系统语言与界面语言是两件事，多一档只会让人拿不准当前是哪档。
  const langOptions: { id: "zh" | "en"; label: string }[] = [
    { id: "zh", label: "简体中文" },
    { id: "en", label: "English" },
  ];

  // 退出行为三档：与语言选择同一套按钮组（选中 solid / 未选 outline）
  const exitOptions: { id: ExitBehavior; labelKey: string }[] = [
    { id: "close", labelKey: "settings.exitBehaviorClose" },
    { id: "tray", labelKey: "settings.exitBehaviorTray" },
    { id: "ask", labelKey: "settings.exitBehaviorAsk" },
  ];

  const copyBtnStyle = (selected: boolean) => ({
    className: "ldt-button",
    size: "sm" as const,
    variant: selected ? ("solid" as const) : ("outline" as const),
    borderColor: divider,
    bg: selected ? undefined : "transparent",
    color: selected ? undefined : subTextColor,
  });

  return (
    <>
      <VStack align="stretch" spacing={5} maxW="820px" mx="auto">
        <Box>
          <Text fontSize="22px" fontWeight="600" color={textColor} letterSpacing="-0.01em">
            {t("settings.title")}
          </Text>
          <Text fontSize="12.5px" color={subTextColor} mt={1}>
            {t("settings.subtitle")}
          </Text>
        </Box>

        {/* 启动 */}
        <Panel px={5} py={1}>
          <Box pt={4} pb={1}>
            <Text fontSize="11px" letterSpacing="0.14em" fontWeight="600" color={subTextColor}>
              {t("settings.groupStartup")}
            </Text>
          </Box>
          <Box borderTop="1px solid" borderColor={divider}>
            <Row
              title={t("settings.autostart")}
              desc={t("settings.autostartDesc")}
              checked={autostart}
              onChange={(v) => void applyAutostart(v, silent)}
              disabled={busy}
            />
            <Box borderTop="1px solid" borderColor={divider}>
              <Row
                title={t("settings.autostartSilent")}
                desc={t("settings.autostartSilentDesc")}
                checked={silent}
                onChange={(v) => void applyAutostart(autostart, v)}
                disabled={busy || !autostart}
              />
            </Box>
            {/* 错峰启动：开机后等 N 秒再露面，避免和系统启动项抢资源 */}
            <Box borderTop="1px solid" borderColor={divider} py={4}>
              <Flex align="center" justify="space-between" gap={6}>
                <Box minW={0}>
                  <Text fontSize="13.5px" fontWeight="500" color={textColor} mb={1}>
                    {t("settings.startupDelay")}
                  </Text>
                  <Text fontSize="12px" color={subTextColor} lineHeight="1.55">
                    {t("settings.startupDelayDesc")}
                  </Text>
                </Box>
                {/* 输入框与全局限速同款（独立描边框、数字居中），单位单独一格，
                    中间留 12px 间距，不再把数字和「秒」挤在同一个框里 */}
                <HStack spacing={3} flexShrink={0} align="center">
                  <Input
                    className="ldt-input"
                    value={String(startupDelay)}
                    h="36px"
                    w="96px"
                    px={3}
                    fontSize="13.5px"
                    fontWeight={600}
                    textAlign="center"
                    sx={{ fontVariantNumeric: "tabular-nums" }}
                    color={textColor}
                    inputMode="numeric"
                    aria-label={t("settings.startupDelay")}
                    borderColor={useColorModeValue("rgba(15,23,42,0.18)", "rgba(255,255,255,0.25)")}
                    bg={useColorModeValue("white", "#15161a")}
                    borderRadius="8px"
                    opacity={!autostart || busy ? 0.6 : 1}
                    _focus={{ borderColor: themeColor, boxShadow: `0 0 0 1px ${themeColor}` }}
                    _disabled={{ opacity: 0.6, cursor: "not-allowed" }}
                    isDisabled={!autostart || busy}
                    onChange={(e) => {
                      // 输入过程中不截断、不立即回写：超过 300 的值在失焦/回车时再收口
                      const raw = e.target.value.replace(/[^0-9]/g, "");
                      setStartupDelay(raw === "" ? 0 : Number(raw));
                    }}
                    onBlur={() => {
                      if (startupDelay > 300) setStartupDelay(300);
                      void applyAutostart(autostart, silent, startupDelay);
                    }}
                    onKeyDown={(e) => {
                      if (e.key === "Enter") {
                        if (startupDelay > 300) setStartupDelay(300);
                        void applyAutostart(autostart, silent, startupDelay);
                      }
                    }}
                  />
                  <Flex
                    h="36px"
                    minW="44px"
                    px="12px"
                    alignItems="center"
                    justifyContent="center"
                    border="1px solid"
                    borderColor={divider}
                    borderRadius="8px"
                    bg={fieldBg}
                    fontSize="13px"
                    fontWeight={500}
                    color={subTextColor}
                    opacity={!autostart || busy ? 0.6 : 1}
                    flexShrink={0}
                  >
                    {t("settings.startupDelayUnit")}
                  </Flex>
                </HStack>
              </Flex>
            </Box>
          </Box>
        </Panel>

        {/* 下载 */}
        <Panel px={5} py={1}>
          <Box pt={4} pb={1}>
            <Text fontSize="11px" letterSpacing="0.14em" fontWeight="600" color={subTextColor}>
              {t("settings.groupDownload")}
            </Text>
          </Box>
          <Box borderTop="1px solid" borderColor={divider} py={4}>
            <Flex align="center" justify="space-between" gap={6}>
              <Box minW={0}>
                <Text fontSize="13.5px" fontWeight="500" color={textColor} mb={1}>
                  {t("settings.speedLimitTitle")}
                </Text>
                <Text fontSize="12px" color={subTextColor} lineHeight="1.55">
                  {t("settings.speedLimitDesc")}
                </Text>
              </Box>
              {/* 单位下拉直接复用主界面的 CustomSelect（线程下拉同款：
                  createPortal 向下浮层、280px 内滚动、主题色选中项、开关
                  旋转箭头、lunathbox-pop-in 动效）。不再自己仿一套。 */}
              <HStack spacing={3} flexShrink={0} align="center">
                <Input
                  className="ldt-input"
                  value={limitValue}
                  onChange={(e) => {
                    touchedSettingsRef.current.add("speedLimit");
                    const next = e.target.value.replace(/[^0-9.]/g, "");
                    if (/^\d*\.?\d*$/.test(next)) setLimitValue(next);
                  }}
                  onBlur={commitSpeedLimit}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") {
                      e.currentTarget.blur();
                    }
                  }}
                  h="36px"
                  w="96px"
                  px={3}
                  fontSize="13.5px"
                  fontWeight={600}
                  textAlign="center"
                  sx={{ fontVariantNumeric: "tabular-nums" }}
                  color={textColor}
                  inputMode="decimal"
                  borderColor={useColorModeValue("rgba(15,23,42,0.18)", "rgba(255,255,255,0.25)")}
                  bg={useColorModeValue("white", "#15161a")}
                  borderRadius="8px"
                  _focus={{ borderColor: themeColor, boxShadow: `0 0 0 1px ${themeColor}` }}
                  aria-label={t("settings.speedLimitTitle")}
                />
                <CustomSelect
                  value={limitUnit}
                  onChange={(v) => {
                    const unit = v as SpeedLimitUnit;
                    if (unit === limitUnit) return;
                    touchedSettingsRef.current.add("speedLimit");
                    setLimitUnit(unit);
                  }}
                  options={[
                    { value: "KB", label: t("settings.speedLimitUnitKb") },
                    { value: "MB", label: t("settings.speedLimitUnitMb") },
                  ]}
                  width="116px"
                  height="36px"
                  direction="down"
                />
              </HStack>
            </Flex>
          </Box>
          <Box borderTop="1px solid" borderColor={divider}>
            <Row
              title={t("settings.keepWindowOpen")}
              desc={t("settings.keepWindowOpenDesc")}
              checked={keepOpen}
              onChange={(v) => void applyKeepOpen(v)}
            />
          </Box>
          <Box borderTop="1px solid" borderColor={divider} py={4}>
            <Flex align="center" justify="space-between" gap={6}>
              <Box minW={0}>
                <Text fontSize="13.5px" fontWeight="500" color={textColor} mb={1}>
                  {t("settings.popupDataModeTitle")}
                </Text>
                <Text fontSize="12px" color={subTextColor} lineHeight="1.55">
                  {t("settings.popupDataModeDesc")}
                </Text>
              </Box>
              <HStack spacing="2px" bg={segmentedBg} borderRadius="6px" p="2px" flexShrink={0}>
                {(
                  [
                    ["realtime", t("settings.popupDataModeRealtime")],
                    ["last", t("settings.popupDataModeLast")],
                  ] as const
                ).map(([mode, label]) => {
                  const selected = popupDataMode === mode;
                  return (
                    <Box
                      as="button"
                      key={mode}
                      type="button"
                      h="28px"
                      px="10px"
                      borderRadius="5px"
                      fontSize="12px"
                      fontWeight={600}
                      whiteSpace="nowrap"
                      bg={selected ? fieldBg : "transparent"}
                      color={selected ? themeColor : subTextColor}
                      boxShadow={selected ? "0 1px 2px rgba(15,23,42,0.16)" : "none"}
                      cursor="pointer"
                      transition="background-color 120ms ease-out, color 120ms ease-out"
                      onClick={() => void applyPopupDataMode(mode)}
                    >
                      {label}
                    </Box>
                  );
                })}
              </HStack>
            </Flex>
          </Box>
          <Box borderTop="1px solid" borderColor={divider}>
            <Row
              title={t("downloadAccel.siteLearning")}
              desc={t("downloadAccel.siteLearningTip")}
              checked={siteLearning}
              onChange={(v) => void applySiteLearning(v)}
            />
          </Box>
          <Box borderTop="1px solid" borderColor={divider} py={4}>
            <Flex align="center" justify="space-between" gap={6}>
              <Box minW={0}>
                <Text fontSize="13.5px" fontWeight="500" color={textColor} mb={1}>
                  {t("downloadAccel.resetLearned")}
                </Text>
                <Text fontSize="12px" color={subTextColor} lineHeight="1.55">
                  {t("downloadAccel.resetLearnedTip")}
                </Text>
              </Box>
              <Button
                className="ldt-button"
                size="sm"
                variant="outline"
                borderColor={divider}
                color={subTextColor}
                flexShrink={0}
                leftIcon={<RotateCcw size={13} />}
                onClick={async () => {
                  try {
                    await invoke("accel_clear_learned");
                    setResetDone(true);
                    setTimeout(() => setResetDone(false), 2000);
                  } catch (err) {
                    toast({ id: "ldt-settings", containerStyle: { maxW: "380px" }, 
                      title: explainErrorText(err),
                      status: "error",
                      duration: 4000,
                      isClosable: true,
                    });
                  }
                }}
              >
                {resetDone ? t("downloadAccel.resetLearnedDone") : t("downloadAccel.resetLearned")}
              </Button>
            </Flex>
          </Box>
        </Panel>

        {/* 退出与托盘 */}
        <Panel px={5} py={1}>
          <Box pt={4} pb={1}>
            <Text fontSize="11px" letterSpacing="0.14em" fontWeight="600" color={subTextColor}>
              {t("settings.groupExit")}
            </Text>
          </Box>
          <Box borderTop="1px solid" borderColor={divider} py={4}>
            <Text fontSize="13.5px" fontWeight="500" color={textColor} mb={1}>
              {t("settings.exitBehavior")}
            </Text>
            <Text fontSize="12px" color={subTextColor} mb={3} lineHeight="1.55">
              {t("settings.exitBehaviorDesc")}
            </Text>
            <HStack spacing={2} wrap="wrap">
              {exitOptions.map((opt) => {
                const selected = exitBehavior === opt.id;
                return (
                  <Button
                    key={opt.id}
                    {...copyBtnStyle(selected)}
                    onClick={() => void applyExitBehavior(opt.id)}
                  >
                    {t(opt.labelKey)}
                  </Button>
                );
              })}
            </HStack>
            {/* 复核结果：保存后程序实际读到的就是刚选的那个、关闭事件处理器和托盘都在，
                才显示绿色一行；任何一环不成立直接写清楚卡在哪 */}
            {exitVerify && (
              <HStack spacing={2} align="flex-start" mt={3}>
                <Text fontSize="12px" color={exitVerify.ok ? okColor : errorColor} flexShrink={0} lineHeight="1.6">
                  {exitVerify.ok ? "✓" : "✗"}
                </Text>
                <Text
                  fontSize="12px"
                  color={exitVerify.ok ? subTextColor : errorColor}
                  lineHeight="1.6"
                  wordBreak="break-all"
                >
                  {exitVerify.ok ? t("settings.exitBehaviorVerified") : t("settings.exitBehaviorVerifyFailed")}
                  ：{exitVerify.detail}
                </Text>
              </HStack>
            )}
          </Box>
        </Panel>

        {/* 浏览器扩展 */}
        <Panel px={5} py={1}>
          <Box pt={5} pb={4}>
            <HStack spacing={2} mb={1}>
              <Puzzle size={14} color={iconMuted} />
              <Text fontSize="13.5px" fontWeight="500" color={textColor}>
                {t("settings.extensionTitle")}
              </Text>
            </HStack>
            <Text fontSize="12px" color={subTextColor} lineHeight="1.55">
              {extStatus?.installed
                ? extStatus.ping_age_sec >= 0 && extStatus.ping_age_sec < 120
                  ? t("settings.extensionConnectedDesc", { browser: extStatus.browser || "浏览器" })
                  : t("settings.extensionInstalledDesc", { browser: extStatus.browser || "浏览器" })
                : t("settings.extensionDesc")}
            </Text>
            <Text
              fontSize="11.5px"
              mt={1}
              color={extStatus?.installed ? okColor : warnColor}
            >
              {extInstalling
                ? t("settings.extensionInstalling")
                : extStatus?.installed
                  ? `${t("settings.extInstalledState")} · ${t("settings.extVersion")} ${extStatus.version} · ${
                      extStatus.takeover ? t("settings.extTakeoverOn") : t("settings.extTakeoverOff")
                    }`
                  : t("settings.extNotInstalled")}
            </Text>
            {/* 旧版副本提示：浏览器里还留着 1.3.1 及更早的扩展（常见于早期「加载已解压」的目录没删），
                它仍按老逻辑在 8 秒内取消同一链接的第二次下载。这是真机复现到的「同一链接再点没反应」
                的直接原因，必须把处理办法写明白。 */}
            {extStatus?.legacy_ext && (
              <Text fontSize="12px" mt={2} color={warnColor} lineHeight="1.55">
                {t("settings.extLegacyCopy", { version: extStatus.version })}
              </Text>
            )}
            {/* 操作区：横向一排、占满整行，按钮大而明显（不再竖着挤在右边） */}
            <Flex align="center" gap={2} wrap="wrap" mt={4}>
              <Button
                className="ldt-button"
                size="sm"
                colorScheme="blue"
                px={4}
                leftIcon={<ExternalLink size={14} />}
                onClick={async () => {
                  try {
                    await openUrl(EXTENSION_STORE_URL);
                    return;
                  } catch (e) {
                    console.error("打开扩展商店失败:", e);
                  }
                  try {
                    const { writeText } = await import("@tauri-apps/plugin-clipboard-manager");
                    await writeText(EXTENSION_STORE_URL);
                    toast({ id: "ldt-settings", title: t("settings.extStoreCopied"), status: "success", duration: 2200, isClosable: true, containerStyle: { maxW: "380px" } });
                  } catch (e) {
                    toast({ id: "ldt-settings", title: explainErrorText(e), status: "error", duration: 2600, isClosable: true, containerStyle: { maxW: "380px" } });
                  }
                }}
              >
                {t("settings.extStoreBtn")}
              </Button>
              <Button
                className="ldt-button"
                size="sm"
                variant="outline"
                colorScheme="blue"
                px={4}
                leftIcon={<Puzzle size={14} />}
                isLoading={extInstalling}
                loadingText={t("settings.extensionInstalling")}
                onClick={() => void installExtension()}
              >
                {extStatus?.installed ? t("settings.extRepair") : t("settings.extInstallBtn")}
              </Button>

            {/* 接管开关只在扩展真正装好后出现：未安装时显示「接管已开启」
                既不可点也与「未安装」自相矛盾。 */}
            {extStatus?.installed && (
              <Button
                className="ldt-button"
                size="sm"
                variant={extStatus.takeover ? "solid" : "outline"}
                colorScheme="blue"
                px={4}
                onClick={() => void setExtensionTakeover(!extStatus.takeover)}
              >
                {extStatus.takeover ? t("settings.extTakeoverOn") : t("settings.extTakeover")}
              </Button>
            )}
            </Flex>
            <Flex align="center" gap={2} mt={3}>
              <Input
                size="sm"
                readOnly
                value={extStatus?.browser?.toLowerCase().includes("chrome") ? "chrome://extensions/" : "edge://extensions/"}
                fontSize="12px"
                bg={useColorModeValue("white", "rgba(255,255,255,0.07)")}
                color={useColorModeValue(undefined, "gray.200")}
                borderColor={useColorModeValue(undefined, "rgba(255,255,255,0.16)")}
              />
              <Button
                className="ldt-button"
                size="sm"
                variant="outline"
                px={4}
                onClick={async () => {
                  const url = extStatus?.browser?.toLowerCase().includes("chrome") ? "chrome://extensions/" : "edge://extensions/";
                  try {
                    const { writeText } = await import("@tauri-apps/plugin-clipboard-manager");
                    await writeText(url);
                    toast({ id: "ldt-settings", title: t("settings.extUrlCopied"), status: "success", duration: 1800, isClosable: true, containerStyle: { maxW: "380px" } });
                  } catch (e) { toast({ id: "ldt-settings", title: explainErrorText(e), status: "error", duration: 2500, isClosable: true, containerStyle: { maxW: "380px" } }); }
                }}
              >
                {t("settings.extUrlCopy")}
              </Button>
            </Flex>
          </Box>

          {/* 安装/核验结果：让用户一眼看到卡在哪一步 */}
          {(extResult || extVerify) && (
            <Box borderTop="1px solid" borderColor={divider} py={3}>
              {extResult && (
                <Text fontSize="12px" color={extResult.ok ? textColor : warnColor} mb={extVerify ? 2 : 0}>
                  {extResult.message}
                </Text>
              )}
              {extVerify && (
                <VStack align="stretch" spacing={1}>
                  <Text fontSize="12px" color={extVerify.ok ? okColor : warnColor} fontWeight="500">
                    {t("settings.extVerifyTitle")}：{extVerify.ok ? t("settings.extVerifyOk") : t("settings.extVerifyPartial")}
                  </Text>
                  {extVerify.checks.map((c) => (
                    <HStack key={c.name} spacing={2} align="flex-start">
                      <Text fontSize="11.5px" color={c.ok ? okColor : warnColor} flexShrink={0}>
                        {c.ok ? "✓" : "✗"}
                      </Text>
                      <Text fontSize="11.5px" color={textColor} flexShrink={0}>
                        {c.name}
                      </Text>
                      <Text fontSize="11.5px" color={subTextColor} wordBreak="break-all">
                        {c.detail}
                      </Text>
                    </HStack>
                  ))}
                </VStack>
              )}
            </Box>
          )}

          {/* 扩展状态：把"装了到底连上没有"直接摊开，而不是让用户猜 */}
          <Box borderTop="1px solid" borderColor={divider} py={4}>
            <Flex align="flex-start" justify="space-between" gap={4}>
              <Box minW={0}>
                <Text fontSize="13.5px" fontWeight="500" color={textColor} mb={1}>
                  {t("settings.extStatusTitle")}
                </Text>
                <VStack align="flex-start" spacing={1} mt={1}>
                  <Text fontSize="12px" color={extStatus?.bridge_running ? okColor : subTextColor}>
                    {t("settings.extBridge")}：
                    {extStatus
                      ? extStatus.bridge_running
                        ? `${t("settings.extBridgeOn")}（:${extStatus.port}）`
                        : t("settings.extBridgeOff")
                      : "—"}
                  </Text>
                  <Text
                    fontSize="12px"
                    color={
                      extStatus?.legacy_ext
                        ? warnColor
                        : extStatus && extStatus.ping_age_sec >= 0 && extStatus.ping_age_sec < 120
                          ? "green.400"
                          : subTextColor
                    }
                  >
                    {t("settings.extExtension")}：
                    {extStatus
                      ? extStatus.ping_age_sec >= 0
                        ? `${extStatus.legacy_ext ? t("settings.extLinkLegacy") : t("settings.extLinkOn")}（${extStatus.ping_age_sec}s）`
                        : t("settings.extLinkOff")
                      : "—"}
                  </Text>
                  <Text fontSize="12px" color={extStatus?.extracted ? okColor : warnColor}>
                    {t("settings.extFiles")}：
                    {extStatus ? (extStatus.extracted ? t("settings.extFilesOn") : t("settings.extFilesOff")) : "—"}
                  </Text>
                </VStack>
              </Box>
              <Button
                className="ldt-button"
                size="sm"
                variant="ghost"
                color={subTextColor}
                flexShrink={0}
                onClick={() => void refreshExtStatus()}
              >
                {t("settings.extRefresh")}
              </Button>
            </Flex>
          </Box>
        </Panel>

        {/* 功能自检 */}
        <Panel px={5} py={1}>
          <Box pt={4} pb={1}>
            <Text fontSize="11px" letterSpacing="0.14em" fontWeight="600" color={subTextColor}>
              {t("settings.groupSelfCheck")}
            </Text>
          </Box>
          <Box borderTop="1px solid" borderColor={divider} py={4}>
            <Flex align="center" justify="space-between" gap={6}>
              <Box minW={0}>
                <Text fontSize="13.5px" fontWeight="500" color={textColor} mb={1}>
                  {t("settings.selfCheckTitle")}
                </Text>
                <Text fontSize="12px" color={subTextColor} lineHeight="1.55">
                  {t("settings.selfCheckDesc")}
                </Text>
              </Box>
              <Button
                className="ldt-button"
                size="sm"
                variant="outline"
                borderColor={divider}
                color={subTextColor}
                flexShrink={0}
                leftIcon={<ShieldCheck size={13} />}
                isLoading={selfCheckRunning}
                loadingText={t("settings.selfCheckRunning")}
                onClick={() => void runSelfCheck()}
              >
                {t("settings.selfCheckBtn")}
              </Button>
            </Flex>
            {selfCheckItems && (
              <VStack align="stretch" spacing={1} mt={3}>
                {selfCheckItems.map((it) => (
                  <HStack key={it.id} spacing={2} align="flex-start">
                    <Text fontSize="11.5px" color={it.ok ? okColor : errorColor} flexShrink={0}>
                      {it.ok ? "✓" : "✗"}
                    </Text>
                    <Text fontSize="11.5px" color={textColor} flexShrink={0}>
                      {t(`settings.selfCheckItem.${it.id}`, { defaultValue: it.id })}
                    </Text>
                    <Text fontSize="11.5px" color={subTextColor} wordBreak="break-all">
                      {it.detail}
                    </Text>
                  </HStack>
                ))}
              </VStack>
            )}
          </Box>
        </Panel>

        {/* 语言与外观 */}
        <Panel px={5} py={1}>
          <Box pt={4} pb={1}>
            <Text fontSize="11px" letterSpacing="0.14em" fontWeight="600" color={subTextColor}>
              {t("settings.groupAppearance")}
            </Text>
          </Box>
          <Box borderTop="1px solid" borderColor={divider} py={4}>
            <Text fontSize="13.5px" fontWeight="500" color={textColor} mb={1}>
              {t("settings.language")}
            </Text>
            <Text fontSize="12px" color={subTextColor} mb={3} lineHeight="1.55">
              {t("settings.languageDesc")}
            </Text>
            <HStack spacing={2}>
              {langOptions.map((opt) => (
                <Button
                  key={opt.id}
                  {...copyBtnStyle(lang === opt.id)}
                  onClick={() => void applyLanguage(opt.id)}
                >
                  {opt.label}
                </Button>
              ))}
            </HStack>
          </Box>
          <Box borderTop="1px solid" borderColor={divider}>
            <Row
              title={t("settings.themeMode")}
              desc={t("settings.themeModeDesc")}
              checked={themeMode === "dark"}
              onChange={(v) => setThemeMode(v ? "dark" : "light")}
            />
          </Box>
        </Panel>
      </VStack>

      {/* 浏览器扩展图文教程：按钮展开的弹层，不常驻页面 */}
    </>
  );
}
