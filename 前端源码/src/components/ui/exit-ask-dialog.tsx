"use client";

import {
  Button,
  Modal,
  ModalBody,
  ModalContent,
  ModalFooter,
  ModalHeader,
  ModalOverlay,
  Text,
  useColorModeValue,
  useToast,
} from "@chakra-ui/react";
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { useCallback, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { explainErrorText } from "@/lib/error-explain";

/**
 * 退出询问弹窗。
 *
 * 后端在「退出行为 = 每次询问」且用户点了窗口关闭按钮时发出 ldt:ask-exit
 * （无 payload）。这里弹一个不可点遮罩关闭的 Modal，让用户二选一：
 * - 关闭程序  -> resolve_exit_choice { action: "close" }
 * - 最小化到托盘 -> resolve_exit_choice { action: "tray" }
 * - 取消      -> 只关掉 Modal，窗口不动（用户改主意了）
 *
 * 选择权在后端：这里只上报意图，不自己关窗口，避免和标题栏关闭逻辑打架。
 */
export function ExitAskDialog() {
  const { t } = useTranslation();
  const toast = useToast();
  const [open, setOpen] = useState(false);
  const [busy, setBusy] = useState(false);

  const titleColor = useColorModeValue("gray.800", "#f2f4f8");
  const subTextColor = useColorModeValue("gray.500", "gray.400");

  useEffect(() => {
    let unlisten: UnlistenFn | null = null;
    let cancelled = false;

    listen("ldt:ask-exit", () => setOpen(true))
      .then((fn) => {
        // 监听注册期间组件已卸载：立刻补卸载，避免事件泄漏
        if (cancelled) {
          fn();
          return;
        }
        unlisten = fn;
      })
      .catch((e) => console.error("监听 ldt:ask-exit 失败:", e));

    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, []);

  const choose = useCallback(
    async (action: "close" | "tray") => {
      if (busy) return;
      setBusy(true);
      try {
        await invoke("resolve_exit_choice", { action });
        setOpen(false);
      } catch (e) {
        toast({ id: "ldt-exit",  title: explainErrorText(e), status: "error", duration: 4000, isClosable: true });
      } finally {
        setBusy(false);
      }
    },
    [busy, toast]
  );

  // 取消：只关 Modal，窗口不关（后端会撤销本次关闭请求）
  const handleCancel = useCallback(() => setOpen(false), []);

  return (
    <Modal
      isOpen={open}
      onClose={handleCancel}
      isCentered
      size="md"
      closeOnOverlayClick={false}
      motionPreset="slideInBottom"
    >
      <ModalOverlay bg="rgba(0,0,0,0.55)" />
      <ModalContent className="ldt-modal" borderRadius="12px">
        <ModalHeader fontSize="16px" fontWeight="600" color={titleColor}>
          {t("exitAsk.title")}
        </ModalHeader>
        <ModalBody>
          <Text fontSize="13px" color={subTextColor} lineHeight="1.7">
            {t("exitAsk.body")}
          </Text>
        </ModalBody>
        <ModalFooter gap={2}>
          <Button
            className="ldt-button"
            size="sm"
            colorScheme="red"
            variant="solid"
            isLoading={busy}
            onClick={() => void choose("close")}
          >
            {t("exitAsk.close")}
          </Button>
          <Button
            className="ldt-button"
            size="sm"
            variant="solid"
            isLoading={busy}
            onClick={() => void choose("tray")}
          >
            {t("exitAsk.tray")}
          </Button>
          <Button
            className="ldt-button"
            size="sm"
            variant="ghost"
            color={subTextColor}
            isDisabled={busy}
            onClick={handleCancel}
          >
            {t("exitAsk.cancel")}
          </Button>
        </ModalFooter>
      </ModalContent>
    </Modal>
  );
}

export default ExitAskDialog;
