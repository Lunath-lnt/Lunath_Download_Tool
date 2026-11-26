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
/** 桌面端端口回退范围（见 bridge_server：5212 被占时顺延）。 */
const PORT_RANGE_END = 5232;
const BRIDGE_PRODUCT = 'LunathDownloadTool';

/** 读取开关与桥接端口（enabled 默认 true，只认单一总开关） */
async function getSettings() {
  return new Promise((resolve) => {
    chrome.storage.local.get(
      { enabled: true, bridgePort: DEFAULT_PORT, maxSegments: 0 },
      (cfg) => {
        const port = Number(cfg.bridgePort) || DEFAULT_PORT;
        resolve({
          // 只认单一总开关。旧版的 extensionEnabled=false 不再作为永久禁用
          // 依据（升级用户没有迁移入口，会永远打不开）。
          enabled: cfg.enabled !== false,
          bridgePort: port,
          maxSegments: Number(cfg.maxSegments) || 0,
        });
      },
    );
  });
}

/**
 * 探测桥接服务是否在线。
 * /status 必须同时明确报告 running 与产品标识，alive 服务一律不接管。
 * 回环请求很快，超时即视为“这个端口上没有桌面端”。
 */
async function probeBridge(port, timeoutMs) {
  const ctrl = typeof AbortController === "function" ? new AbortController() : null;
  const timer = ctrl ? setTimeout(() => ctrl.abort(), timeoutMs || 1200) : null;
  try {
    const res = await fetch(`http://127.0.0.1:${port}/status`, {
      method: "GET",
      cache: "no-store",
      signal: ctrl ? ctrl.signal : undefined,
    });
    if (!res.ok) return false;
    const data = await res.json();
    return !!(data && data.running === true && data.product === BRIDGE_PRODUCT);
  } catch (e) {
    // 连不上本地端口 = 这个端口没有桌面端；异常原文只进 console
    console.debug("[LunathDownloadTool] 桥接探测失败:", port, e);
    return false;
  } finally {
    if (timer) clearTimeout(timer);
  }
}

/**
 * 找到桌面端实际在听的端口。
 *
 * 旧实现写死 5212：端口被占（上一个实例残留、别的软件占用）时桌面端会绑不上，
 * 扩展这边探测失败就回退浏览器下载 —— 用户看到的就是"点了下载没反应"。
 * 桌面端现在会顺延端口，这里按 已记住端口 → 5212 → 5213..5232 顺序找，
 * /status 与 /version 均确认是 LunathDownloadTool 后才记住并返回。
 * 找不到时返回 null，让调用方安全回退浏览器原生下载。
 */
async function discoverBridge(preferred) {
  const order = [];
  const push = (p) => {
    const n = Number(p);
    if (n >= 1024 && n <= 65535 && !order.includes(n)) order.push(n);
  };
  push(preferred);
  push(DEFAULT_PORT);
  for (let p = DEFAULT_PORT + 1; p <= PORT_RANGE_END; p++) push(p);

  for (const port of order) {
    if (!(await probeBridge(port, port === Number(preferred) ? 1200 : 450))) continue;
    try {
      const r = await fetch(`http://127.0.0.1:${port}/version`, { cache: "no-store" });
      if (!r.ok) continue;
      const data = await r.json();
      if (!data || data.product !== BRIDGE_PRODUCT) continue;
    } catch (e) {
      console.debug("[LunathDownloadTool] 读取桥接标识失败:", port, e);
      continue;
    }

    // 双重身份验证通过后才发心跳，绝不向 Box 或其它 alive 服务报告扩展。
    fetch(`http://127.0.0.1:${port}/extension/ping?port=${port}`).catch(() => {});
    if (port !== Number(preferred)) {
      chrome.storage.local.set({ bridgePort: port });
      console.debug("[LunathDownloadTool] 使用下载器桥接端口", port);
    }
    return port;
  }
  return null;
}

/**
 * 同步桌面端的「启用接管」开关。
 *
 * 桌面端设置页的开关是权威；扩展每次下载前、以及每分钟的 alarm 会拉一次
 * /extension/config，把 storage.enabled 对齐。桌面端离线时保持本地值。
 */
async function syncTakeover() {
  const s = await getSettings();
  const port = await discoverBridge(s.bridgePort);
  if (!port) return null;
  try {
    const res = await fetch(`http://127.0.0.1:${port}/extension/config`, { cache: "no-store" });
    if (!res.ok) return null;
    const cfg = await res.json();
    if (cfg && typeof cfg.enabled === "boolean") {
      const prev = await new Promise((resolve) =>
        chrome.storage.local.get(
          { enabled: true, lastDesktopEnabled: null, [USER_DISABLED_KEY]: false },
          resolve,
        ),
      );
      if (cfg.enabled === false) {
        // 桌面端关闭 = 权威关闭。
        await setEnabled(false, false);
        await new Promise((resolve) =>
          chrome.storage.local.set({ lastDesktopEnabled: false }, resolve),
        );
      } else if (!prev[USER_DISABLED_KEY]) {
        await setEnabled(true, false);
        await new Promise((resolve) =>
          chrome.storage.local.set({ lastDesktopEnabled: true }, resolve),
        );
      } else if (prev.lastDesktopEnabled === false) {
        // 桌面端从「关」切到「开」视为一次明确授权，清掉本地关闭偏好。
        await new Promise((resolve) =>
          chrome.storage.local.set({ [USER_DISABLED_KEY]: false }, resolve),
        );
        await setEnabled(true, false);
        await new Promise((resolve) =>
          chrome.storage.local.set({ lastDesktopEnabled: true }, resolve),
        );
      }
      return cfg.enabled;
    }
  } catch (e) {
    console.debug("[LunathDownloadTool] 读取桌面端配置失败:", e);
  }
  return null;
}

function ensureConfigAlarm() {
  try {
    chrome.alarms.create("ldt-config", { periodInMinutes: 1 });
  } catch (e) {
    console.debug("[LunathDownloadTool] 创建配置同步定时器失败:", e);
  }
}

/** 冷启动、安装与浏览器启动共用同一套状态恢复流程。 */
let initialization = null;

function initializeState() {
  if (!initialization) {
    initialization = (async () => {
      // 先恢复持久化开关，避免同步桌面端期间显示错误的默认徽标。
      const saved = await getSettings();
      applyBadge(saved.enabled);
      await syncTakeover();
      // 桌面端可能刚刚改过开关，以同步后的最终持久化值为准。
      const current = await getSettings();
      applyBadge(current.enabled);
    })()
      .catch((e) => console.debug("[LunathDownloadTool] 初始状态恢复失败:", e))
      .finally(() => { initialization = null; });
  }
  return initialization;
}

if (chrome.runtime.onInstalled) {
  chrome.runtime.onInstalled.addListener(() => {
    ensureConfigAlarm();
    ensureContextMenus();
    void initializeState();
  });
}
if (chrome.runtime.onStartup) {
  chrome.runtime.onStartup.addListener(() => {
    ensureConfigAlarm();
    ensureContextMenus();
    void initializeState();
  });
}
if (chrome.alarms && chrome.alarms.onAlarm) {
  chrome.alarms.onAlarm.addListener((alarm) => {
    if (alarm && alarm.name === "ldt-config") void syncTakeover();
  });
}

/** 把任务交给桌面端。接口协议与字段名保持不变 */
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
  // 下载前先对齐桌面端开关：用户在桌面端点了「停用接管」，这里立即生效。
  await syncTakeover();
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

  // 端口自动发现 + 一次短等待重试：桌面端刚启动/刚重启时，第一帧探测
  // 可能正好落在桥接还没 bind 完的窗口里；旧实现直接回退浏览器下载，
  // 表现就是"点了下载没反应"。
  let port = await discoverBridge(settings.bridgePort);
  if (!port) {
    await new Promise((r) => setTimeout(r, 700));
    port = await discoverBridge(settings.bridgePort);
  }
  if (!port) {
    // 桌面端没开就老实让浏览器自己下，绝不卡住用户的下载
    acceptDefault(suggest);
    return;
  }

  try {
    const result = await sendToBridge(url, pickFileName(downloadItem), port, settings.maxSegments);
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
    // 桥接中途掉线：重新发现端口再交一次，仍失败才回退
    console.error("[LunathDownloadTool] 桥接失败，重试一次:", e);
    try {
      const retryPort = await discoverBridge(port);
      if (retryPort) {
        const retry = await sendToBridge(url, pickFileName(downloadItem), retryPort, settings.maxSegments);
        if (retry && retry.success) {
          acceptDefault(suggest);
          markTakenOver(url);
          try {
            await chrome.downloads.cancel(downloadItem.id);
            await chrome.downloads.erase({ id: downloadItem.id });
          } catch {}
          return;
        }
      }
    } catch (e2) {
      console.error("[LunathDownloadTool] 重试仍失败，回退浏览器下载:", e2);
    }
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
  if (!msg) return;
  if (msg.type === "set-enabled") {
    // options 页/其它 UI 必须走 byUser=true，写 userDisabled 偏好，
    // 否则桌面端下一轮 syncTakeover 会把用户的关闭又打开。
    setEnabled(msg.enabled !== false, true)
      .then((v) => sendResponse({ ok: true, enabled: v }))
      .catch(() => sendResponse({ ok: false }));
    return true;
  }
  if (msg.type === "probe" || msg.type === "discover") {
    getSettings()
      .then(async (s) => {
        const port = await discoverBridge(s.bridgePort);
        sendResponse({ ok: port !== null, port: port || 0 });
      })
      .catch(() => sendResponse({ ok: false, port: 0 }));
    return true; // 异步响应
  }
});


// 单击图标 = 开/关接管（NDM 语义：点一下开，再点一下关）。
/**
 * 工具栏状态：启用时不显示徽标（干净图标）；关闭时显示红色 OFF。
 * 单击图标直接切换，不再打开 popup。
 */
let cachedEnabled = true;

function applyBadge(enabled) {
  cachedEnabled = enabled;
  try {
    if (enabled) {
      chrome.action.setBadgeText({ text: '' });
    } else {
      chrome.action.setBadgeText({ text: 'OFF' });
      chrome.action.setBadgeBackgroundColor({ color: '#e05a5a' });
    }
    chrome.action.setTitle({
      title: enabled ? '下载接管：已开启' : '下载接管：已关闭（点击图标开启）',
    });
  } catch (e) {
    console.debug('[LunathDownloadTool] 更新徽标失败:', e);
  }
}

/** 用户主动在扩展侧关闭 → 记一个偏好位，桌面端「开」不再强行覆盖。 */
const USER_DISABLED_KEY = 'userDisabled';

async function setEnabled(enabled, byUser) {
  applyBadge(enabled);
  await new Promise((resolve) =>
    chrome.storage.local.set(
      byUser ? { enabled, [USER_DISABLED_KEY]: !enabled } : { enabled },
      resolve,
    ),
  );
  applyBadge(enabled);
  return enabled;
}

// 串行处理连续点击：每次都以持久化状态为准，冷启动后不会误用 cachedEnabled。
let toggleQueue = Promise.resolve();
if (chrome.action && chrome.action.onClicked) {
  chrome.action.onClicked.addListener(() => {
    toggleQueue = toggleQueue
      .then(async () => {
        const current = await getSettings();
        await setEnabled(!current.enabled, true);
      })
      .catch((e) => console.error("[LunathDownloadTool] 切换接管状态失败:", e));
    return toggleQueue;
  });
}

// storage 是状态的唯一事实来源：其它扩展页面或桌面端同步产生变化时立即刷新徽标。
if (chrome.storage.onChanged) {
  chrome.storage.onChanged.addListener((changes, areaName) => {
    if (areaName !== "local") return;
    if (changes.enabled) applyBadge(changes.enabled.newValue !== false);
    // 端口变化后自动重新发现并同步桌面端开关，连接状态由 probe 按需实时读取。
    if (changes.bridgePort) void syncTakeover();
  });
}

function ensureContextMenus() {
  if (!chrome.contextMenus) return;
  chrome.contextMenus.removeAll(() => {
    chrome.contextMenus.create({
      id: 'ldt-disable',
      title: '关闭下载接管（显示 OFF）',
      contexts: ['action'],
    });
    chrome.contextMenus.create({
      id: 'ldt-enable',
      title: '开启下载接管',
      contexts: ['action'],
    });
  });
}

if (chrome.contextMenus && chrome.contextMenus.onClicked) {
  chrome.contextMenus.onClicked.addListener(async (info) => {
    if (info.menuItemId === 'ldt-disable') await setEnabled(false, true);
    if (info.menuItemId === 'ldt-enable') await setEnabled(true, true);
  });
}

// 服务工作线程每次冷启动都从持久层恢复真实状态，并自检桌面端权威开关。
void initializeState();

