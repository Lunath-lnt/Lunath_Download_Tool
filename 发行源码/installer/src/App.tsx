import {
  Box,
  Button,
  Flex,
  HStack,
  IconButton,
  Input,
  Progress,
  Text,
  VStack,
  useToast,
} from "@chakra-ui/react";
import { invoke } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { useCallback, useEffect, useState } from "react";
import { LuFolder, LuX, LuCheck, LuDownload, LuTrash } from "react-icons/lu";

type Stage = "install" | "uninstall" | "done";

interface InstallResult {
  success: boolean;
  install_dir: string;
  message: string;
}

export default function App() {
  const toast = useToast();
  const [stage, setStage] = useState<Stage>("install");
  const [dir, setDir] = useState("");
  const [busy, setBusy] = useState(false);
  const [progress, setProgress] = useState(0);
  const [message, setMessage] = useState("");

  // 启动时问后端：默认安装目录 + 当前是不是卸载模式
  useEffect(() => {
    (async () => {
      try {
        const isUninstall = await invoke<boolean>("is_uninstall_mode");
        const current = await invoke<string>("current_install_dir");
        setDir(current);
        if (isUninstall) setStage("uninstall");
      } catch (e) {
        console.error("读取安装信息失败:", e);
      }
    })();
  }, []);

  const pickDir = async () => {
    const picked = await openDialog({ directory: true, multiple: false, defaultPath: dir })
      .catch(() => null);
    if (typeof picked === "string" && picked.trim()) setDir(picked);
  };

  const handleInstall = useCallback(async () => {
    if (!dir.trim() || busy) return;
    setBusy(true);
    setMessage("");
    setProgress(15);
    try {
      // 稍微分几步推进度条，让用户看到程序在动（安装本身很快）
      const tick = setInterval(() => setProgress((p) => Math.min(p + 8, 88)), 180);
      const res = await invoke<InstallResult>("do_install", { installDir: dir });
      clearInterval(tick);
      setProgress(100);
      if (res.success) {
        setMessage(res.message);
        setStage("done");
        toast({ title: "安装完成", status: "success", duration: 2200, isClosable: true });
      } else {
        setProgress(0);
        toast({ title: res.message, status: "error", duration: 4000, isClosable: true });
      }
    } catch (e) {
      setProgress(0);
      toast({ title: String(e), status: "error", duration: 4000, isClosable: true });
    } finally {
      setBusy(false);
    }
  }, [dir, busy, toast]);

  const handleUninstall = useCallback(async () => {
    if (busy) return;
    setBusy(true);
    setProgress(20);
    try {
      await invoke("do_uninstall", { installDir: dir });
      setProgress(100);
      toast({ title: "已卸载", status: "success", duration: 1500, isClosable: true });
      // 必须关闭卸载器窗口：后端已经起了脱离进程的辅助命令去删卸载器自身，
      // 但 Windows 不允许删正在运行的 exe，所以要先退出本进程。
      setTimeout(() => {
        void getCurrentWindow().close();
      }, 600);
    } catch (e) {
      setProgress(0);
      toast({ title: String(e), status: "error", duration: 4000, isClosable: true });
    } finally {
      setBusy(false);
    }
  }, [dir, busy, toast]);

  const closeWindow = () => {
    void getCurrentWindow().close();
  };

  const launch = async () => {
    try {
      await invoke("open_installed", { installDir: dir });
    } catch {
      // 兜底：直接用系统方式打开
      const { Command } = await import("@tauri-apps/plugin-shell");
      await Command.create(dir.replace(/[\\/]+$/, "") + "\\Lunath Download Tool.exe").spawn();
    }
  };

  const accent = "#3B6FF5";

  return (
    <Flex direction="column" h="100vh" bg="#F6F7FB">
      {/* 标题栏 */}
      <Flex
        className="drag"
        h="44px"
        align="center"
        justify="space-between"
        px={4}
        bg="white"
        borderBottom="1px solid #E8EAF0"
        flexShrink={0}
      >
        <HStack spacing={2.5}>
          <Box
            w="24px"
            h="24px"
            borderRadius="6px"
            bg="linear-gradient(135deg, #2b5cff, #7b3ff2)"
            display="flex"
            alignItems="center"
            justifyContent="center"
            overflow="hidden"
            className="no-drag"
          >
            <img src="/icon.png" alt="" width="24" height="24" style={{ display: "block" }} />
          </Box>
          <Text fontSize="13px" fontWeight="semibold" color="#1A202C">
            Lunath Download Tool 安装程序
          </Text>
        </HStack>
        <IconButton
          className="no-drag"
          aria-label="关闭"
          icon={<LuX size={15} />}
          size="xs"
          variant="ghost"
          color="#718096"
          onClick={closeWindow}
        />
      </Flex>

      {/* 内容 */}
      <Box flex={1} p={7} overflowY="auto">
        {stage === "install" && (
          <VStack align="stretch" spacing={6} className="fade-up">
            <Box>
              <Text fontSize="22px" fontWeight="bold" color="#1A202C" mb={1}>
                安装 Lunath Download Tool
              </Text>
              <Text fontSize="13px" color="#718096">
                多线程动态分段下载工具 · 独立运行，不依赖任何其它程序
              </Text>
            </Box>

            <Box>
              <Text fontSize="12px" fontWeight="semibold" color="#4A5568" mb={2}>
                安装位置
              </Text>
              <HStack>
                <Input
                  value={dir}
                  onChange={(e) => setDir(e.target.value)}
                  size="md"
                  bg="white"
                  borderColor="#D9DDE8"
                  fontSize="13px"
                  isReadOnly
                />
                <Button
                  leftIcon={<LuFolder size={15} />}
                  onClick={pickDir}
                  variant="outline"
                  size="md"
                  flexShrink={0}
                  borderColor="#D9DDE8"
                >
                  浏览
                </Button>
              </HStack>
              <Text fontSize="11px" color="#A0AEC0" mt={2}>
                默认装到用户目录，无需管理员权限；安装后会创建桌面与开始菜单快捷方式。
              </Text>
            </Box>

            <Box>
              <Progress value={progress} size="sm" borderRadius="full" colorScheme="blue" bg="#E8EAF0" />
              {message && (
                <Text fontSize="12px" color="#4A5568" mt={2}>
                  {message}
                </Text>
              )}
            </Box>

            <Button
              size="lg"
              bg={accent}
              color="white"
              _hover={{ opacity: 0.9 }}
              _active={{ transform: "scale(0.99)" }}
              leftIcon={<LuDownload size={16} />}
              isLoading={busy}
              loadingText="安装中…"
              onClick={handleInstall}
              isDisabled={!dir.trim()}
            >
              开始安装
            </Button>
          </VStack>
        )}

        {stage === "uninstall" && (
          <VStack align="stretch" spacing={6} className="fade-up">
            <Box>
              <Text fontSize="22px" fontWeight="bold" color="#1A202C" mb={1}>
                卸载 Lunath Download Tool
              </Text>
              <Text fontSize="13px" color="#718096">
                将删除程序文件、桌面与开始菜单快捷方式，以及卸载注册表项。
              </Text>
            </Box>
            <Box bg="white" border="1px solid #E8EAF0" borderRadius="lg" p={4}>
              <Text fontSize="12px" color="#4A5568" fontFamily="monospace" wordBreak="break-all">
                {dir}
              </Text>
            </Box>
            <Progress value={progress} size="sm" borderRadius="full" colorScheme="blue" bg="#E8EAF0" />
            <Button
              size="lg"
              bg="#E5484D"
              color="white"
              _hover={{ opacity: 0.9 }}
              leftIcon={<LuTrash size={16} />}
              isLoading={busy}
              loadingText="卸载中…"
              onClick={handleUninstall}
            >
              卸载
            </Button>
          </VStack>
        )}

        {stage === "done" && (
          <VStack align="stretch" spacing={6} className="fade-up">
            <Box textAlign="center" py={6}>
              <Box
                mx="auto"
                mb={4}
                w="56px"
                h="56px"
                borderRadius="full"
                bg="#E8F5EC"
                display="flex"
                alignItems="center"
                justifyContent="center"
              >
                <LuCheck size={28} color="#2F855A" />
              </Box>
              <Text fontSize="20px" fontWeight="bold" color="#1A202C" mb={1}>
                {message || "完成"}
              </Text>
              <Text fontSize="13px" color="#718096">
                程序已就绪，可从桌面或开始菜单启动。
              </Text>
            </Box>
            <HStack spacing={3}>
              <Button flex={1} size="lg" variant="outline" borderColor="#D9DDE8" onClick={closeWindow}>
                关闭
              </Button>
              <Button flex={1} size="lg" bg={accent} color="white" _hover={{ opacity: 0.9 }} onClick={launch}>
                立即启动
              </Button>
            </HStack>
          </VStack>
        )}
      </Box>
    </Flex>
  );
}
