import { useEffect } from "react";
import { Routes, Route, Navigate } from "react-router-dom";
import { AppShell } from "@/components/ui/shells/app-shell";

import DownloadPage from "@/pages/DownloadPage";
import DlPopupPage from "@/pages/DlPopupPage";
import SettingsPage from "@/pages/SettingsPage";
import AboutPage from "@/pages/AboutPage";

/**
 * 路由表。
 *
 * 三个主界面是同一个窗口里的三个板块（左侧导航切换），共用 AppShell；
 * `/dl-popup` 是独立窗口（后端按任务自动开），不套主界面外壳。
 * 下载首页直接展示下载页，不再被引导页劫持。
 */
export default function App() {
  // 启动即把已保存的全局限速推给引擎（此前只在打开设置页时才推，
  // 设了限速后重启直接下载会短时间不限速）。
  useEffect(() => {
    void import("@/lib/speed-limit").then((m) => m.applySpeedLimitOnStartup());
  }, []);

  return (
    <>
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
