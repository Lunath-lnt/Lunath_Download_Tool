const DEFAULT_PORT = 5212;

const $ = (id) => document.getElementById(id);
const elEnabled = $("enabled");
const elDot = $("dot");
const elStatus = $("statusText");
const elHint = $("statusHint");
const elVer = $("verLine");
const elPort = $("portLine");
const elRecent = $("recentText");

const REASON_TEXT = {
  bridge_unreachable: "桌面端未运行，浏览器将用原生下载。",
  bridge_port_mismatch: "端口不对，可在 设置 里点「自动同步端口」。",
  bridge_not_running: "桌面端未运行，浏览器将用原生下载。",
  bridge_http_error: "桌面端未运行，浏览器将用原生下载。",
  bridge_http_404: "桌面端版本较旧，请更新桌面端。",
  bridge_http_500: "桌面端未运行，浏览器将用原生下载。",
  probe_failed: "桌面端未运行，浏览器将用原生下载。",
};

function renderProbe(r) {
  const extV = (chrome.runtime.getManifest && chrome.runtime.getManifest().version) || "";
  const appV = (r && r.version) || "";
  elVer.textContent = appV ? `桌面端 ${appV} · 扩展 ${extV}` : `扩展 ${extV}`;
  if (r && r.ok) {
    elDot.className = "dot on";
    elStatus.textContent = "已连接桌面端";
    elHint.textContent = "网页下载自动交给桌面端多线程引擎。";
    elPort.textContent = `桥接端口 ${r.port || DEFAULT_PORT}`;
  } else {
    const reason = (r && r.reason) || "probe_failed";
    if (reason === "extension_disabled") {
      elDot.className = "dot warn";
      elStatus.textContent = "扩展已停用";
      elHint.textContent = "在设置里打开「启用扩展」后恢复接管下载。";
      elPort.textContent = "";
      return;
    }
    elDot.className = "dot warn";
    elStatus.textContent = reason === "bridge_port_mismatch" ? "桌面端端口不对" : "桌面端未运行";
    elHint.textContent = REASON_TEXT[reason] || "启动 Lunath Download Tool 后点「刷新」。";
    elPort.textContent = `桥接端口 ${(r && r.port) || DEFAULT_PORT}`;
  }
}

async function load() {
  const cfg = await chrome.storage.local.get({ enabled: true, bridgePort: DEFAULT_PORT, maxSegments: 0 });
  elEnabled.checked = !!cfg.enabled;
  elPort.textContent = `桥接端口 ${cfg.bridgePort || DEFAULT_PORT}`;
  const elSeg = $("segLine");
  if (elSeg) {
    const seg = Number(cfg.maxSegments) || 0;
    elSeg.textContent = seg > 0 ? `并发分段 ${seg} 段` : "并发分段 自动";
  }
  renderRecentHandoff();
  let r = null;
  try { r = await chrome.runtime.sendMessage({ type: "probe" }); }
  catch (e) { r = { ok: false, reason: "probe_failed" }; }
  renderProbe(r);
}

function renderRecentHandoff() {
  chrome.storage.local.get({ lastHandoff: null }).then(({ lastHandoff }) => {
    try {
      if (!lastHandoff || !lastHandoff.fileName) return;
      if (Date.now() - (lastHandoff.at || 0) > 120000) return;
      elRecent.style.display = "block";
      elRecent.textContent = `最近：${lastHandoff.fileName} 已交给桌面端`;
    } catch (e) { console.debug("[LunathBox] 渲染最近接管失败:", e); }
  });
}

elEnabled.addEventListener("change", async () => {
  await chrome.storage.local.set({ enabled: elEnabled.checked });
});

$("refresh").addEventListener("click", async () => {
  elStatus.textContent = "正在检测桌面端…";
  await load();
});

$("options").addEventListener("click", () => {
  if (chrome.runtime.openOptionsPage) chrome.runtime.openOptionsPage();
  else window.open("options.html");
});

$("openApp").addEventListener("click", async (e) => {
  e.preventDefault();
  try { await chrome.tabs.create({ url: "https://lunath.top:8445/download.html" }); }
  catch (err) { window.open("https://lunath.top:8445/download.html", "_blank", "noopener"); }
});

load();
