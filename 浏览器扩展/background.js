// Lunath Download Tool —— 后台服务工作器（MV3）
//
// 只做四件事：
// 1. 开关判断：storage.local.enabled 为 false 时完全不接管。
// 2. 下载拦截：chrome.downloads.onDeterminingFilename 拿到真实下载 URL 与文件名。
// 3. 把任务 POST 给本地桥接 http://127.0.0.1:5212/download。
// 4. 桌面端不在线或桥接失败时，回退浏览器原生下载。
//
// 端口固定 5212（可以从 storage.local.bridgePort 读到别的值，但不做自动探测、
// 不做多端口扫描、不做端口同步 UI）。
//
// 两个容易踩的坑：
// - chrome.downloads.onDeterminingFilename 的 suggest 参数是【函数】，
//   只能写成 suggest() 或 suggest({ filename })。写成 suggest.filename(...) 会抛
//   TypeError: suggest.filename is not a function，监听器异常退出，浏览器既拿不到
//   文件名回调、也不会回退下载。
// - 异步调用 suggest 时必须让监听器 return true，否则回调通道会提前关闭。

const DEFAULT_PORT = 5212;

/** 读取开关与桥接端口（enabled 默认 true，只认单一总开关） */
async function getSettings() {
  return new Promise((resolve) => {
    chrome.storage.local.get({ enabled: true, bridgePort: DEFAULT_PORT }, (cfg) => {
      const port = Number(cfg.bridgePort) || DEFAULT_PORT;
      resolve({ enabled: cfg.enabled !== false, bridgePort: port });
    });
  });
}

/**
 * 探测桥接服务是否在线（固定端口，不扫描其它端口）。
 * 回环请求很快，超时即视为"桌面端未运行"。
 */
async function probeBridge(port, timeoutMs) {
  const ctrl = typeof AbortController === "function" ? new AbortController() : null;
  const timer = ctrl ? setTimeout(() => ctrl.abort(), timeoutMs || 1500) : null;
  try {
    const res = await fetch(`http://127.0.0.1:${port}/status`, {
      method: "GET",
      signal: ctrl ? ctrl.signal : undefined,
    });
    if (!res.ok) return false;
    const data = await res.json();
    const alive = !!(data && data.running);
    if (alive) {
      // 心跳：桌面端据此判断"扩展到底装上并连上了没有"（设置页会显示）。
      // 只报自己的端口，不带任何用户数据。
      fetch(`http://127.0.0.1:${port}/extension/ping?port=${port}`).catch(() => {});
    }
    return alive;
  } catch (e) {
    // 连不上本地端口 = 桌面端没在运行；异常原文只进 console
    console.debug("[LunathDownloadTool] 桥接探测失败:", e);
    return false;
  } finally {
    if (timer) clearTimeout(timer);
  }
}

/** 把任务交给桌面端。接口协议与字段名保持不变 */
async function sendToBridge(url, fileName, port) {
  const body = {
    url,
    file_name: fileName || null,
    save_dir: null,
    max_segments: null,
  };
  const res = await fetch(`http://127.0.0.1:${port}/download`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
  });
  if (!res.ok) throw new Error("HTTP " + res.status);
  return res.json();
}

/** 从下载项里推导一个真实文件名（字符串），推不出来返回 null */
function pickFileName(item) {
  const fromItem = String((item && item.filename) || "")
    .split(/[\\/]/)
    .pop();
  if (fromItem) return fromItem;
  try {
    const raw = String((item && (item.finalUrl || item.url)) || "");
    const base = decodeURIComponent(new URL(raw).pathname.split("/").pop() || "");
    return base || null;
  } catch {
    return null;
  }
}

/** 让浏览器按默认方式继续（必须调用，否则 Chrome 会告警） */
function acceptDefault(suggest) {
  try {
    suggest();
  } catch (e) {
    console.error("[LunathDownloadTool] suggest() 调用失败:", e);
  }
}

/**
 * 刚交给桌面端的 URL 短时记录，用于 onCreated 兜底取消。
 * 个别场景（无痕窗口、扩展事件被浏览器合并）onDeterminingFilename 的取消可能不彻底，
 * 补一刀避免同一文件被下载两次。
 */
const RECENT_TAKEOVER_MS = 8000;
const recentTakeovers = new Map(); // url -> 时间戳

function markTakenOver(url) {
  if (!url) return;
  const now = Date.now();
  recentTakeovers.set(url, now);
  for (const [u, t] of recentTakeovers) {
    if (now - t > RECENT_TAKEOVER_MS) recentTakeovers.delete(u);
  }
}

function wasTakenOver(url) {
  if (!url) return false;
  const t = recentTakeovers.get(url);
  if (!t) return false;
  if (Date.now() - t > RECENT_TAKEOVER_MS) {
    recentTakeovers.delete(url);
    return false;
  }
  return true;
}

chrome.downloads.onCreated.addListener((downloadItem) => {
  if (!downloadItem) return;
  const url = downloadItem.finalUrl || downloadItem.url || "";
  if (!wasTakenOver(url)) return;
  try {
    chrome.downloads.cancel(downloadItem.id, () => {
      void chrome.runtime.lastError;
    });
    chrome.downloads.erase({ id: downloadItem.id }, () => {
      void chrome.runtime.lastError;
    });
    console.debug("[LunathDownloadTool] onCreated 兜底取消浏览器下载:", url);
  } catch (e) {
    console.debug("[LunathDownloadTool] onCreated 兜底取消失败:", e);
  }
});

async function handleDownload(downloadItem, suggest) {
  const settings = await getSettings();
  if (!settings.enabled) {
    acceptDefault(suggest);
    return;
  }

  const url = downloadItem.finalUrl || downloadItem.url;
  if (!url) {
    acceptDefault(suggest);
    return;
  }

  if (!(await probeBridge(settings.bridgePort, 1500))) {
    // 桌面端没开就老实让浏览器自己下，绝不卡住用户的下载
    acceptDefault(suggest);
    return;
  }

  try {
    const result = await sendToBridge(url, pickFileName(downloadItem), settings.bridgePort);
    if (result && result.success) {
      // 桌面端已接管：先让 Chrome 完成命名回调，再取消浏览器自身的下载
      acceptDefault(suggest);
      markTakenOver(url);
      try {
        await chrome.downloads.cancel(downloadItem.id);
        await chrome.downloads.erase({ id: downloadItem.id });
      } catch (e) {
        console.error("[LunathDownloadTool] 取消浏览器下载失败:", e);
      }
      return;
    }
    if (result && result.error) {
      console.error("[LunathDownloadTool] 桥接返回错误:", result.error);
    }
  } catch (e) {
    console.error("[LunathDownloadTool] 桥接失败，回退浏览器下载:", e);
  }
  acceptDefault(suggest);
}

chrome.downloads.onDeterminingFilename.addListener((downloadItem, suggest) => {
  handleDownload(downloadItem, suggest).catch((e) => {
    console.error("[LunathDownloadTool] 处理下载异常，回退浏览器下载:", e);
    acceptDefault(suggest);
  });
  // 异步调用 suggest 时必须返回 true 以保持回调通道打开
  return true;
});

/** 弹窗问连接状态时走这里 */
chrome.runtime.onMessage.addListener((msg, _sender, sendResponse) => {
  if (!msg || msg.type !== "probe") return;
  getSettings()
    .then(async (s) => {
      const ok = await probeBridge(s.bridgePort);
      sendResponse({ ok });
    })
    .catch(() => sendResponse({ ok: false }));
  return true; // 异步响应
});
