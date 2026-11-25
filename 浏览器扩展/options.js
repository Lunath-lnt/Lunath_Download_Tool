const DEFAULT_PORT = 5212;

async function load() {
  const cfg = await chrome.storage.local.get({ enabled: true, bridgePort: DEFAULT_PORT, maxSegments: 0 });
  document.getElementById("enabled").checked = cfg.enabled !== false;
  document.getElementById("bridgePort").value = cfg.bridgePort;
  document.getElementById("maxSegments").value = cfg.maxSegments || 0;
}

document.getElementById("save").addEventListener("click", async () => {
  const port = parseInt(document.getElementById("bridgePort").value) || DEFAULT_PORT;
  const maxSegments = parseInt(document.getElementById("maxSegments").value) || 0;
  const enabled = document.getElementById("enabled").checked;
  // 走后台 setEnabled(..., byUser=true)，同步写 userDisabled 偏好与徽标；
  // 只写 enabled 会被桌面端每分钟的 syncTakeover 重新打开。
  try {
    await chrome.runtime.sendMessage({ type: "set-enabled", enabled });
  } catch (e) {
    console.debug("[LunathDownloadTool] 后台不可用，直接写本地开关:", e);
    await chrome.storage.local.set({ enabled, userDisabled: !enabled });
  }
  await chrome.storage.local.set({ bridgePort: port, maxSegments });
  document.getElementById("status").textContent = "已保存";
  setTimeout(() => { document.getElementById("status").textContent = ""; }, 2000);
});

// 自动同步：在常见端口段探测桌面端 /status，成功就用桌面端实际端口回填。
// 桌面端改端口后点一下这里即可，不必手填。
document.getElementById("syncPort").addEventListener("click", async () => {
  const hint = document.getElementById("syncHint");
  hint.textContent = "探测中…";
  const candidates = [DEFAULT_PORT, 5212, 5213, 5214, 5215, 5216, 5218, 5219, 5220];
  for (const p of candidates) {
    // 不用 AbortSignal.timeout：Chrome 102（manifest 最低支持版）没有该静态方法
    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), 1200);
    try {
      const res = await fetch(`http://127.0.0.1:${p}/status`, { signal: controller.signal });
      if (!res.ok) continue;
      const data = await res.json();
      if (data && data.running) {
        document.getElementById("bridgePort").value = p;
        await chrome.storage.local.set({ bridgePort: p });
        hint.textContent = `已同步：桌面端实际端口 ${p}`;
        setTimeout(() => { hint.textContent = ""; }, 3000);
        return;
      }
    } catch (e) { /* 下一个端口 */ } finally {
      clearTimeout(timer);
    }
  }
  hint.textContent = "未探测到运行中的桌面端；请确认桌面端已启动。";
});

load();
