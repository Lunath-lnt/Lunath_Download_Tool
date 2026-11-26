import React from "react";
import ReactDOM from "react-dom/client";
import { invoke } from "@tauri-apps/api/core";
import { HistoryApp } from "./HistoryApp";

const params = new URLSearchParams(window.location.search);
if (params.get("theme") === "dark") {
  document.body.classList.add("dark");
}

ReactDOM.createRoot(document.getElementById("root")!).render(<HistoryApp />);
// 页面已挂载后再让 Rust 显示窗口（新窗口不会先闪白板）。
requestAnimationFrame(() =>
  requestAnimationFrame(() => {
    void invoke("history_window_ready").catch(() => {});
  }),
);