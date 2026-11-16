"use client";

import {
  Box,
  Button,
  Code,
  Flex,
  HStack,
  Modal,
  ModalBody,
  ModalContent,
  ModalFooter,
  ModalHeader,
  ModalOverlay,
  Switch,
  Text,
  VStack,
  useColorModeValue,
  useToast,
} from "@chakra-ui/react";
import { invoke } from "@tauri-apps/api/core";
import { Puzzle, RotateCcw } from "lucide-react";
import { useCallback, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { Panel } from "@/components/ui/panel";
import { CustomSelect } from "@/components/special/custom-select";
import { useThemeMode } from "@/contexts/theme-mode-context";
import {
  explainError,
  explainErrorText,
  formatExplainedError,
  type ExplainedError,
} from "@/lib/error-explain";
import {
  SPEED_LIMIT_OPTIONS,
  applySpeedLimitOnStartup,
  loadSpeedLimit,
  saveSpeedLimit,
} from "@/lib/speed-limit";

/** 后端 install_browser_extension 的返回结构（Rust 侧命令契约） */
interface ExtensionInstallResult {
  ok: boolean;
  dir: string;
  browser: string;
  browser_path: string;
  opened: boolean;
  message: string;
}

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
  // 扩展状态（桥接是否在跑 / 扩展有没有连上来 / 扩展文件是否已释放）
  const [extStatus, setExtStatus] = useState<{
    bridge_running: boolean;
    port: number;
    ping_age_sec: number;
    extracted: boolean;
    dir: string;
  } | null>(null);
  // 关闭窗口时的行为
  const [exitBehavior, setExitBehavior] = useState<ExitBehavior>("close");

  // 浏览器扩展：安装结果 / 失败说明 / 弹窗开关
  const [extInstalling, setExtInstalling] = useState(false);
  const [extOpen, setExtOpen] = useState(false);
  const [extResult, setExtResult] = useState<ExtensionInstallResult | null>(null);
  const [extError, setExtError] = useState<ExplainedError | null>(null);
  const [extCopied, setExtCopied] = useState(false);

  const textColor = useColorModeValue("gray.800", "#f2f4f8");
  const subTextColor = useColorModeValue("gray.500", "gray.400");
  const divider = useColorModeValue("gray.200", "rgba(255,255,255,0.10)");
  const okColor = useColorModeValue("green.600", "green.300");
  const warnColor = useColorModeValue("orange.600", "orange.300");

  useEffect(() => {
    (async () => {
      try {
        const [a, s, k, l, eb] = await Promise.all([
          invoke<boolean>("get_autostart"),
          invoke<boolean>("get_autostart_silent"),
          invoke<boolean>("get_keep_open_after_download"),
          invoke<string>("get_ui_language"),
          // 单独兜底：老后端没有这条命令时也不能连带其它设置读不出来
          invoke<string>("get_exit_behavior").catch(() => "close"),
        ]);
        setAutostart(a);
        setSilent(s);
        setKeepOpen(k);
        setLang(l === "en" ? "en" : "zh");
        setExitBehavior(eb === "tray" || eb === "ask" ? eb : "close");
        setSpeedLimit(await loadSpeedLimit());
        // 引擎侧的限速器默认不限速，重启后必须把设置推回去
        void applySpeedLimitOnStartup();
      } catch (e) {
        console.error("读取设置失败:", e);
      }
    })();
  }, []);

  /** 开机自启：开关变化时重写注册表，并同步保存静默选项 */
  const applyAutostart = useCallback(
    async (enable: boolean, silentMode: boolean) => {
      setBusy(true);
      try {
        await invoke("set_autostart", { enable, silent: silentMode });
        setAutostart(enable);
        setSilent(silentMode);
        toast({
          title: t("settings.autostartSaved"),
          status: "success",
          duration: 1800,
          isClosable: true,
        });
      } catch (e) {
        toast({ title: explainErrorText(e), status: "error", duration: 3500, isClosable: true });
      } finally {
        setBusy(false);
      }
    },
    [toast, t]
  );

  const applyKeepOpen = useCallback(
    async (enable: boolean) => {
      try {
        await invoke("set_keep_open_after_download", { enable });
        setKeepOpen(enable);
      } catch (e) {
        toast({ title: explainErrorText(e), status: "error", duration: 3000, isClosable: true });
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
        toast({ title: explainErrorText(e), status: "error", duration: 3000, isClosable: true });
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
          title: t("settings.exitBehaviorSaved"),
          status: "success",
          duration: 1600,
          isClosable: true,
        });
      } catch (e) {
        setExitBehavior(prev);
        toast({ title: explainErrorText(e), status: "error", duration: 3500, isClosable: true });
      }
    },
    [exitBehavior, t, toast]
  );

  /**
   * 一键安装浏览器扩展：后端定位扩展目录（必要时打开资源管理器），
   * 这里把目录路径自动复制进剪贴板，再用 Modal 告诉用户浏览器里怎么点一下。
   * 浏览器不允许程序静默装扩展，所以只能"半自动"。
   */
  /** 查一次扩展状态；后端命令未就绪时保持 null（界面显示 —） */
  const refreshExtStatus = useCallback(async () => {
    try {
      const s = await invoke<{
        bridge_running: boolean;
        port: number;
        ping_age_sec: number;
        extracted: boolean;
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

  const handleInstallExtension = useCallback(async () => {
    if (extInstalling) return;
    setExtInstalling(true);
    setExtError(null);
    setExtResult(null);
    setExtCopied(false);
    try {
      const res = await invoke<ExtensionInstallResult>("install_browser_extension");
      setExtResult(res);
      setExtOpen(true);
      const dir = typeof res?.dir === "string" ? res.dir : "";
      if (dir) {
        try {
          const { writeText } = await import("@tauri-apps/plugin-clipboard-manager");
          await writeText(dir);
          setExtCopied(true);
        } catch (copyErr) {
          console.error("复制扩展目录失败:", copyErr);
        }
      }
      toast({
        title: t("settings.extensionInstalled"),
        status: "success",
        duration: 2200,
        isClosable: true,
      });
    } catch (e) {
      console.error("安装浏览器扩展失败:", e);
      setExtError(explainError(e));
      setExtOpen(true);
      toast({ title: explainErrorText(e), status: "error", duration: 4000, isClosable: true });
    } finally {
      setExtInstalling(false);
    }
  }, [extInstalling, t, toast]);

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

  // 扩展管理页地址：检测到 Edge 就给 edge://，其余按 Chrome 处理
  const extManageUrl =
    extResult && /edge/i.test(extResult.browser || "") ? "edge://extensions" : "chrome://extensions";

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
                    toast({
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
            <Text fontSize="13.5px" fontWeight="500" color={textColor} mb={1}>
              {t("settings.extensionTitle")}
            </Text>
            <Text fontSize="12px" color={subTextColor} mb={3} lineHeight="1.55">
              {t("settings.extensionDesc")}
            </Text>
            <Button
              className="ldt-button"
              size="sm"
              leftIcon={<Puzzle size={14} />}
              isLoading={extInstalling}
              loadingText={t("settings.extensionInstalling")}
              onClick={() => void handleInstallExtension()}
            >
              {t("settings.extensionInstall")}
            </Button>
          </Box>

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
                        ? `${t("settings.extOn")}（:${extStatus.port}）`
                        : t("settings.extOff")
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
                        ? `${t("settings.extOn")}（${extStatus.ping_age_sec}s）`
                        : t("settings.extNotSeen")
                      : "—"}
                  </Text>
                  <Text fontSize="12px" color={subTextColor}>
                    {t("settings.extFiles")}：
                    {extStatus ? (extStatus.extracted ? t("settings.extOn") : t("settings.extOff")) : "—"}
                  </Text>
                </VStack>
              </Box>
              <Button
                className="ldt-button"
                size="xs"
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

      {/* 扩展安装结果 / 失败说明 */}
      <Modal
        isOpen={extOpen}
        onClose={() => setExtOpen(false)}
        isCentered
        size="lg"
        scrollBehavior="inside"
      >
        <ModalOverlay bg="rgba(0,0,0,0.55)" />
        <ModalContent className="ldt-modal" borderRadius="12px">
          <ModalHeader fontSize="16px" fontWeight="600" color={textColor}>
            {extError ? t("settings.extensionFailedTitle") : t("settings.extensionModalTitle")}
          </ModalHeader>
          <ModalBody>
            {extError ? (
              <VStack align="stretch" spacing={3}>
                <Text fontSize="13px" color={textColor} lineHeight="1.7">
                  {formatExplainedError(extError)}
                </Text>
                {extError.raw ? (
                  <Box>
                    <Text fontSize="11px" color={subTextColor} mb={1}>
                      {t("settings.extensionRawLabel")}
                    </Text>
                    <Code
                      display="block"
                      p={2}
                      borderRadius="6px"
                      fontSize="11px"
                      whiteSpace="pre-wrap"
                      wordBreak="break-all"
                    >
                      {extError.raw}
                    </Code>
                  </Box>
                ) : null}
              </VStack>
            ) : extResult ? (
              <VStack align="stretch" spacing={4}>
                <Text fontSize="13px" color={textColor} lineHeight="1.7">
                  {extResult.message}
                </Text>

                <HStack spacing={2} align="baseline">
                  <Text fontSize="12px" color={subTextColor} flexShrink={0}>
                    {t("settings.extensionBrowser")}
                  </Text>
                  <Text fontSize="12.5px" color={textColor} wordBreak="break-all">
                    {extResult.browser || t("settings.extensionBrowserUnknown")}
                    {extResult.browser_path ? " · " + extResult.browser_path : ""}
                  </Text>
                </HStack>

                <Box>
                  <HStack justify="space-between" align="center" mb={1}>
                    <Text fontSize="12px" color={subTextColor}>
                      {t("settings.extensionPath")}
                    </Text>
                    <Text fontSize="11px" color={extCopied ? okColor : warnColor}>
                      {extCopied
                        ? t("settings.extensionPathCopied")
                        : t("settings.extensionPathCopyFailed")}
                    </Text>
                  </HStack>
                  <Code
                    display="block"
                    p={2}
                    borderRadius="6px"
                    fontSize="11px"
                    whiteSpace="pre-wrap"
                    wordBreak="break-all"
                  >
                    {extResult.dir}
                  </Code>
                </Box>

                <Box borderTop="1px solid" borderColor={divider} pt={3}>
                  <Text fontSize="12px" fontWeight="500" color={textColor} mb={2}>
                    {t("settings.extensionHowTo")}
                  </Text>
                  <VStack align="stretch" spacing={1}>
                    <Text fontSize="12px" color={subTextColor} lineHeight="1.6">
                      1. {t("settings.extensionStep1", { url: extManageUrl })}
                    </Text>
                    <Text fontSize="12px" color={subTextColor} lineHeight="1.6">
                      2. {t("settings.extensionStep2")}
                    </Text>
                    <Text fontSize="12px" color={subTextColor} lineHeight="1.6">
                      3. {t("settings.extensionStep3")}
                    </Text>
                  </VStack>
                </Box>

                <Text fontSize="12px" color={warnColor} lineHeight="1.7">
                  {t("settings.extensionManualNote")}
                </Text>
              </VStack>
            ) : null}
          </ModalBody>
          <ModalFooter gap={2}>
            <Button
              className="ldt-button"
              size="sm"
              variant="ghost"
              color={subTextColor}
              onClick={() => setExtOpen(false)}
            >
              {t("settings.extensionClose")}
            </Button>
            {extError ? (
              <Button
                className="ldt-button"
                size="sm"
                isLoading={extInstalling}
                onClick={() => void handleInstallExtension()}
              >
                {t("settings.extensionRetry")}
              </Button>
            ) : null}
          </ModalFooter>
        </ModalContent>
      </Modal>
    </>
  );
}
