import { lazy, useEffect, useState } from "react";
import { Routes, Route, Navigate, useNavigate } from "react-router-dom";
import { AppShell } from "@/components/ui/shells/app-shell";
import { store } from "@/lib/store";

const DownloadPage = lazy(() => import("@/pages/DownloadPage"));
const SettingsPage = lazy(() => import("@/pages/SettingsPage"));
const AboutPage = lazy(() => import("@/pages/AboutPage"));
const DlPopupPage = lazy(() => import("@/pages/DlPopupPage"));
const ExtGuidePage = lazy(() => import("@/pages/ExtGuidePage"));

/**
 * 启动门：扩展引导未完成（settings.json 的 ext_guide_done 不为 true）时，
 * 启动自动进入扩展安装向导页（自动解压扩展 + 复制路径 + 打开扩展页）。
 * 只作用于主窗口首页；/dl-popup 等独立窗口不经过这里。
 */
function HomeWithStartupGuide() {
  const navigate = useNavigate();
  const [checked, setChecked] = useState(false);

  useEffect(() => {
    let cancelled = false;
    (async () => {
      try {
        const done = await store.get<boolean>("ext_guide_done");
        if (!cancelled && !done) {
          navigate("/ext-guide", { replace: true });
          return;
        }
      } catch {
        /* 读不出就当已完成，不打扰 */
      }
      if (!cancelled) setChecked(true);
    })();
    return () => {
      cancelled = true;
    };
  }, [navigate]);

  if (!checked) return null;
  return (
    <AppShell>
      <DownloadPage />
    </AppShell>
  );
}

/**
 * 路由表。
 *
 * 三个主界面是同一个窗口里的三个板块（左侧导航切换），共用 AppShell；
 * `/dl-popup` 是独立窗口（后端按任务自动开），不套主界面外壳；
 * `/ext-guide` 是扩展安装向导（启动未完成引导时自动进入，教程内嵌）。
 */
export default function App() {
  return (
    <Routes>
      <Route path="/" element={<HomeWithStartupGuide />} />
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
      <Route
        path="/ext-guide"
        element={
          <AppShell>
            <ExtGuidePage />
          </AppShell>
        }
      />
      <Route path="/dl-popup" element={<DlPopupPage />} />
      <Route path="*" element={<Navigate to="/" replace />} />
    </Routes>
  );
}
