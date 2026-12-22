import { useEffect } from "react";
import { Routes, Route, Navigate } from "react-router-dom";
import { AppShell } from "@/components/ui/shells/app-shell";

import DlPopupPage from "@/pages/DlPopupPage";

/**
 * 路由表。
 *
 * 三个主界面是同一个窗口里的三个板块，共用一个常驻 AppShell（布局路由），
 * 页面本体由 AppShell 保活渲染并按路径切换显隐，切页不再整壳重挂。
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
    <Routes>
      <Route element={<AppShell />}>
        <Route path="/" element={null} />
        <Route path="/settings" element={null} />
        <Route path="/about" element={null} />
      </Route>
      <Route path="/dl-popup" element={<DlPopupPage />} />
      <Route path="*" element={<Navigate to="/" replace />} />
    </Routes>
  );
}
