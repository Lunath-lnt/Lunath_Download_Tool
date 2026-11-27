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

/** 弹窗模式：ask = 每次询问；trayHint = 「最小化到托盘」的首次说明 */
type AskMode = "ask" | "trayHint";

/** 与后端 main_window.rs 里「询问超时」的秒数保持一致 */
const EXIT_ASK_TIMEOUT_MS = 8000;

/**
 * 退出询问弹窗。
 *
 * 后端在用户点了窗口关闭按钮时发出 `ldt:ask-exit`，payload `{ mode, gen }`：
 * - `ask`：「退出行为 = 每次询问」，弹一个不可点遮罩关闭的 Modal，让用户三选一：
 *   - 关闭程序    -> resolve_exit_choice { action: "close", gen }
 *   - 最小化到托盘 -> resolve_exit_choice { action: "tray", gen }
 *   - 取消        -> 只关掉 Modal，窗口不动（用户改主意了）
 * - `trayHint`：设置已经是「最小化到托盘」，第一次点关闭时先把「程序不会退出、
 *   图标在任务栏右下角的通知区域」讲清楚，按钮相同。
 *
 * `gen` 是这一次询问的序号，原样带回后端：后端 8 秒没等到回答就自己收尾
 * （窗口藏到托盘并发出 `ldt:exit-ask-closed`），之后再点到的旧对话框属于过期回答，
 * 后端按序号直接忽略，不会把用户从托盘唤回后的一次误点当成「关闭程序」。
 *
 * 选择权在后端：这里只上报意图，不自己关窗口，避免和标题栏关闭逻辑打架。
 */
export function ExitAskDialog() {
  const { t } = useTranslation();
  const toast = useToast();
  const [open, setOpen] = useState(false);
  const [mode, setMode] = useState<AskMode>("ask");
  const [gen, setGen] = useState(0);
  const [busy, setBusy] = useState(false);

  const titleColor = useColorModeValue("gray.800", "#f2f4f8");
  const subTextColor = useColorModeValue("gray.500", "gray.400");

  useEffect(() => {
    let unlistenAsk: UnlistenFn | null = null;
    let unlistenClosed: UnlistenFn | null = null;
    let cancelled = false;

    listen<{ mode?: string; gen?: number } | null>("ldt:ask-exit", (event) => {
      setMode(event.payload?.mode === "tray-hint" ? "trayHint" : "ask");
      setGen(Number(event.payload?.gen) || 0);
      setOpen(true);
    })
      .then((fn) => {
        // 监听注册期间组件已卸载：立刻补卸载，避免事件泄漏
        if (cancelled) {
          fn();
          return;
        }
        unlistenAsk = fn;
      })
      .catch((e) => console.error("监听 ldt:ask-exit 失败:", e));

    // 后端超时收尾：对话框必须跟着收起。旧实现只把窗口藏进托盘，对话框还挂在页面上，
    // 用户从托盘唤回窗口时会看到一个过期的询问框。
    listen("ldt:exit-ask-closed", () => {
      setOpen(false);
      setBusy(false);
    })
      .then((fn) => {
        if (cancelled) {
          fn();
          return;
        }
        unlistenClosed = fn;
      })
      .catch((e) => console.error("监听 ldt:exit-ask-closed 失败:", e));

    return () => {
      cancelled = true;
      unlistenAsk?.();
      unlistenClosed?.();
    };
  }, []);

  // 自保：后端 8 秒超时。万一那条收起事件没送到，前端到点也自己收。
  useEffect(() => {
    if (!open) return;
    const timer = window.setTimeout(() => setOpen(false), EXIT_ASK_TIMEOUT_MS + 1000);
    return () => window.clearTimeout(timer);
  }, [open, gen]);

  const choose = useCallback(
    async (action: "close" | "tray" | "cancel") => {
      if (busy) return;
      setBusy(true);
      try {
        await invoke("resolve_exit_choice", { action, gen });
        setOpen(false);
      } catch (e) {
        toast({ id: "ldt-exit",  title: explainErrorText(e), status: "error", duration: 4000, isClosable: true });
      } finally {
        setBusy(false);
      }
    },
    [busy, gen, toast]
  );

  const handleCancel = useCallback(() => void choose("cancel"), [choose]);

  const hint = mode === "trayHint";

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
          {hint ? t("exitAsk.trayHintTitle") : t("exitAsk.title")}
        </ModalHeader>
        <ModalBody>
          <Text fontSize="13px" color={subTextColor} lineHeight="1.7">
            {hint ? t("exitAsk.trayHintBody") : t("exitAsk.body")}
          </Text>
          {hint && (
            <Text fontSize="12.5px" color={subTextColor} lineHeight="1.7" mt={2}>
              {t("exitAsk.trayHintOnce")}
            </Text>
          )}
        </ModalBody>
        <ModalFooter gap={2}>
          {hint ? (
            <>
              {/* 按钮层级：主操作是蓝色实心（与设置页主按钮同色），「关闭程序」是
                  红色描边的次要项。旧版主操作用了默认灰色实心，反而比红描边更不显眼。 */}
              <Button
                className="ldt-button"
                size="sm"
                colorScheme="blue"
                variant="solid"
                isLoading={busy}
                onClick={() => void choose("tray")}
              >
                {t("exitAsk.tray")}
              </Button>
              <Button
                className="ldt-button"
                size="sm"
                colorScheme="red"
                variant="outline"
                isDisabled={busy}
                onClick={() => void choose("close")}
              >
                {t("exitAsk.close")}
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
            </>
          ) : (
            <>
              <Button
                className="ldt-button"
                size="sm"
                colorScheme="red"
                variant="outline"
                isDisabled={busy}
                onClick={() => void choose("close")}
              >
                {t("exitAsk.close")}
              </Button>
              <Button
                className="ldt-button"
                size="sm"
                colorScheme="blue"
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
            </>
          )}
        </ModalFooter>
      </ModalContent>
    </Modal>
  );
}

export default ExitAskDialog;
