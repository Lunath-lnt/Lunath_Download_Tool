import { lazy } from "react";
import { Routes, Route, Navigate } from "react-router-dom";

const DownloadAcceleratorPage = lazy(() => import("@/pages/DownloadAcceleratorPage"));
const DlPopupPage = lazy(() => import("@/pages/DlPopupPage"));
const AccelFloatPage = lazy(() => import("@/pages/AccelFloatPage"));

/**
 * 独立下载器的路由表。
 *
 * 三个界面各自是独立窗口：
 * - `/`                主窗口：链接栏 + 任务列表 + 历史记录 + 设置
 * - `/dl-popup?id=xx`  任务弹窗（NDM 式），后端按任务自动开窗
 * - `/accel-float`     鼠标穿透悬浮窗（聚合显示所有任务速度）
 */
export default function App() {
  return (
    <Routes>
      <Route path="/" element={<DownloadAcceleratorPage />} />
      <Route path="/dl-popup" element={<DlPopupPage />} />
      <Route path="/accel-float" element={<AccelFloatPage />} />
      <Route path="*" element={<Navigate to="/" replace />} />
    </Routes>
  );
}
