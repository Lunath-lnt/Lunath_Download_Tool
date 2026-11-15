"use client";

import {
  Box,
  Button,
  Flex,
  HStack,
  Switch,
  Text,
  VStack,
  useColorModeValue,
  useToast,
} from "@chakra-ui/react";
import { invoke } from "@tauri-apps/api/core";
import { useCallback, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { Panel } from "@/components/ui/panel";
import { CustomSelect } from "@/components/special/custom-select";
import { useThemeMode } from "@/contexts/theme-mode-context";
import {
  SPEED_LIMIT_OPTIONS,
  applySpeedLimitOnStartup,
  loadSpeedLimit,
  saveSpeedLimit,
} from "@/lib/speed-limit";

/**
 * 设置页。
 *
 * 三组必含项：
 * 1. 开机自启动（可单独开「静默自启动」——启动后不弹主窗口）
 * 2. 下载后不关闭窗口
 * 3. 界面语言（跟随系统 / 简体中文 / English）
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

  const textColor = useColorModeValue("gray.800", "#f2f4f8");
  const subTextColor = useColorModeValue("gray.500", "gray.400");
  const divider = useColorModeValue("gray.200", "rgba(255,255,255,0.10)");

  useEffect(() => {
    (async () => {
      try {
        const [a, s, k, l] = await Promise.all([
          invoke<boolean>("get_autostart"),
          invoke<boolean>("get_autostart_silent"),
          invoke<boolean>("get_keep_open_after_download"),
          invoke<string>("get_ui_language"),
        ]);
        setAutostart(a);
        setSilent(s);
        setKeepOpen(k);
        setLang(l === "en" ? "en" : "zh");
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
        toast({ title: String(e), status: "error", duration: 3500, isClosable: true });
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
        toast({ title: String(e), status: "error", duration: 3000, isClosable: true });
      }
    },
    [toast]
  );

  /** 全局限速：写盘 + 立刻推给引擎 */
  const applySpeedLimit = useCallback(
    async (bps: number) => {
      setSpeedLimit(bps);
      await saveSpeedLimit(bps);
    },
    []
  );

  const applyLanguage = useCallback(
    async (next: "zh" | "en") => {
      try {
        await invoke("set_ui_language", { lang: next });
        setLang(next);
        // 主题模式与界面语言是两件事：语言只改文案，不动配色。
        const { default: i18n } = await import("@/lib/i18n");
        await i18n.changeLanguage(next);
      } catch (e) {
        toast({ title: String(e), status: "error", duration: 3000, isClosable: true });
      }
    },
    [toast]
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

  return (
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
            {langOptions.map((opt) => {
              const selected = lang === opt.id;
              return (
                <Button
                  key={opt.id}
                  className="ldt-button"
                  size="sm"
                  variant={selected ? "solid" : "outline"}
                  borderColor={divider}
                  bg={selected ? undefined : "transparent"}
                  color={selected ? undefined : subTextColor}
                  onClick={() => void applyLanguage(opt.id)}
                >
                  {opt.label}
                </Button>
              );
            })}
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
  );
}
