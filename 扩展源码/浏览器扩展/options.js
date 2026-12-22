const DEFAULT_PORT = 5212;

async function load() {
  const cfg = await chrome.storage.local.get({ enabled: true, bridgePort: DEFAULT_PORT, maxSegments: 0, bridgeToken: "" });
  document.getElementById("enabled").checked = cfg.enabled !== false;
  document.getElementById("bridgePort").value = cfg.bridgePort;
  document.getElementById("maxSegments").value = cfg.maxSegments || 0;
  document.getElementById("bridgeToken").value = cfg.bridgeToken || "";
}

document.getElementById("save").addEventListener("click", async () => {
  const port = parseInt(document.getElementById("bridgePort").value) || DEFAULT_PORT;
  const maxSegments = parseInt(document.getElementById("maxSegments").value) || 0;
  const bridgeToken = document.getElementById("bridgeToken").value.trim();
  const enabled = document.getElementById("enabled").checked;
  // 走后台 setEnabled(..., byUser=true)，同步写 userDisabled 偏好与徽标；
  // 只写 enabled 会被桌面端每分钟的 syncTakeover 重新打开。
  try {
    const result = await chrome.runtime.sendMessage({ type: "set-enabled", enabled });
    if (!result || !result.ok) throw new Error("后台未确认开关已保存");
  } catch (e) {
    console.debug("[LunathDownloadTool] 后台不可用，直接写本地开关:", e);
    await chrome.storage.local.set({ enabled, userDisabled: !enabled });
  }
  await chrome.storage.local.set({ bridgePort: port, maxSegments, bridgeToken });
  document.getElementById("status").textContent = "已保存";
  setTimeout(() => { document.getElementById("status").textContent = ""; }, 2000);
});

// 端口同步复用后台的严格产品校验，不把其它 alive 服务当作桌面端。
document.getElementById("syncPort").addEventListener("click", async () => {
  const hint = document.getElementById("syncHint");
  hint.textContent = "探测中…";
  try {
    const result = await chrome.runtime.sendMessage({ type: "discover" });
    if (result && result.ok && result.port) {
      document.getElementById("bridgePort").value = result.port;
      hint.textContent = `已同步：桌面端实际端口 ${result.port}`;
    } else {
      hint.textContent = "未探测到运行中的 Lunath Download Tool；请确认桌面端已启动。";
    }
  } catch (e) {
    hint.textContent = "探测失败，请确认扩展后台服务可用。";
  }
  setTimeout(() => { hint.textContent = ""; }, 3000);
});

load();
