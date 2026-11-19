import { Routes, Route, Navigate } from "react-router-dom";
import { AppShell } from "@/components/ui/shells/app-shell";

import DownloadPage from "@/pages/DownloadPage";
import SettingsPage from "@/pages/SettingsPage";
import AboutPage from "@/pages/AboutPage";
import DlPopupPage from "@/pages/DlPopupPage";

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
