// Lunath Download Tool —— 后台服务工作器（MV3）
//
// 工作方式：
// 1. 注册下载拦截（chrome.downloads.onDeterminingFilename）。
// 2. 浏览器开始下载时拿到真实下载 URL 与建议文件名。
// 3. 把 URL 交给 Lunath Download Tool 桌面端的本地桥接服务（127.0.0.1:5212）。
// 4. 桌面端用内置动态多线程引擎下载；本侧随后取消浏览器自身的下载。
// 5. 桥接服务不在线或失败时，正常调用 suggest() 走浏览器默认下载。
//
// 两个容易踩的坑：
// - chrome.downloads.onDeterminingFilename 的 suggest 参数是【函数】，
//   只能写成 suggest() 或 suggest({ filename })。写成 suggest.filename(...) 会抛
//   TypeError: suggest.filename is not a function，监听器异常退出，浏览器既拿不到
//   文件名回调、也不会回退下载。
// - 异步调用 suggest 时必须让监听器 return true，否则回调通道会提前关闭。
//
// 连接状态分三种（中文短语，不显示原始异常）：
// - 已连接：桥接服务活着且端口一致
// - 桌面端未运行：连不上 127.0.0.1 的端口
// - 端口不对：连上了，但桌面端报的端口和扩展设置里的不是同一个

const DEFAULT_PORT = 5212;

async function getSettings() {
  return new Promise((resolve) => {
    chrome.storage.local.get(
      { extensionEnabled: true, enabled: true, bridgePort: DEFAULT_PORT, maxSegments: 0 },
      (cfg) => resolve(cfg)
    );
  });
}

/**
 * 探测桥接服务。
 * 返回 { ok, reason, version, port }，reason 用于界面提示，
 * 不把底层异常原文丢给用户（只进 console）。
 */
async function probeBridge(port, timeoutMs) {
  try {
    // 接管下载的链路要快：桥接确认拖得越久，浏览器自带的下载走得越远，
    // 残留半截文件的概率越大。回环请求很快，超时视为"桌面端未运行"。
    const ctrl = typeof AbortController === "function" ? new AbortController() : null;
    const timer = ctrl
      ? setTimeout(() => ctrl.abort(), timeoutMs || 2500)
      : null;
    const res = await fetch(`http://127.0.0.1:${port}/status`, {
      method: "GET",
      signal: ctrl ? ctrl.signal : undefined,
    }).finally(() => {
      if (timer) clearTimeout(timer);
    });
    if (!res.ok) return { ok: false, reason: "bridge_http_" + res.status };
    const data = await res.json();
    if (!data || !data.running) return { ok: false, reason: "bridge_not_running" };
    let version = "";
    try {
      const v = await fetch(`http://127.0.0.1:${port}/version`, { method: "GET" });
      if (v.ok) {
        const vd = await v.json();
        version = vd && vd.app_version ? String(vd.app_version) : "";
      }
    } catch (e) {
      // 版本接口不可用不影响主流程
      console.debug("[LunathDownloadTool] /version 探测失败:", e);
    }
    // 桌面端报的端口和扩展里设的不一致 → 端口不对
    const realPort = data.port || port;
    if (realPort !== port) {
      return { ok: false, reason: "bridge_port_mismatch", version, port: realPort };
    }
    return { ok: true, reason: "", version, port: realPort };
  } catch (e) {
    console.debug("[LunathDownloadTool] 桥接探测失败:", e);
    // 连不上本地端口 = 桌面端没在运行
    return { ok: false, reason: "bridge_unreachable" };
  }
}


async function sendToBridge(url, fileName, port, maxSegments) {
  const body = {
    url,
    file_name: fileName || null,
    save_dir: null,
    max_segments: maxSegments || null,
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
 * 最近交给桌面端的 URL（8 秒内有效：同 URL 二次点击下载一般发生在 10 秒之后，
 * 太长的窗口会把用户主动的第二次下载误杀；太短则兜不住浏览器合并事件的迟到）。
 * 防双份兜底：个别场景（无痕窗口、扩展事件被浏览器合并）onDeterminingFilename
 * 的取消可能不彻底，onCreated 监听再补一刀，把漏网的浏览器下载当场取消。
 */
const RECENT_TAKEOVER_MS = 8000;
const recentTakeovers = new Map(); // url -> 时间戳

function markTakenOver(url) {
  if (!url) return;
  const now = Date.now();
  recentTakeovers.set(url, now);
  // 顺手清掉过期项，防止服务工作器长跑时 Map 无限膨胀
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

// 兜底监听：刚交给桌面端的 URL 又冒出浏览器下载 → 立即取消并抹掉记录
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
  // 双开关：总开关（设置页「启用扩展」）或下载接管开关关闭时，浏览器原生下载
  if (!settings.extensionEnabled || !settings.enabled) {
    acceptDefault(suggest);
    return;
  }

  const url = downloadItem.finalUrl || downloadItem.url;
  if (!url) {
    acceptDefault(suggest);
    return;
  }

  const probe = await probeBridge(settings.bridgePort, 1500);
  if (!probe.ok) {
    // 桌面端没开就老实让浏览器自己下，绝不卡住用户的下载
    acceptDefault(suggest);
    return;
  }

  try {
    const result = await sendToBridge(
      url,
      pickFileName(downloadItem),
      settings.bridgePort,
      settings.maxSegments
    );
    if (result && result.success) {
      // 桌面端已接管：先让 Chrome 完成命名回调，再取消浏览器自身的下载，
      // 避免同一文件被下载两次。
      acceptDefault(suggest);
      markTakenOver(url);
      try {
        await chrome.downloads.cancel(downloadItem.id);
        await chrome.downloads.erase({ id: downloadItem.id });
      } catch (e) {
        console.error("[LunathDownloadTool] 取消浏览器下载失败:", e);
      }
      // 记录最近一次接管：保存位置由桌面端决定（应用内可改下载路径），
      // 弹窗里展示"文件去哪了"，插件侧不再自己选目录。
      try {
        await chrome.storage.local.set({
          lastHandoff: {
            url,
            fileName: (result && result.file_name) || pickFileName(downloadItem) || "",
            saveDir: (result && result.save_dir) || "",
            taskId: (result && result.task_id) || "",
            at: Date.now(),
          },
        });
      } catch (e) {
        console.debug("[LunathDownloadTool] 记录接管信息失败:", e);
      }
      chrome.runtime
        .sendMessage({ type: "bridge_sent", taskId: result.task_id })
        .catch(() => {});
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

/**
 * 弹窗/设置页问桥接状态时统一走这里，避免两处逻辑不一致。
 * 扩展不检查云端版本、不提示更新：版本更新只在用户明确要求时手动进行。
 */
chrome.runtime.onMessage.addListener((msg, _sender, sendResponse) => {
  if (!msg || msg.type !== "probe") return;
  getSettings()
    .then(async (s) => {
      if (!s.extensionEnabled) {
        sendResponse({ ok: false, reason: "extension_disabled", port: s.bridgePort });
        return;
      }
      const bridge = await probeBridge(s.bridgePort);
      sendResponse({
        ok: bridge.ok,
        reason: bridge.reason,
        version: bridge.version,
        port: bridge.port || s.bridgePort,
      });
    })
    .catch(() =>
      sendResponse({ ok: false, reason: "probe_failed" })
    );
  return true; // 异步响应
});
