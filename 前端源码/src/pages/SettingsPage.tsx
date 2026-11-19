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
} from "@chakra-ui/react";
import { invoke } from "@tauri-apps/api/core";
import { BookOpenCheck, ExternalLink, Puzzle, RotateCcw, ShieldCheck } from "lucide-react";
import { useCallback, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { Panel } from "@/components/ui/panel";
import { CustomSelect } from "@/components/special/custom-select";
import { ExtensionGuideModal } from "@/components/special/extension-guide-modal";
import { useThemeMode } from "@/contexts/theme-mode-context";
import { explainErrorText } from "@/lib/error-explain";
import {
  SPEED_LIMIT_OPTIONS,
  applySpeedLimitOnStartup,
  loadSpeedLimit,
  saveSpeedLimit,
} from "@/lib/speed-limit";

/** 退出行为：close = 直接退出；tray = 最小化到托盘；ask = 每次询问 */
type ExitBehavior = "close" | "tray" | "ask";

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
  const toast = useToast();
  const { themeMode, setThemeMode } = useThemeMode();

  const [autostart, setAutostart] = useState(false);
  const [silent, setSilent] = useState(false);
  const [keepOpen, setKeepOpen] = useState(true);
  const [lang, setLang] = useState<"zh" | "en">("zh");
  const [busy, setBusy] = useState(false);
  // 全局限速（NDM 式）：对所有并发任务生效
  const [speedLimit, setSpeedLimit] = useState(0);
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
  } | null>(null);
  // 关闭窗口时的行为
  const [exitBehavior, setExitBehavior] = useState<ExitBehavior>("close");

  // 浏览器扩展：安装与启用拆成两个独立动作
  const [extInstalling, setExtInstalling] = useState(false);
  const [extVerifying, setExtVerifying] = useState(false);
  // 图文教程弹层（设置页按钮展开，不常驻）
  const [guideOpen, setGuideOpen] = useState(false);
  const [extManualBusy, setExtManualBusy] = useState(false);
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
  const okColor = useColorModeValue("green.600", "green.300");
  const warnColor = useColorModeValue("orange.600", "orange.300");
  // lucide 的 color 需要真实 CSS 颜色；Chakra 的 "gray.500" 不是合法颜色，
  // 传进去会导致图标不绘制、只留一块空白（用户截图里的错位就是这个）。
  const iconMuted = useColorModeValue("#718096", "#a0aec0");

  useEffect(() => {
    (async () => {
      try {
        const [a, s, k, l, eb, d] = await Promise.all([
          invoke<boolean>("get_autostart"),
          invoke<boolean>("get_autostart_silent"),
          invoke<boolean>("get_keep_open_after_download"),
          invoke<string>("get_ui_language"),
          // 单独兜底：老后端没有这条命令时也不能连带其它设置读不出来
          invoke<string>("get_exit_behavior").catch(() => "close"),
          invoke<number>("get_autostart_delay").catch(() => 0),
        ]);
        setAutostart(a);
        setSilent(s);
        setKeepOpen(k);
        setLang(l === "en" ? "en" : "zh");
        setExitBehavior(eb === "tray" || eb === "ask" ? eb : "close");
        setStartupDelay(Number.isFinite(Number(d)) ? Number(d) : 0);
        setSpeedLimit(await loadSpeedLimit());
        // 引擎侧的限速器默认不限速，重启后必须把设置推回去
        void applySpeedLimitOnStartup();
      } catch (e) {
        console.error("读取设置失败:", e);
      }
    })();
  }, []);

  /** 开机自启：开关变化时重写注册表，并同步保存静默/错峰选项 */
  const applyAutostart = useCallback(
    async (enable: boolean, silentMode: boolean, delay: number = startupDelay) => {
      setBusy(true);
      const safeDelay = Math.max(0, Math.min(300, Math.round(delay) || 0));
      try {
        await invoke("set_autostart", {
          enable,
          silent: silentMode,
          delaySec: safeDelay,
        });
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
        toast({ id: "ldt-settings", containerStyle: { maxW: "380px" }, title: explainErrorText(e), status: "error", duration: 3500, isClosable: true });
      } finally {
        setBusy(false);
      }
    },
    [startupDelay, toast, t]
  );

  const applyKeepOpen = useCallback(
    async (enable: boolean) => {
      try {
        await invoke("set_keep_open_after_download", { enable });
        setKeepOpen(enable);
      } catch (e) {
        toast({ id: "ldt-settings", containerStyle: { maxW: "380px" }, title: explainErrorText(e), status: "error", duration: 3000, isClosable: true });
      }
    },
    [toast]
  );

  /** 全局限速：写盘 + 立刻推给引擎 */
  const applySpeedLimit = useCallback(async (bps: number) => {
    setSpeedLimit(bps);
    await saveSpeedLimit(bps);
  }, []);

  const applyLanguage = useCallback(
    async (next: "zh" | "en") => {
      try {
        await invoke("set_ui_language", { lang: next });
        setLang(next);
        // 主题模式与界面语言是两件事：语言只改文案，不动配色。
        const { default: i18n } = await import("@/lib/i18n");
        await i18n.changeLanguage(next);
      } catch (e) {
        toast({ id: "ldt-settings", containerStyle: { maxW: "380px" }, title: explainErrorText(e), status: "error", duration: 3000, isClosable: true });
      }
    },
    [toast]
  );

  /** 退出行为：点选即时更新，失败回滚并弹明文说明 */
  const applyExitBehavior = useCallback(
    async (next: ExitBehavior) => {
      const prev = exitBehavior;
      setExitBehavior(next);
      try {
        await invoke("set_exit_behavior", { behavior: next });
        toast({
          id: "ldt-settings",
          containerStyle: { maxW: "380px" },
          title: t("settings.exitBehaviorSaved"),
          status: "success",
          duration: 1600,
          isClosable: true,
        });
      } catch (e) {
        setExitBehavior(prev);
        toast({ id: "ldt-settings", containerStyle: { maxW: "380px" }, title: explainErrorText(e), status: "error", duration: 3500, isClosable: true });
      }
    },
    [exitBehavior, t, toast]
  );

  /** 查一次扩展状态；后端命令未就绪时保持 null（界面显示 —） */
  const refreshExtStatus = useCallback(async () => {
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
      }>("extension_status");
      setExtStatus(s);
    } catch {
      setExtStatus(null);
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

  /**
   * 手动安装：把内嵌扩展解压到「程序目录\手动安装扩展\Lunath_Download_Expand_<版本>」（深层可见目录），
   * 复制的是这个文件夹本身的路径，由用户粘贴到可复制的扩展管理页地址框对应流程里。不生成 zip，没有残留压缩包。
   */
  const manualInstall = useCallback(async () => {
    if (extManualBusy) return;
    setExtManualBusy(true);
    try {
      const r = await invoke<{ ok: boolean; dir: string; browser: string }>(
        "extension_prepare_manual",
      );
      let copied = false;
      try {
        const { writeText } = await import("@tauri-apps/plugin-clipboard-manager");
        await writeText(r.dir);
        copied = true;
      } catch (e) {
        console.error("复制扩展路径失败:", e);
      }
      toast({ id: "ldt-settings", containerStyle: { maxW: "380px" },
        title: t("settings.extManualCopied"),
        description: copied ? r.dir : t("settings.extManualCopyFailed"),
        status: "success",
        duration: 6000,
        isClosable: true,
      });
      await refreshExtStatus();
    } catch (e) {
      console.error("准备手动安装目录失败:", e);
      toast({ id: "ldt-settings", containerStyle: { maxW: "380px" }, title: explainErrorText(e), status: "error", duration: 4500, isClosable: true });
    } finally {
      setExtManualBusy(false);
    }
  }, [extManualBusy, refreshExtStatus, t, toast]);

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
                <HStack spacing={2} flexShrink={0}>
                  <Input
                    type="number"
                    min={0}
                    max={300}
                    w="82px"
                    size="sm"
                    textAlign="center"
                    value={startupDelay}
                    isDisabled={!autostart || busy}
                    onChange={(e) => setStartupDelay(Math.max(0, Math.min(300, Number(e.target.value) || 0)))}
                    onBlur={() => void applyAutostart(autostart, silent, startupDelay)}
                    onKeyDown={(e) => {
                      if (e.key === "Enter") void applyAutostart(autostart, silent, startupDelay);
                    }}
                  />
                  <Text fontSize="12px" color={subTextColor}>
                    {t("settings.startupDelayUnit")}
                  </Text>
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
                  {t("settings.speedLimitTitle")}
                </Text>
                <Text fontSize="12px" color={subTextColor} lineHeight="1.55">
                  {t("settings.speedLimitDesc")}
                </Text>
              </Box>
              <CustomSelect
                value={String(speedLimit)}
                onChange={(v) => void applySpeedLimit(Number(v))}
                options={SPEED_LIMIT_OPTIONS.map((o) => ({
                  value: String(o.bps),
                  label: t(o.labelKey),
                }))}
                width="160px"
              />
            </Flex>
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
          </Box>
        </Panel>

        {/* 浏览器扩展 */}
        <Panel px={5} py={1}>
          <Box pt={4} pb={1}>
            <Text fontSize="11px" letterSpacing="0.14em" fontWeight="600" color={subTextColor}>
              {t("settings.groupExtension")}
            </Text>
          </Box>
          <Box borderTop="1px solid" borderColor={divider} py={4}>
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
            {/* 操作区：横向一排、占满整行，按钮大而明显（不再竖着挤在右边） */}
            <Flex align="center" gap={3} wrap="wrap" mt={4}>
              <Button
                className="ldt-button"
                size="sm"
                colorScheme="blue"
                px={4}
                leftIcon={<Puzzle size={14} />}
                isLoading={extInstalling}
                loadingText={t("settings.extensionInstalling")}
                onClick={() => void installExtension()}
              >
                {extStatus?.installed ? t("settings.extRepair") : t("settings.extInstallBtn")}
              </Button>
              <Button
                className="ldt-button"
                size="sm"
                variant="outline"
                colorScheme="blue"
                px={4}
                leftIcon={<BookOpenCheck size={14} />}
                onClick={() => setGuideOpen(true)}
              >
                {t("settings.guideBtn")}
              </Button>
              <Button
                className="ldt-button"
                size="sm"
                variant="outline"
                px={4}
                isLoading={extManualBusy}
                leftIcon={<ExternalLink size={14} />}
                onClick={() => void manualInstall()}
              >
                {t("settings.extManualBtn")}
              </Button>
                            <Button
                className="ldt-button"
                size="sm"
                variant={extStatus?.takeover ? "solid" : "outline"}
                colorScheme="blue"
                px={4}
                isDisabled={!extStatus?.installed}
                onClick={() => void setExtensionTakeover(!extStatus?.takeover)}
              >
                {extStatus?.takeover ? t("settings.extTakeoverOn") : t("settings.extTakeover")}
              </Button>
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
                  <Text fontSize="12px" color={subTextColor}>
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
                      extStatus && extStatus.ping_age_sec >= 0 && extStatus.ping_age_sec < 120
                        ? "green.400"
                        : subTextColor
                    }
                  >
                    {t("settings.extExtension")}：
                    {extStatus
                      ? extStatus.ping_age_sec >= 0
                        ? `${t("settings.extLinkOn")}（${extStatus.ping_age_sec}s）`
                        : t("settings.extLinkOff")
                      : "—"}
                  </Text>
                  <Text fontSize="12px" color={subTextColor}>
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
      <ExtensionGuideModal isOpen={guideOpen} onClose={() => setGuideOpen(false)} />
    </>
  );
}
