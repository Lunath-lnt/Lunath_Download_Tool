// 弹窗：只有一个总开关 + 一行连接状态。
const DEFAULT_PORT = 5212;

const $ = (id) => document.getElementById(id);
const elEnabled = $("enabled");
const elDot = $("dot");
const elStatus = $("statusText");

function renderStatus(connected) {
  elDot.className = connected ? "dot on" : "dot off";
  elStatus.textContent = connected ? "已连接" : "未连接";
}

async function refreshStatus() {
  let r = null;
  try {
    r = await chrome.runtime.sendMessage({ type: "probe" });
  } catch (e) {
    console.debug("[LunathDownloadTool] 状态检测失败:", e);
  }
  renderStatus(!!(r && r.ok));
}

async function load() {
  const cfg = await chrome.storage.local.get({ enabled: true, bridgePort: DEFAULT_PORT });
  elEnabled.checked = cfg.enabled !== false;
  await refreshStatus();
}

elEnabled.addEventListener("change", async () => {
  await chrome.storage.local.set({ enabled: elEnabled.checked });
  await refreshStatus();
});

load();
