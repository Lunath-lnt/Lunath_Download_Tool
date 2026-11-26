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

let statusRequest = 0;

async function refreshStatus() {
  const request = ++statusRequest;
  let r = null;
  try {
    r = await chrome.runtime.sendMessage({ type: "probe" });
  } catch (e) {
    console.debug("[LunathDownloadTool] 状态检测失败:", e);
  }
  // 只展示最后一次请求，避免慢响应覆盖较新的连接状态。
  if (request === statusRequest) renderStatus(!!(r && r.ok));
}

async function load() {
  const cfg = await chrome.storage.local.get({ enabled: true, bridgePort: DEFAULT_PORT });
  elEnabled.checked = cfg.enabled !== false;
  await refreshStatus();
}

elEnabled.addEventListener("change", async () => {
  // 走 background 的 set-enabled：同时写 enabled + userDisabled 并立即刷新徽标，
  // 直接写 storage 会漏掉“用户主动关闭”偏好，下一次 alarm 同步又被桌面端打开。
  let ok = false;
  try {
    const r = await chrome.runtime.sendMessage({ type: "set-enabled", enabled: elEnabled.checked });
    ok = !!(r && r.ok);
  } catch (e) {
    console.debug("[LunathDownloadTool] 切换接管失败:", e);
  }
  if (!ok) elEnabled.checked = !elEnabled.checked;
  await refreshStatus();
});

// popup 仅作为可选页面保留；无论是否被 options 页复用，都实时跟随 storage。
if (chrome.storage.onChanged) {
  chrome.storage.onChanged.addListener((changes, areaName) => {
    if (areaName !== "local") return;
    if (changes.enabled) elEnabled.checked = changes.enabled.newValue !== false;
    if (changes.enabled || changes.bridgePort || changes.lastDesktopEnabled) {
      void refreshStatus();
    }
  });
}

load();
