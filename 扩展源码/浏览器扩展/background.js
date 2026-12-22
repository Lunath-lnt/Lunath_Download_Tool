// Lunath Download Tool —— 后台服务工作器（MV3）
//
// 只做四件事：
// 1. 开关判断：storage.local.enabled 为 false 时完全不接管。
// 2. 下载拦截：chrome.downloads.onDeterminingFilename 拿到真实下载 URL 与文件名。
// 3. 把任务 POST 给本地桥接 http://127.0.0.1:5212/download。
// 4. 桌面端不在线或桥接失败时，回退浏览器原生下载。
//
// v1.3.2：只接管 http(s)；投递带浏览器下载项 id（桌面端据此去重，用户再点
// 一次照常新建任务）；扩展侧开关同步回桌面端；下载前复用已探明的端口。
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
const BRIDGE_TOKEN_HEADER = 'X-LDT-Bridge-Token';

// Chromium MV3 service worker 读取同目录运行配置；Firefox 由 manifest 的
// background.scripts 先载入 runtime-config.js，二者共享同一个全局对象。
if (typeof importScripts === 'function') {
  try {
    importScripts('runtime-config.js');
  } catch (e) {
    console.debug('[LunathDownloadTool] 读取扩展运行配置失败:', e);
  }
}
const RUNTIME_CONFIG =
  globalThis.LDT_RUNTIME_CONFIG && typeof globalThis.LDT_RUNTIME_CONFIG === 'object'
    ? globalThis.LDT_RUNTIME_CONFIG
    : {};

/** 读取开关与桥接端口（enabled 默认 true，只认单一总开关） */
async function getSettings() {
  return new Promise((resolve) => {
    chrome.storage.local.get(
      { enabled: true, bridgePort: DEFAULT_PORT, maxSegments: 0, bridgeToken: '' },
      (cfg) => {
        const port = Number(cfg.bridgePort) || Number(RUNTIME_CONFIG.port) || DEFAULT_PORT;
        resolve({
          // 只认单一总开关。旧版的 extensionEnabled=false 不再作为永久禁用
          // 依据（升级用户没有迁移入口，会永远打不开）。
          enabled: cfg.enabled !== false,
          bridgePort: port,
          maxSegments: Number(cfg.maxSegments) || 0,
          bridgeToken: String(cfg.bridgeToken || RUNTIME_CONFIG.token || '').trim(),
        });
      },
    );
  });
}

function bridgeHeaders(token, extra) {
  const headers = { ...(extra || {}) };
  if (token) headers[BRIDGE_TOKEN_HEADER] = token;
  return headers;
}

async function sha256Hex(text) {
  const digest = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(text));
  return Array.from(new Uint8Array(digest), (b) => b.toString(16).padStart(2, "0")).join("");
}

function secureStringEqual(a, b) {
  if (typeof a !== "string" || typeof b !== "string" || a.length !== b.length) return false;
  let diff = 0;
  for (let i = 0; i < a.length; i += 1) diff |= a.charCodeAt(i) ^ b.charCodeAt(i);
  return diff === 0;
}

/**
 * 探测桥接服务是否在线。
 * 先发随机 nonce，由桌面端返回 SHA256(token + ":" + nonce) 证明它持有共享令牌；
 * 验证通过前绝不把桥接令牌发送到候选端口，避免被抢先占口的本地进程套取。
 */
async function probeBridge(port, timeoutMs, token) {
  if (!token) return false;
  const rawNonce = crypto.getRandomValues(new Uint8Array(16));
  const nonce = Array.from(rawNonce, (b) => b.toString(16).padStart(2, "0")).join("");
  const ctrl = typeof AbortController === "function" ? new AbortController() : null;
  const timer = ctrl ? setTimeout(() => ctrl.abort(), timeoutMs || 1200) : null;
  try {
    const res = await fetch(`http://127.0.0.1:${port}/bridge/identify?nonce=${nonce}`, {
      method: "GET",
      cache: "no-store",
      signal: ctrl ? ctrl.signal : undefined,
    });
    if (!res.ok) return false;
    const data = await res.json();
    if (!data || data.running !== true || data.product !== BRIDGE_PRODUCT) return false;
    const expected = await sha256Hex(`${token}:${nonce}`);
    return secureStringEqual(expected, String(data.proof || "").toLowerCase());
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
async function discoverBridge(preferred, token) {
  if (!token) return null;
  const order = [];
  const push = (p) => {
    const n = Number(p);
    if (n >= 1024 && n <= 65535 && !order.includes(n)) order.push(n);
  };
  push(preferred);
  push(DEFAULT_PORT);
  for (let p = DEFAULT_PORT + 1; p <= PORT_RANGE_END; p++) push(p);

  for (const port of order) {
    if (!(await probeBridge(port, port === Number(preferred) ? 1200 : 450, token))) continue;
    try {
      const r = await fetch(`http://127.0.0.1:${port}/version`, {
        cache: "no-store",
        headers: bridgeHeaders(token),
      });
      if (!r.ok) continue;
      const data = await r.json();
      if (!data || data.product !== BRIDGE_PRODUCT) continue;
    } catch (e) {
      console.debug("[LunathDownloadTool] 读取桥接标识失败:", port, e);
      continue;
    }

    // 双重身份验证通过后才发心跳，绝不向 Box 或其它 alive 服务报告扩展。
    // v1.3.2：心跳带上自己的版本号。桌面端据此分辨「在线的是不是当前版本」——
    // 浏览器里若还留着一份旧版副本（如早期「加载已解压」的目录），旧版心跳不带 v。
    const extVersion =
      typeof chrome !== "undefined" && chrome.runtime && typeof chrome.runtime.getManifest === "function"
        ? String((chrome.runtime.getManifest() || {}).version || "")
        : "";
    fetch(`http://127.0.0.1:${port}/extension/ping?port=${port}&v=${encodeURIComponent(extVersion)}`, {
      cache: "no-store",
      headers: bridgeHeaders(token),
    }).catch(() => {});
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
 *
 * v1.3.2：返回 { enabled, port }（桌面端在线且读到了开关时），调用方直接复用
 * 这里已经探明的端口，不必再探测一遍。旧实现每次下载要探测两轮端口、
 * 拉三次接口，弹窗出现前的这段等待纯属浪费。
 */
async function syncTakeover() {
  const s = await getSettings();
  const port = await discoverBridge(s.bridgePort, s.bridgeToken);
  if (!port) return null;
  try {
    const res = await fetch(`http://127.0.0.1:${port}/extension/config`, {
      cache: "no-store",
      headers: bridgeHeaders(s.bridgeToken),
    });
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
      return { enabled: cfg.enabled, port };
    }
  } catch (e) {
    console.debug("[LunathDownloadTool] 读取桌面端配置失败:", e);
  }
  return null;
}

/**
 * 把用户在扩展上点的开关同步回桌面端（v1.3.2）。
 *
 * 只在用户主动操作（byUser）时调用。浏览器里同时装着两份扩展时，只改自己
 * storage 等于没关：另一份会继续把下载投给桌面端。桌面端开关随之关闭后，
 * 桥接层会拒绝所有扩展的投递（见 bridge_server），关就是真的关了。
 * 失败不影响扩展自身的状态：桌面端不在线时本来就投不出去。
 */
async function pushTakeoverToDesktop(enabled) {
  try {
    const s = await getSettings();
    const port = await discoverBridge(s.bridgePort, s.bridgeToken);
    if (!port) return;
    const res = await fetch(`http://127.0.0.1:${port}/extension/config`, {
      method: "POST",
      headers: bridgeHeaders(s.bridgeToken, { "Content-Type": "application/json" }),
      body: JSON.stringify({ enabled: !!enabled }),
      cache: "no-store",
    });
    if (res.ok) console.debug("[LunathDownloadTool] 已把接管开关同步给桌面端:", enabled);
  } catch (e) {
    console.debug("[LunathDownloadTool] 同步接管开关到桌面端失败:", e);
  }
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

/** 把任务交给桌面端。接口协议与字段名保持不变，v1.3.2 多带一个 download_id */
async function sendToBridge(url, fileName, port, maxSegments, downloadId, headers, token) {
  const body = {
    url,
    file_name: fileName || null,
    save_dir: null,
    max_segments: maxSegments || null,
    // 浏览器下载项 id：同一个下载项被两份扩展各投一次时，桌面端据此去重。
    // 用户再点一次下载会生成新的下载项 id，桌面端照常新建任务。
    download_id: downloadId === undefined || downloadId === null ? null : String(downloadId),
    // 浏览器原始请求头：网盘/防盗链 CDN 只认 Cookie、Referer、UA。
    headers,
  };
  const res = await fetch(`http://127.0.0.1:${port}/download`, {
    method: "POST",
    headers: bridgeHeaders(token, { "Content-Type": "application/json" }),
    body: JSON.stringify(body),
  });
  if (!res.ok) throw new Error("HTTP " + res.status);
  return res.json();
}

/**
 * 只接管真正能交给桌面端的链接。
 * blob: / data: 只存在于浏览器自己的内存里，桌面端拿不到，交过去只会
 * 「探测失败」而浏览器下载又已经被取消——用户白白丢一次下载。
 * file: / filesystem: 同理，且涉及本机文件，一律留给浏览器。
 */
function isTakeoverableUrl(url) {
  try {
    const u = new URL(url);
    return u.protocol === "http:" || u.protocol === "https:";
  } catch {
    return false;
  }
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
 * 刚交给桌面端的下载项 id，用于 onCreated 兜底取消。
 * 个别场景（无痕窗口、扩展事件被浏览器合并）onDeterminingFilename 的取消可能不彻底，
 * 补一刀避免同一文件被下载两次。
 *
 * v1.3.2：按下载项 id 记，不再按 URL 记。按 URL 记的时候，用户 8 秒内再点一次
 * 同一链接，新下载项一创建就被这里当成「已接管」取消掉——这正是用户实测的
 * 「短时间内连续同源请求不接收」。
 */
const RECENT_TAKEOVER_MS = 8000;
const recentTakeovers = new Map(); // downloadItem.id -> 时间戳

function markTakenOver(downloadId) {
  if (downloadId === undefined || downloadId === null) return;
  const now = Date.now();
  recentTakeovers.set(String(downloadId), now);
  for (const [id, t] of recentTakeovers) {
    if (now - t > RECENT_TAKEOVER_MS) recentTakeovers.delete(id);
  }
}

function wasTakenOver(downloadId) {
  if (downloadId === undefined || downloadId === null) return false;
  const key = String(downloadId);
  const t = recentTakeovers.get(key);
  if (!t) return false;
  if (Date.now() - t > RECENT_TAKEOVER_MS) {
    recentTakeovers.delete(key);
    return false;
  }
  return true;
}

chrome.downloads.onCreated.addListener((downloadItem) => {
  if (!downloadItem) return;
  if (!wasTakenOver(downloadItem.id)) return;
  try {
    chrome.downloads.cancel(downloadItem.id, () => {
      void chrome.runtime.lastError;
    });
    chrome.downloads.erase({ id: downloadItem.id }, () => {
      void chrome.runtime.lastError;
    });
    console.debug("[LunathDownloadTool] onCreated 兜底取消浏览器下载:", downloadItem.id);
  } catch (e) {
    console.debug("[LunathDownloadTool] onCreated 兜底取消失败:", e);
  }
});

/**
 * 抓浏览器会随下载一起发出去的那一套请求头。桌面端只拿 URL 时，网盘
 * （UC 等）和防盗链 CDN 会直接 403；NDM 能下就是因为它复制了这些头。
 */
async function collectHeaders(item, url) {
  const headers = {};
  try {
    headers["User-Agent"] = navigator.userAgent;
    headers["Accept"] = "*/*";
    headers["Accept-Language"] = navigator.language || "zh-CN";
    const referrer = String((item && item.referrer) || "");
    if (/^https?:\/\//i.test(referrer)) headers["Referer"] = referrer;
    const origin = new URL(url).origin;
    if (origin && origin !== "null") headers["Origin"] = origin;
  } catch (e) {
    console.debug("[LunathDownloadTool] 构造请求头失败:", e);
  }
  try {
    const cookies = await chrome.cookies.getAll({ url });
    if (cookies && cookies.length) {
      headers["Cookie"] = cookies.map((c) => `${c.name}=${c.value}`).join("; ");
    }
  } catch (e) {
    console.debug("[LunathDownloadTool] 读取 Cookie 失败:", e);
  }
  return headers;
}

async function handleDownload(downloadItem, suggest) {
  // 下载前先对齐桌面端开关：用户在桌面端点了「停用接管」，这里立即生效。
  // syncTakeover 顺手把端口探明白，下面直接复用。
  const sync = await syncTakeover();
  const settings = await getSettings();
  if (!settings.enabled) {
    acceptDefault(suggest);
    return;
  }

  const url = downloadItem.finalUrl || downloadItem.url;
  // blob:/data:/file: 这类链接桌面端拿不到，直接留给浏览器。
  if (!url || !isTakeoverableUrl(url)) {
    acceptDefault(suggest);
    return;
  }

  // 端口自动发现 + 一次短等待重试：桌面端刚启动/刚重启时，第一帧探测
  // 可能正好落在桥接还没 bind 完的窗口里；旧实现直接回退浏览器下载，
  // 表现就是"点了下载没反应"。
  let port = sync ? sync.port : null;
  if (!port) {
    port = await discoverBridge(settings.bridgePort, settings.bridgeToken);
    if (!port) {
      await new Promise((r) => setTimeout(r, 700));
      port = await discoverBridge(settings.bridgePort, settings.bridgeToken);
    }
  }
  if (!port) {
    // 桌面端没开就老实让浏览器自己下，绝不卡住用户的下载
    acceptDefault(suggest);
    return;
  }

  const fileName = pickFileName(downloadItem);
  const downloadId = downloadItem.id;
  const capturedHeaders = await collectHeaders(downloadItem, url);

  /** 桌面端明确说「已关闭接管」：把自己也同步成关闭，避免每次下载都白问一轮 */
  const handleDisabledByDesktop = (result) => {
    if (result && result.code === "takeover_disabled") {
      console.log("[LunathDownloadTool] 桌面端已关闭接管，扩展同步关闭");
      void setEnabled(false, false);
      return true;
    }
    return false;
  };

  try {
    const result = await sendToBridge(url, fileName, port, settings.maxSegments, downloadId, capturedHeaders, settings.bridgeToken);
    if (result && result.success) {
      // 桌面端已接管：先让 Chrome 完成命名回调，再取消浏览器自身的下载
      acceptDefault(suggest);
      markTakenOver(downloadId);
      await cancelBrowserDownload(downloadId);
      return;
    }
    if (result && result.error) {
      console.error("[LunathDownloadTool] 桥接返回错误:", result.error);
    }
    handleDisabledByDesktop(result);
  } catch (e) {
    // 桥接中途掉线：重新发现端口再交一次，仍失败才回退
    console.error("[LunathDownloadTool] 桥接失败，重试一次:", e);
    try {
      const retryPort = await discoverBridge(port, settings.bridgeToken);
      if (retryPort) {
        const retry = await sendToBridge(url, fileName, retryPort, settings.maxSegments, downloadId, capturedHeaders, settings.bridgeToken);
        if (retry && retry.success) {
          acceptDefault(suggest);
          markTakenOver(downloadId);
          await cancelBrowserDownload(downloadId);
          return;
        }
        handleDisabledByDesktop(retry);
      }
    } catch (e2) {
      console.error("[LunathDownloadTool] 重试仍失败，回退浏览器下载:", e2);
    }
  }
  acceptDefault(suggest);
}

/** 取消并从下载列表里抹掉浏览器自己的那一份（桌面端已经接管）。 */
async function cancelBrowserDownload(downloadId) {
  try {
    await chrome.downloads.cancel(downloadId);
    await chrome.downloads.erase({ id: downloadId });
  } catch (e) {
    console.error("[LunathDownloadTool] 取消浏览器下载失败:", e);
  }
}

if (chrome.downloads.onDeterminingFilename &&
    typeof chrome.downloads.onDeterminingFilename.addListener === "function") {
  chrome.downloads.onDeterminingFilename.addListener((downloadItem, suggest) => {
    handleDownload(downloadItem, suggest).catch((e) => {
      console.error("[LunathDownloadTool] 处理下载异常，回退浏览器下载:", e);
      acceptDefault(suggest);
    });
    // 异步调用 suggest 时必须返回 true 以保持回调通道打开
    return true;
  });
} else if (chrome.downloads.onCreated &&
           typeof chrome.downloads.onCreated.addListener === "function") {
  // Firefox 不提供 onDeterminingFilename。onCreated 阶段立即竞速投递桌面端，
  // 成功后取消并擦除浏览器自带的下载项；失败则不干预原生下载。
  chrome.downloads.onCreated.addListener((downloadItem) => {
    if (!downloadItem) return;
    const url = downloadItem.finalUrl || downloadItem.url;
    if (!url || !isTakeoverableUrl(url)) return;
    handleDownload(downloadItem, () => {}).catch((e) => {
      console.error("[LunathDownloadTool] Firefox 下载接管异常，保留浏览器下载:", e);
    });
  });
}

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
        const port = await discoverBridge(s.bridgePort, s.bridgeToken);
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
  // v1.3.2：用户亲手点的开关同步回桌面端，两份扩展、桌面端设置页只有一种状态。
  // 等它落定再返回，调用方（图标点击）紧接着发起的下载就能看到一致的桌面端开关。
  if (byUser) await pushTakeoverToDesktop(enabled);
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

