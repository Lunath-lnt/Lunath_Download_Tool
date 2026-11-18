import { lazy, useEffect, useRef } from "react";
import { Routes, Route, Navigate } from "react-router-dom";
import { useToast } from "@chakra-ui/react";
import { invoke } from "@tauri-apps/api/core";
import { AppShell } from "@/components/ui/shells/app-shell";
import { store } from "@/lib/store";

const DownloadPage = lazy(() => import("@/pages/DownloadPage"));
const SettingsPage = lazy(() => import("@/pages/SettingsPage"));
const AboutPage = lazy(() => import("@/pages/AboutPage"));
const DlPopupPage = lazy(() => import("@/pages/DlPopupPage"));

/**
 * 启动期扩展自动准备（静默一次性）：
 * 解压内置扩展到程序目录深层文件夹 → 复制路径到剪贴板 → 跳转浏览器扩展管理页。
 * 不再整页常驻引导——教程收进设置页「安装教程」按钮弹层；这里只做动作、
 * 结果用单条叠加提示（同 id 原地替换，不堆叠）。
 */
function StartupExtPrep() {
  const toast = useToast();
  const ran = useRef(false);

  useEffect(() => {
    if (ran.current) return;
    ran.current = true;
    (async () => {
      try {
        const done = await store.get<boolean>("ext_guide_done");
        if (done) return;
        const r = await invoke<{ ok: boolean; dir: string }>("extension_prepare_manual");
        try {
          const { writeText } = await import("@tauri-apps/plugin-clipboard-manager");
          await writeText(r.dir);
        } catch {
          /* 复制失败不打断 */
        }
        await invoke("extension_open_manager").catch(() => {});
        toast({
          id: "ldt-ext-auto",
          title: "扩展已就绪：路径已复制，扩展页已打开",
          description: "在扩展页点「加载解压缩的扩展」并粘贴路径即可；图文教程在「设置 → 安装教程」。",
          status: "success",
          duration: 6000,
          isClosable: true,
          containerStyle: { maxW: "380px" },
        });
      } catch {
        /* 自动静默准备失败不打扰；用户可在设置里手动走教程 */
      }
    })();
  }, [toast]);

  return null;
}

/**
 * 路由表。
 *
 * 三个主界面是同一个窗口里的三个板块（左侧导航切换），共用 AppShell；
 * `/dl-popup` 是独立窗口（后端按任务自动开），不套主界面外壳。
 * 下载首页直接展示下载页，不再被引导页劫持。
 */
export default function App() {
  return (
    <>
      <StartupExtPrep />
      <Routes>
        <Route
          path="/"
          element={
            <AppShell>
              <DownloadPage />
            </AppShell>
          }
        />
        <Route
          path="/settings"
          element={
            <AppShell>
              <SettingsPage />
            </AppShell>
          }
        />
        <Route
          path="/about"
          element={
            <AppShell>
              <AboutPage />
            </AppShell>
          }
        />
        <Route path="/dl-popup" element={<DlPopupPage />} />
        <Route path="*" element={<Navigate to="/" replace />} />
      </Routes>
    </>
  );
}
