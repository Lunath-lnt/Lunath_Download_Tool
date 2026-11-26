/**
 * 下载任务弹窗的独立入口。
 *
 * 刻意不引入 Chakra / i18n / 主题上下文：主前端产物 600KB+，弹窗每次开窗都要
 * 等整包求值，用户看到的就是「下载都完了窗口还没出来」。这里只用 React +
 * @tauri-apps/api，首帧只依赖几十 KB。
 */
import React from "react";
import ReactDOM from "react-dom/client";
import { PopupApp } from "./PopupApp";

const params = new URLSearchParams(window.location.search);
if (params.get("theme") === "dark") {
  document.body.classList.add("dark");
}

ReactDOM.createRoot(document.getElementById("root")!).render(<PopupApp />);
