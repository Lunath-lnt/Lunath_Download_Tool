"use client";

import {
  Box,
  Button,
  Flex,
  HStack,
  Image,
  Modal,
  ModalBody,
  ModalContent,
  ModalFooter,
  ModalHeader,
  ModalOverlay,
  Text,
  VStack,
  useColorModeValue,
  useToast,
} from "@chakra-ui/react";
import { invoke } from "@tauri-apps/api/core";
import {
  BookOpenCheck,
  CircleAlert,
  Copy,
  ExternalLink,
  FolderOpen,
} from "lucide-react";
import { useCallback, useState } from "react";
import { useTranslation } from "react-i18next";
import { explainErrorText } from "@/lib/error-explain";

// 教程截图：随前端一起打包内嵌进 exe，不依赖外部文件
import imgAddress from "@/assets/tutorial/01-address.png";
import imgUnpacked from "@/assets/tutorial/02-load-unpacked.png";
import imgSelect from "@/assets/tutorial/03-select-folder.png";

/**
 * 浏览器扩展安装教程（弹层）。
 *
 * 收敛在设置页「安装教程」按钮之后，点开才展开；不常驻任何页面。
 * 弹层内提供：一键准备（解压到程序目录深层文件夹 + 复制路径）、
 * 可复制的扩展管理页地址框（不自动打开浏览器，v1.2.0 移除不可靠的自动跳转）、释放教程到桌面。
 */
export function ExtensionGuideModal({ isOpen, onClose }: { isOpen: boolean; onClose: () => void }) {
  const { t } = useTranslation();
  const toast = useToast();
  const [busy, setBusy] = useState(false);
  const [extDir, setExtDir] = useState("");
  const [guideDir, setGuideDir] = useState("");

  const titleColor = useColorModeValue("gray.800", "#f2f4f8");
  const subTextColor = useColorModeValue("gray.500", "gray.400");
  const cardBg = useColorModeValue("gray.50", "rgba(255,255,255,0.04)");
  const cardBorder = useColorModeValue("gray.200", "rgba(255,255,255,0.10)");
  const warnBg = useColorModeValue("orange.50", "rgba(255,170,60,0.10)");
  const warnBorder = useColorModeValue("orange.200", "rgba(255,170,60,0.35)");
  const warnColor = useColorModeValue("orange.700", "orange.200");
  const pathBg = useColorModeValue("gray.800", "rgba(0,0,0,0.55)");
  const stepBg = useColorModeValue("blue.500", "blue.400");

  /** 一键准备：解压 → 复制路径（不打开文件夹）。 */
  const prepare = useCallback(async () => {
    if (busy) return;
    setBusy(true);
    try {
      const r = await invoke<{ ok: boolean; dir: string }>("extension_prepare_manual");
      setExtDir(r.dir);
      try {
        const { writeText } = await import("@tauri-apps/plugin-clipboard-manager");
        await writeText(r.dir);
      } catch (e) {
        console.error("复制路径失败:", e);
      }
      toast({
        id: "ldt-ext-manual",
        title: t("settings.guidePrepared"),
        description: r.dir,
        status: "success",
        duration: 4000,
        isClosable: true,
        containerStyle: { maxW: "380px" },
      });
    } catch (e) {
      toast({
        id: "ldt-ext-manual",
        title: explainErrorText(e),
        status: "error",
        duration: 4500,
        isClosable: true,
        containerStyle: { maxW: "380px" },
      });
    } finally {
      setBusy(false);
    }
  }, [busy, t, toast]);


  /** 把内置教程释放到桌面（纯文件，无压缩包）。 */
  const exportGuide = useCallback(async () => {
    try {
      const dir = extDir || (await invoke<{ ok: boolean; dir: string }>("extension_prepare_manual")).dir;
      const g = await invoke<{ dir: string }>("extension_guide_export", { extDir: dir });
      setGuideDir(g.dir);
      toast({
        id: "ldt-ext-guide",
        title: t("settings.guidePrepared"),
        description: g.dir,
        status: "success",
        duration: 4000,
        isClosable: true,
        containerStyle: { maxW: "380px" },
      });
    } catch (e) {
      toast({
        id: "ldt-ext-guide",
        title: explainErrorText(e),
        status: "error",
        duration: 4500,
        isClosable: true,
        containerStyle: { maxW: "380px" },
      });
    }
  }, [extDir, t, toast]);

  const openGuideFolder = useCallback(async () => {
    if (!guideDir) return;
    try {
      await invoke("guide_open_folder", { dir: guideDir });
    } catch (e) {
      toast({
        id: "ldt-ext-guide",
        title: explainErrorText(e),
        status: "error",
        duration: 4000,
        isClosable: true,
        containerStyle: { maxW: "380px" },
      });
    }
  }, [guideDir, toast]);

  const Step = ({ n, title, children }: { n: number; title: string; children: React.ReactNode }) => (
    <Box bg={cardBg} border="1px solid" borderColor={cardBorder} borderRadius="10px" p={4}>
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
    <Modal isOpen={isOpen} onClose={onClose} isCentered size="2xl" scrollBehavior="inside">
      <ModalOverlay bg="rgba(0,0,0,0.55)" />
      <ModalContent className="ldt-modal" borderRadius="12px" maxW="min(880px, 92vw)">
        <ModalHeader fontSize="16px" fontWeight="600" color={titleColor} pb={2}>
          <HStack spacing={2}>
            <BookOpenCheck size={18} />
            <Text>{t("settings.guideTitle")}</Text>
          </HStack>
        </ModalHeader>
        <ModalBody pt={0}>
          <Text fontSize="12.5px" color={subTextColor} lineHeight="1.7" mb={3}>
            {t("settings.guideIntro")}
          </Text>

          <Flex gap={2} wrap="wrap" mb={3}>
            <Button
              className="ldt-button"
              size="sm"
              colorScheme="blue"
              leftIcon={<Copy size={14} />}
              isLoading={busy}
              loadingText={t("settings.guidePrepping")}
              onClick={() => void prepare()}
            >
              {t("settings.guidePrepBtn")}
            </Button>
            <Button
              className="ldt-button"
              size="sm"
              variant="ghost"
              leftIcon={<FolderOpen size={14} />}
              onClick={() => void exportGuide()}
            >
              {t("settings.guideExportDesktop")}
            </Button>
            {guideDir && (
              <Button className="ldt-button" size="sm" variant="ghost" onClick={() => void openGuideFolder()}>
                {t("settings.guideOpenFolder")}
              </Button>
            )}
          </Flex>

          {extDir && (
            <Box bg={pathBg} color="white" px={3} py={2} borderRadius="8px" fontFamily="Consolas, monospace" fontSize="12px" mb={3} wordBreak="break-all">
              {extDir}
            </Box>
          )}

          <VStack spacing={3} align="stretch">
            <Step n={1} title={t("settings.guideStep1")}>
              <Text fontSize="12.5px" color={subTextColor} lineHeight="1.7" mb={2}>
                {t("settings.guideStep1Desc")}
              </Text>
              <HStack spacing={2} mb={2} align="center">
                <Box flex="1" bg={pathBg} color="white" px={3} py={2} borderRadius="8px" fontFamily="Consolas, monospace" fontSize="13px" wordBreak="break-all">
                  edge://extensions/
                </Box>
                <Button
                  className="ldt-button"
                  size="sm"
                  variant="outline"
                  leftIcon={<Copy size={13} />}
                  flexShrink={0}
                  onClick={async () => {
                    try {
                      const { writeText } = await import("@tauri-apps/plugin-clipboard-manager");
                      await writeText("edge://extensions/");
                      toast({ id: "ldt-ext-guide", title: t("settings.extUrlCopied"), status: "success", duration: 1800, isClosable: true, containerStyle: { maxW: "380px" } });
                    } catch (e) {
                      toast({ id: "ldt-ext-guide", title: explainErrorText(e), status: "error", duration: 2500, isClosable: true, containerStyle: { maxW: "380px" } });
                    }
                  }}
                >
                  {t("settings.extUrlCopy")}
                </Button>
              </HStack>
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
                  <CircleAlert size={15} color={warnColor} style={{ marginTop: 2, flexShrink: 0 }} />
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
        </ModalBody>
        <ModalFooter gap={2}>
          <Button className="ldt-button" size="sm" variant="ghost" onClick={onClose}>
            {t("settings.guideClose")}
          </Button>
        </ModalFooter>
      </ModalContent>
    </Modal>
  );
}
