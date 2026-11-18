"use client";

import {
  Box,
  Button,
  Center,
  Flex,
  HStack,
  Image,
  Text,
  VStack,
  useColorModeValue,
  useToast,
} from "@chakra-ui/react";
import { invoke } from "@tauri-apps/api/core";
import {
  BookOpenCheck,
  CheckCircle2,
  CircleAlert,
  CircleDashed,
  Copy,
  ExternalLink,
  FolderOpen,
  Loader2,
} from "lucide-react";
import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { useNavigate } from "react-router-dom";
import { store } from "@/lib/store";
import { explainErrorText } from "@/lib/error-explain";

// 教程截图：随前端一起打包，直接内嵌进 exe（不依赖任何外部文件）
import imgAddress from "@/assets/tutorial/01-address.png";
import imgUnpacked from "@/assets/tutorial/02-load-unpacked.png";
import imgSelect from "@/assets/tutorial/03-select-folder.png";

type StepState = "pending" | "running" | "done" | "error";

/**
 * 浏览器扩展安装向导（单独页面，启动自动执行）。
 *
 * 用户要求的启动流程：打开这个页面就自动
 *   ① 把内置扩展解压到文档目录（深、用户可见）
 *   ② 把扩展文件夹本身路径复制到剪贴板
 *   ③ 打开浏览器扩展管理页（edge://extensions/）
 * 然后按页面上的图文教程（内嵌截图）在浏览器里点两下完成「加载解压缩的扩展」。
 *
 * 页面在引导未完成（settings.json 的 ext_guide_done 不为 true）时由启动流程自动打开；
 * 扩展心跳连上或用户点「完成」后不再自动弹出。静默自启动（窗口不显示）时流程等窗口真正
 * 可见再执行，避免开机时突然拉起浏览器。
 */
export default function ExtGuidePage() {
  const { t } = useTranslation();
  const toast = useToast();
  const navigate = useNavigate();

  const [extract, setExtract] = useState<StepState>("pending");
  const [copy, setCopy] = useState<StepState>("pending");
  const [open, setOpen] = useState<StepState>("pending");
  const [extDir, setExtDir] = useState("");
  const [guideDir, setGuideDir] = useState("");
  const [connected, setConnected] = useState(false);
  const startedRef = useRef(false);

  const titleColor = useColorModeValue("gray.800", "#f2f4f8");
  const subTextColor = useColorModeValue("gray.500", "gray.400");
  const cardBg = useColorModeValue("white", "rgba(26,28,34,0.92)");
  const cardBorder = useColorModeValue("gray.200", "rgba(255,255,255,0.12)");
  const okColor = useColorModeValue("green.500", "green.300");
  const errColor = useColorModeValue("red.500", "red.300");
  // lucide 图标只认真实 CSS 颜色，Chakra 色值 token 会导致不绘制
  const iconOk = useColorModeValue("#2f855a", "#68d391");
  const iconErr = useColorModeValue("#c53030", "#fc8181");
  const iconMuted = useColorModeValue("#718096", "#a0aec0");
  const iconAccent = useColorModeValue("#2b6cb0", "#63b3ed");
  const iconWarn = useColorModeValue("#c05621", "#f6ad55");
  const warnBg = useColorModeValue("orange.50", "rgba(255,170,60,0.10)");
  const warnBorder = useColorModeValue("orange.200", "rgba(255,170,60,0.35)");
  const warnColor = useColorModeValue("orange.700", "orange.200");
  const okBg = useColorModeValue("green.50", "rgba(72,187,120,0.10)");
  const okBorder = useColorModeValue("green.200", "rgba(72,187,120,0.35)");
  const pathBg = useColorModeValue("gray.800", "rgba(0,0,0,0.55)");
  const stepBg = useColorModeValue("blue.500", "blue.400");

  /** 自动流程：解压 → 复制路径 → 打开扩展页。 */
  const runFlow = useCallback(async () => {
    // ① 解压扩展到程序目录的深层文件夹
    setExtract("running");
    let dir = "";
    try {
      const r = await invoke<{ ok: boolean; dir: string }>("extension_prepare_manual");
      dir = r.dir;
      setExtDir(dir);
      setExtract("done");
    } catch (e) {
      console.error("解压扩展失败:", e);
      setExtract("error");
      toast({ title: explainErrorText(e), status: "error", duration: 5000, isClosable: true });
      return;
    }
    // 打开文件夹确保用户可见（深层目录也要让人一眼看到）
    try {
      await invoke("guide_open_folder", { dir });
    } catch (e) {
      console.error("打开扩展文件夹失败:", e);
    }
    // ② 复制文件夹本身路径
    setCopy("running");
    try {
      const { writeText } = await import("@tauri-apps/plugin-clipboard-manager");
      await writeText(dir);
      setCopy("done");
    } catch (e) {
      console.error("复制路径失败:", e);
      setCopy("error");
    }
    // ③ 打开浏览器扩展管理页
    setOpen("running");
    try {
      await invoke("extension_open_manager");
      setOpen("done");
    } catch (e) {
      console.error("打开扩展页失败:", e);
      setOpen("error");
      toast({
        title: explainErrorText(e),
        description: "edge://extensions/",
        status: "warning",
        duration: 7000,
        isClosable: true,
      });
    }
  }, [toast]);

  // 窗口真正可见后才执行（静默自启动时不突然拉起浏览器）
  useEffect(() => {
    const start = () => {
      if (startedRef.current) return;
      if (document.visibilityState !== "visible") return;
      startedRef.current = true;
      void runFlow();
    };
    start();
    document.addEventListener("visibilitychange", start);
    return () => document.removeEventListener("visibilitychange", start);
  }, [runFlow]);

  // 扩展连上后：提示 + 标记引导完成（Rust 心跳已写 settings，这里兜底并驱动 UI）
  useEffect(() => {
    const timer = window.setInterval(async () => {
      try {
        const s = await invoke<{ ping_age_sec: number }>("extension_status");
        if (s.ping_age_sec >= 0 && s.ping_age_sec < 120) {
          setConnected(true);
          await store.set("ext_guide_done", true);
          await store.save();
        }
      } catch {
        /* 忽略瞬时错误 */
      }
    }, 5000);
    return () => window.clearInterval(timer);
  }, []);

  /** 手动重试单步。 */
  const retryCopy = useCallback(async () => {
    const dir = extDir || (await invoke<{ dir: string }>("extension_prepare_manual")).dir;
    try {
      const { writeText } = await import("@tauri-apps/plugin-clipboard-manager");
      await writeText(dir);
      setCopy("done");
      toast({ title: t("settings.guidePrepared"), status: "success", duration: 2500, isClosable: true });
    } catch (e) {
      toast({ title: explainErrorText(e), status: "error", duration: 4000, isClosable: true });
    }
  }, [extDir, t, toast]);

  const retryOpen = useCallback(async () => {
    setOpen("running");
    try {
      await invoke("extension_open_manager");
      setOpen("done");
    } catch (e) {
      setOpen("error");
      toast({ title: explainErrorText(e), status: "error", duration: 5000, isClosable: true });
    }
  }, [toast]);

  /** 把内置教程释放到桌面（图文教程.html + 截图，纯文件无压缩包）。 */
  const exportGuide = useCallback(async () => {
    try {
      const dir = extDir || (await invoke<{ dir: string }>("extension_prepare_manual")).dir;
      const g = await invoke<{ dir: string }>("extension_guide_export", { extDir: dir });
      setGuideDir(g.dir);
      toast({ title: t("settings.guidePrepared"), description: g.dir, status: "success", duration: 4000, isClosable: true });
    } catch (e) {
      toast({ title: explainErrorText(e), status: "error", duration: 4500, isClosable: true });
    }
  }, [extDir, t, toast]);

  const openGuideFolder = useCallback(async () => {
    if (!guideDir) return;
    try {
      await invoke("guide_open_folder", { dir: guideDir });
    } catch (e) {
      toast({ title: explainErrorText(e), status: "error", duration: 4000, isClosable: true });
    }
  }, [guideDir, toast]);

  /** 完成：标记引导完成并进入下载器。 */
  const finish = useCallback(async () => {
    try {
      await store.set("ext_guide_done", true);
      await store.save();
    } catch (e) {
      console.error("写引导完成标记失败:", e);
    }
    navigate("/", { replace: true });
  }, [navigate]);

  const StepIcon = ({ state }: { state: StepState }) => {
    if (state === "done") return <CheckCircle2 size={18} color={iconOk} />;
    if (state === "running") return <Loader2 size={18} className="ldt-spin" />;
    if (state === "error") return <CircleAlert size={18} color={iconErr} />;
    return <CircleDashed size={18} color={iconMuted} />;
  };

  const stateText = (s: StepState) =>
    s === "done"
      ? t("settings.guideAutoDone")
      : s === "running"
        ? t("settings.guideAutoRunning")
        : s === "error"
          ? t("settings.guideAutoFailed")
          : t("settings.guideAutoPending");

  const Step = ({ n, title, children }: { n: number; title: string; children: ReactNode }) => (
    <Box bg={cardBg} border="1px solid" borderColor={cardBorder} borderRadius="12px" p={4}>
      <HStack spacing={2} mb={2} align="center">
        <Flex
          w="26px"
          h="26px"
          borderRadius="50%"
          bg={stepBg}
          color="white"
          align="center"
          justify="center"
          fontSize="13px"
          fontWeight="700"
          flexShrink={0}
        >
          {n}
        </Flex>
        <Text fontSize="14px" fontWeight="600" color={titleColor}>
          {title}
        </Text>
      </HStack>
      {children}
    </Box>
  );

  return (
    <Box maxW="880px" mx="auto">
      <HStack spacing={2} mb={1}>
        <BookOpenCheck size={18} color={iconAccent} />
        <Text fontSize="19px" fontWeight="700" color={titleColor}>
          {t("settings.guideTitle")}
        </Text>
      </HStack>
      <Text fontSize="12.5px" color={subTextColor} lineHeight="1.7" mb={4}>
        {t("settings.guideIntro")}
      </Text>

      {connected && (
        <Box bg={okBg} border="1px solid" borderColor={okBorder} borderRadius="12px" px={4} py={3} mb={4}>
          <Text fontSize="13px" fontWeight="600" color={okColor}>
            {t("settings.guideConnected")}
          </Text>
        </Box>
      )}

      {/* 自动流程区：启动即自动执行三步 */}
      <Box bg={cardBg} border="1px solid" borderColor={cardBorder} borderRadius="12px" p={4} mb={4}>
        <Text fontSize="13.5px" fontWeight="600" color={titleColor} mb={3}>
          {t("settings.guideAutoTitle")}
        </Text>
        <VStack align="stretch" spacing={2}>
          <HStack spacing={3}>
            <StepIcon state={extract} />
            <Text fontSize="13px" color={titleColor} flex={1}>
              {t("settings.guideAutoStep1")}
            </Text>
            <Text fontSize="11.5px" color={extract === "error" ? errColor : subTextColor}>
              {stateText(extract)}
            </Text>
          </HStack>
          <HStack spacing={3}>
            <StepIcon state={copy} />
            <Text fontSize="13px" color={titleColor} flex={1}>
              {t("settings.guideAutoStep2")}
            </Text>
            <Text fontSize="11.5px" color={copy === "error" ? errColor : subTextColor}>
              {stateText(copy)}
            </Text>
          </HStack>
          <HStack spacing={3}>
            <StepIcon state={open} />
            <Text fontSize="13px" color={titleColor} flex={1}>
              {t("settings.guideAutoStep3")}
            </Text>
            <Text fontSize="11.5px" color={open === "error" ? errColor : subTextColor}>
              {stateText(open)}
            </Text>
          </HStack>
        </VStack>

        {extDir && (
          <Box bg={pathBg} color="white" px={3} py={2} borderRadius="8px" fontFamily="Consolas, monospace" fontSize="12px" mt={3} wordBreak="break-all">
            {extDir}
          </Box>
        )}

        <Flex gap={2} wrap="wrap" mt={3}>
          <Button className="ldt-button" size="sm" variant="outline" leftIcon={<Copy size={14} />} onClick={() => void retryCopy()}>
            {t("settings.guideRetryCopy")}
          </Button>
          <Button className="ldt-button" size="sm" variant="outline" leftIcon={<ExternalLink size={14} />} onClick={() => void retryOpen()}>
            {t("settings.guideOpenManager")}
          </Button>
          <Button className="ldt-button" size="sm" variant="ghost" leftIcon={<FolderOpen size={14} />} onClick={() => void exportGuide()}>
            {t("settings.guideExportDesktop")}
          </Button>
          {guideDir && (
            <Button className="ldt-button" size="sm" variant="ghost" onClick={() => void openGuideFolder()}>
              {t("settings.guideOpenFolder")}
            </Button>
          )}
        </Flex>
      </Box>

      <VStack spacing={3} align="stretch">
        <Step n={1} title={t("settings.guideStep1")}>
          <Text fontSize="12.5px" color={subTextColor} lineHeight="1.7" mb={2}>
            {t("settings.guideStep1Desc")}
          </Text>
          <Box bg={pathBg} color="white" px={3} py={2} borderRadius="8px" fontFamily="Consolas, monospace" fontSize="13px" mb={2}>
            edge://extensions/
          </Box>
          <Image src={imgAddress} alt="edge://extensions/" borderRadius="8px" border="1px solid" borderColor={cardBorder} w="100%" />
        </Step>

        <Step n={2} title={t("settings.guideStep2")}>
          <Text fontSize="12.5px" color={subTextColor} lineHeight="1.7" mb={2}>
            {t("settings.guideStep2Desc")}
          </Text>
          <Image src={imgUnpacked} alt="加载解压缩的扩展" borderRadius="8px" border="1px solid" borderColor={cardBorder} w="100%" />
        </Step>

        <Step n={3} title={t("settings.guideStep3")}>
          <Text fontSize="12.5px" color={subTextColor} lineHeight="1.7" mb={2}>
            {t("settings.guideStep3Desc")}
          </Text>
          {extDir ? (
            <Box bg={pathBg} color="white" px={3} py={2} borderRadius="8px" fontFamily="Consolas, monospace" fontSize="12px" mb={2} wordBreak="break-all">
              {extDir}
            </Box>
          ) : (
            <Box bg={warnBg} border="1px solid" borderColor={warnBorder} color={warnColor} px={3} py={2} borderRadius="8px" fontSize="12px" mb={2}>
              {t("settings.guideStep3NoPath")}
            </Box>
          )}
          <Box bg={warnBg} border="1px solid" borderColor={warnBorder} borderRadius="8px" p={3} mb={2}>
            <HStack spacing={2} align="flex-start">
              <CircleAlert size={15} color={iconWarn} style={{ marginTop: 2, flexShrink: 0 }} />
              <Text fontSize="12px" color={warnColor} lineHeight="1.7">
                {t("settings.guideStep3Warn")}
              </Text>
            </HStack>
          </Box>
          <Image src={imgSelect} alt="选择扩展文件夹" borderRadius="8px" border="1px solid" borderColor={cardBorder} w="100%" />
        </Step>

        <Step n={4} title={t("settings.guideStep4")}>
          <Text fontSize="12.5px" color={subTextColor} lineHeight="1.7" whiteSpace="pre-line">
            {t("settings.guideStep4Desc")}
          </Text>
        </Step>

        <Step n={5} title={t("settings.guideStep5")}>
          <Text fontSize="12.5px" color={subTextColor} lineHeight="1.7" whiteSpace="pre-line">
            {t("settings.guideStep5Desc")}
          </Text>
        </Step>
      </VStack>

      <Center mt={6} mb={2}>
        <Button className="ldt-button" size="md" colorScheme="blue" px={8} onClick={() => void finish()}>
          {t("settings.guideFinishBtn")}
        </Button>
      </Center>
    </Box>
  );
}
