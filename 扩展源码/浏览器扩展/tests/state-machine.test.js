const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const nodeCrypto = require("node:crypto");

const extensionDir = path.join(__dirname, "..");
const backgroundSource = fs.readFileSync(path.join(extensionDir, "background.js"), "utf8");
const popupSource = fs.readFileSync(path.join(extensionDir, "popup.js"), "utf8");
const optionsSource = fs.readFileSync(path.join(extensionDir, "options.js"), "utf8");

function createEvent() {
  const listeners = [];
  return {
    listeners,
    addListener(listener) { listeners.push(listener); },
    async emit(...args) {
      const results = [];
      for (const listener of listeners) results.push(await listener(...args));
      return results;
    },
  };
}

function createStorage(initial = {}) {
  const data = { ...initial };
  const onChanged = createEvent();
  const store = {
    data,
    onChanged,
    async get(defaults, callback) {
      const result = {};
      for (const key of Object.keys(defaults || {})) {
        result[key] = Object.hasOwn(data, key) ? data[key] : defaults[key];
      }
      if (callback) queueMicrotask(() => callback(result));
      return result;
    },
    async set(values, callback) {
      const changes = {};
      for (const [key, newValue] of Object.entries(values)) {
        const oldValue = data[key];
        if (oldValue !== newValue) changes[key] = { oldValue, newValue };
        data[key] = newValue;
      }
      queueMicrotask(() => {
        void onChanged.emit(changes, "local");
        if (callback) callback();
      });
    },
  };
  return store;
}

function jsonResponse(body, status = 200) {
  return {
    ok: status >= 200 && status < 300,
    status,
    async json() { return body; },
  };
}

function createChrome(initial = {}, services = {}, behavior = {}) {
  const storage = createStorage(initial);
  const calls = [];
  const action = {
    badgeText: "",
    badgeColor: null,
    title: "",
    onClicked: createEvent(),
    setBadgeText({ text }) { action.badgeText = text; },
    setBadgeBackgroundColor({ color }) { action.badgeColor = color; },
    setTitle({ title }) { action.title = title; },
  };
  const alarms = { create(name, options) { calls.push({ type: "alarm", name, options }); }, onAlarm: createEvent() };
  const contextMenus = {
    created: [],
    removeAll(callback) { contextMenus.created = []; queueMicrotask(() => callback()); },
    create(item) { contextMenus.created.push(item); },
    onClicked: createEvent(),
  };
  const downloads = {
    cancelled: [],
    erased: [],
    onCreated: createEvent(),
    onDeterminingFilename: createEvent(),
    cancel(id, callback) {
      downloads.cancelled.push(id);
      if (callback) queueMicrotask(callback);
      return Promise.resolve();
    },
    erase(item, callback) {
      downloads.erased.push(item.id);
      if (callback) queueMicrotask(callback);
      return Promise.resolve();
    },
  };
  if (behavior.firefox) delete downloads.onDeterminingFilename;
  const chrome = {
    storage: { local: storage, onChanged: storage.onChanged },
    runtime: {
      onInstalled: createEvent(),
      onStartup: createEvent(),
      onMessage: createEvent(),
      lastError: null,
    },
    action,
    alarms,
    contextMenus,
    downloads,
  };
  async function fetch(url, options = {}) {
    const parsed = new URL(url);
    const port = Number(parsed.port);
    const service = services[port];
    calls.push({
      type: "fetch",
      url: String(url),
      method: options.method || "GET",
      body: options.body,
      headers: options.headers || {},
    });
    if (parsed.pathname === "/bridge/identify") {
      const nonce = parsed.searchParams.get("nonce") || "";
      const identityOk =
        service &&
        service.status?.running === true &&
        service.status?.product === "LunathDownloadTool" &&
        service.version?.product === "LunathDownloadTool" &&
        service.identifyOk !== false;
      if (!identityOk) return jsonResponse({}, 404);
      const token = service.identifyToken || "test-token";
      const proof = service.badProof
        ? "0".repeat(64)
        : nodeCrypto.createHash("sha256").update(`${token}:${nonce}`).digest("hex");
      return jsonResponse({ running: true, product: "LunathDownloadTool", proof });
    }
    if (parsed.pathname === "/status") {
      return service && service.status ? jsonResponse(service.status) : jsonResponse({}, 404);
    }
    if (parsed.pathname === "/version") {
      return service && service.version ? jsonResponse(service.version) : jsonResponse({}, 404);
    }
    if (parsed.pathname === "/extension/config") {
      return service && service.config ? jsonResponse(service.config) : jsonResponse({}, 404);
    }
    if (parsed.pathname === "/extension/ping") return jsonResponse({ ok: true });
    if (parsed.pathname === "/download") {
      if (service && service.download) return jsonResponse(service.download);
      throw new Error("Unexpected download request");
    }
    return jsonResponse({}, 404);
  }
  return { chrome, storage, calls, action, alarms, contextMenus, downloads, services, fetch };
}

function createBackground(options = {}) {
  const mock = createChrome(options.initial, options.services, options);
  const context = vm.createContext({
    chrome: mock.chrome,
    fetch: mock.fetch,
    console: { debug() {}, error: console.error, log: console.log },
    AbortController,
    TextEncoder,
    crypto: nodeCrypto.webcrypto,
    setTimeout,
    clearTimeout,
    URL,
    LDT_RUNTIME_CONFIG:
      options.runtimeConfig ||
      (options.token === null ? { token: "", port: 5212 } : { token: "test-token", port: 5212 }),
  });
  vm.runInContext(backgroundSource, context, { filename: "background.js" });
  return { ...mock, context };
}

async function settle() {
  for (let i = 0; i < 4; i++) await new Promise((resolve) => setImmediate(resolve));
}

async function waitUntil(predicate, timeoutMs = 1500) {
  const start = Date.now();
  while (!predicate()) {
    if (Date.now() - start > timeoutMs) return false;
    await new Promise((resolve) => setTimeout(resolve, 5));
  }
  return true;
}

async function initialize(background) {
  await vm.runInContext("initializeState()", background.context);
  await settle();
}

function fetchCalls(background, pathname) {
  return background.calls.filter((call) => call.type === "fetch" && new URL(call.url).pathname === pathname);
}

function requestMessage(background, message) {
  return new Promise((resolve) => {
    const returns = background.chrome.runtime.onMessage.listeners.map((listener) =>
      listener(message, {}, resolve),
    );
    assert.ok(returns.some(Boolean), "background must keep asynchronous response channels open");
  });
}

function validService(extra = {}) {
  return {
    status: { running: true, product: "LunathDownloadTool" },
    version: { product: "LunathDownloadTool", version: "1.3.0" },
    ...extra,
  };
}

test("manifest version matches the desktop release and has no popup", () => {
  const manifest = JSON.parse(fs.readFileSync(path.join(extensionDir, "manifest.json"), "utf8"));
  assert.equal(manifest.version, "1.4.0");
  assert.equal(manifest.version_name, "1.4.0");
  assert.equal(manifest.manifest_version, 3);
  assert.ok(manifest.action);
  assert.equal(Object.hasOwn(manifest.action, "default_popup"), false);
});

test("bridge requests carry the per-install token and reject missing token locally", async () => {
  const background = createBackground({
    services: { 5212: validService({ config: { enabled: true } }) },
  });
  await initialize(background);
  const protectedCall = background.calls.find(
    (call) => call.type === "fetch" && new URL(call.url).pathname === "/extension/config",
  );
  assert.equal(protectedCall.headers["X-LDT-Bridge-Token"], "test-token");
  const handshakeCalls = background.calls.filter(
    (call) => call.type === "fetch" && new URL(call.url).pathname === "/bridge/identify",
  );
  assert.ok(handshakeCalls.length > 0);
  assert.equal(
    handshakeCalls.some((call) => Object.hasOwn(call.headers, "X-LDT-Bridge-Token")),
    false,
    "桥接身份尚未证明前不得发送共享令牌",
  );

  const noToken = createBackground({
    token: null,
    services: { 5212: validService({ config: { enabled: true } }) },
  });
  await initialize(noToken);
  assert.equal(await vm.runInContext("discoverBridge(5212)", noToken.context), null);
  assert.equal(fetchCalls(noToken, "/extension/config").length, 0);
});

test("service worker cold start defaults to enabled with a clean badge", async () => {
  const background = createBackground();
  await initialize(background);
  assert.equal(background.storage.data.enabled, undefined);
  assert.equal(background.action.badgeText, "");
  assert.equal(background.action.title, "下载接管：已开启");
  assert.equal(vm.runInContext("cachedEnabled", background.context), true);
  assert.ok(background.calls.some((call) => call.type === "alarm" && call.name === "ldt-config") === false);
});

test("onInstalled self-check restores desktop OFF and initializes extension services", async () => {
  const background = createBackground({
    initial: { enabled: true },
    services: { 5212: validService({ config: { enabled: false } }) },
  });
  await initialize(background);
  await background.chrome.runtime.onInstalled.emit({ reason: "install" });
  await initialize(background);
  assert.equal(background.storage.data.enabled, false);
  assert.equal(background.action.badgeText, "OFF");
  assert.equal(background.action.badgeColor, "#e05a5a");
  assert.ok(fetchCalls(background, "/extension/config").length >= 2, "install must run its own self-check");
  assert.ok(background.calls.some((call) => call.type === "alarm" && call.name === "ldt-config"));
  assert.deepEqual(background.contextMenus.created.map((item) => item.id), ["ldt-disable", "ldt-enable"]);
});

test("onStartup restores a persisted OFF even when desktop config says ON", async () => {
  const background = createBackground({
    initial: { enabled: false, userDisabled: true },
    services: { 5212: validService({ config: { enabled: true } }) },
  });
  await background.chrome.runtime.onStartup.emit();
  await initialize(background);
  assert.equal(background.storage.data.enabled, false);
  assert.equal(background.storage.data.userDisabled, true);
  assert.equal(background.action.badgeText, "OFF");
  assert.match(background.action.title, /点击图标开启/);
});

test("desktop OFF-to-ON transition is explicit authorization and clears local disable", async () => {
  const background = createBackground({
    initial: { enabled: false, userDisabled: true, lastDesktopEnabled: false },
    services: { 5212: validService({ config: { enabled: true } }) },
  });
  await initialize(background);
  assert.equal(background.storage.data.enabled, true);
  assert.equal(background.storage.data.userDisabled, false);
  assert.equal(background.storage.data.lastDesktopEnabled, true);
  assert.equal(background.action.badgeText, "");
});

test("icon click turns OFF then ON using persisted state and a red OFF badge", async () => {
  const background = createBackground({ initial: { enabled: false, userDisabled: true } });
  await initialize(background);
  assert.equal(background.action.badgeText, "OFF");

  await background.action.onClicked.emit({ id: 1 });
  assert.equal(background.storage.data.enabled, true);
  assert.equal(background.storage.data.userDisabled, false);
  assert.equal(background.action.badgeText, "");
  assert.equal(vm.runInContext("cachedEnabled", background.context), true);

  await background.action.onClicked.emit({ id: 1 });
  assert.equal(background.storage.data.enabled, false);
  assert.equal(background.storage.data.userDisabled, true);
  assert.equal(background.action.badgeText, "OFF");
  assert.equal(background.action.badgeColor, "#e05a5a");
  assert.equal(vm.runInContext("cachedEnabled", background.context), false);
});

test("rapid icon clicks are serialized and do not lose a toggle", async () => {
  const background = createBackground();
  await initialize(background);
  const clicks = [background.action.onClicked.emit({}), background.action.onClicked.emit({})];
  await Promise.all(clicks);
  assert.equal(background.storage.data.enabled, true, "two clicks return to the initial ON state");
  assert.equal(background.action.badgeText, "");
});

test("storage.onChanged updates badge immediately and port changes trigger self-check", async () => {
  const background = createBackground();
  await initialize(background);
  background.services[5213] = validService({ config: { enabled: true } });
  await background.storage.set({ enabled: false });
  await settle();
  assert.equal(background.action.badgeText, "OFF");
  assert.equal(background.action.title, "下载接管：已关闭（点击图标开启）");

  await background.storage.set({ enabled: true });
  await settle();
  assert.equal(background.action.badgeText, "");

  const before = fetchCalls(background, "/extension/config").length;
  await background.storage.set({ bridgePort: 5213 });
  await settle();
  assert.ok(fetchCalls(background, "/extension/config").length > before);
  assert.equal(background.storage.data.bridgePort, 5213);
  const response = await requestMessage(background, { type: "probe" });
  assert.equal(response.ok, true);
  assert.equal(response.port, 5213);
});

test("discoverBridge requires exact product identity in both /status and /version", async () => {
  const background = createBackground({
    initial: { bridgePort: 5212 },
    services: {
      5212: { status: { running: true }, version: { product: "LunathDownloadTool" } },
      5213: { status: { running: true, product: "Lunath Box" }, version: { product: "LunathDownloadTool" } },
      5214: { status: { running: true, product: "LunathDownloadTool" }, version: { product: "Lunath Box" } },
      5215: { status: { running: true, product: "LunathDownloadTool" }, version: {} },
      5216: { status: { running: false, product: "LunathDownloadTool" }, version: { product: "LunathDownloadTool" } },
      5217: validService(),
    },
  });
  await initialize(background);
  const port = await vm.runInContext("discoverBridge(5212, 'test-token')", background.context);
  assert.equal(port, 5217);
  assert.equal(background.storage.data.bridgePort, 5217);
  const pings = fetchCalls(background, "/extension/ping");
  assert.ok(pings.length >= 1);
  assert.ok(pings.every((call) => new URL(call.url).port === "5217"), "only validated product may receive a heartbeat");
  assert.equal(fetchCalls(background, "/version").some((call) => new URL(call.url).port === "5212"), false);
});

test("options page delegates port discovery to strict background validation", async () => {
  assert.equal(optionsSource.includes("/status"), false);
  assert.match(optionsSource, /type: "discover"/);
  const background = createBackground({
    initial: { bridgePort: 5212 },
    services: {
      5212: { status: { running: true, product: "Lunath Box" }, version: { product: "Lunath Box" } },
      5213: validService(),
    },
  });
  await initialize(background);
  const response = await requestMessage(background, { type: "discover" });
  assert.equal(response.ok, true);
  assert.equal(response.port, 5213);
});

test("alive Box-only services are rejected without heartbeat, port persistence, or takeover", async () => {
  const background = createBackground({
    initial: { bridgePort: 5212 },
    services: {
      5212: { status: { running: true, product: "Lunath Box" }, version: { product: "Lunath Box" } },
      5213: { status: { running: true }, version: { product: "LunathDownloadTool" } },
    },
  });
  await initialize(background);
  assert.equal(await vm.runInContext("discoverBridge(5212, 'test-token')", background.context), null);
  assert.equal(background.storage.data.bridgePort, 5212);
  assert.equal(fetchCalls(background, "/extension/ping").length, 0);
  assert.equal(fetchCalls(background, "/download").length, 0);
});

test("strict discovery still accepts the real product and sends downloads only after validation", async () => {
  const background = createBackground({
    initial: { bridgePort: 5212 },
    services: { 5212: validService({ config: { enabled: true }, download: { success: true } }) },
  });
  await initialize(background);
  let suggestions = 0;
  background.context.suggest = () => { suggestions++; };
  await vm.runInContext("handleDownload({ id: 42, url: 'https://example.test/file.bin' }, suggest)", background.context);
  assert.equal(suggestions, 1);
  assert.deepEqual(background.downloads.cancelled, [42]);
  assert.deepEqual(background.downloads.erased, [42]);
  const posts = fetchCalls(background, "/download");
  assert.equal(posts.length, 1);
  assert.equal(new URL(posts[0].url).port, "5212");
  assert.equal(posts[0].method, "POST");
  assert.equal(JSON.parse(posts[0].body).url, "https://example.test/file.bin");
  assert.equal(JSON.parse(posts[0].body).download_id, "42", "POST carries the browser download item id");
  assert.ok(fetchCalls(background, "/extension/ping").length > 0);
});

test("heartbeat carries the extension version so the desktop can tell an outdated copy apart", async () => {
  const background = createBackground({
    initial: { bridgePort: 5212 },
    services: { 5212: validService({ config: { enabled: true } }) },
  });
  vm.runInContext("chrome.runtime.getManifest = () => ({ version: '9.9.9' })", background.context);
  await initialize(background);
  assert.equal(await vm.runInContext("discoverBridge(5212, 'test-token')", background.context), 5212);
  const pings = fetchCalls(background, "/extension/ping");
  assert.ok(pings.length >= 1);
  assert.equal(
    new URL(pings[pings.length - 1].url).searchParams.get("v"),
    "9.9.9",
    "v1.3.2 起心跳自报版本号（不带 v 的是旧版副本）",
  );
});

test("a bridge rejection meant for an outdated copy only falls back and never switches this copy off", async () => {
  const background = createBackground({
    initial: { enabled: true },
    services: {
      5212: validService({
        config: { enabled: true },
        download: { success: false, error: "浏览器里还有一份旧版扩展副本，本次已由当前版本扩展接管", code: "legacy_ext_shadowed" },
      }),
    },
  });
  await initialize(background);
  let suggestions = 0;
  background.context.suggest = () => { suggestions++; };
  await vm.runInContext("handleDownload({ id: 56, url: 'https://example.test/y.bin' }, suggest)", background.context);
  assert.equal(suggestions, 1, "falls back to the browser's own filename");
  assert.deepEqual(background.downloads.cancelled, []);
  assert.equal(background.storage.data.enabled, true, "only takeover_disabled may switch this copy off");
  assert.notEqual(background.action.badgeText, "OFF");
});

test("download POST reuses the port discovered by syncTakeover instead of probing twice", async () => {
  const background = createBackground({
    services: { 5212: validService({ config: { enabled: true }, download: { success: true } }) },
  });
  await initialize(background);
  background.context.suggest = () => {};
  const before = background.calls.length;
  await vm.runInContext("handleDownload({ id: 7, url: 'https://example.test/a.bin' }, suggest)", background.context);
  const identifyProbes = background.calls
    .slice(before)
    .filter((call) => call.type === "fetch" && new URL(call.url).pathname === "/bridge/identify");
  assert.equal(identifyProbes.length, 1, "only syncTakeover probes /bridge/identify; handleDownload reuses its port");
  const downloadCalls = background.calls
    .slice(before)
    .filter((call) => call.type === "fetch" && new URL(call.url).pathname === "/download");
  assert.equal(downloadCalls.length, 1, "the takeover POST goes straight to the discovered port");
});

test("a second click on the same URL within seconds is a new download item and must not be cancelled", async () => {
  const background = createBackground({
    services: { 5212: validService({ config: { enabled: true }, download: { success: true } }) },
  });
  await initialize(background);
  background.context.suggest = () => {};
  await vm.runInContext("handleDownload({ id: 100, url: 'https://example.test/same.bin' }, suggest)", background.context);
  // onCreated 兜底只认下载项 id：第二个下载项（id=101）不能因为 URL 相同被取消。
  await background.downloads.onCreated.emit({ id: 101, url: "https://example.test/same.bin" });
  assert.deepEqual(background.downloads.cancelled, [100]);
  // 同一个下载项若再次出现（取消不彻底的兜底场景）仍然要被取消。
  await background.downloads.onCreated.emit({ id: 100, url: "https://example.test/same.bin" });
  assert.deepEqual(background.downloads.cancelled, [100, 100]);
});

test("blob and data URLs are left to the browser and never posted to the desktop", async () => {
  const background = createBackground({
    services: { 5212: validService({ config: { enabled: true }, download: { success: true } }) },
  });
  await initialize(background);
  let suggestions = 0;
  background.context.suggest = () => { suggestions++; };
  await vm.runInContext("handleDownload({ id: 1, url: 'blob:https://example.test/9f3a' }, suggest)", background.context);
  await vm.runInContext("handleDownload({ id: 2, url: 'data:application/octet-stream;base64,AAEC' }, suggest)", background.context);
  await vm.runInContext("handleDownload({ id: 3, url: 'file:///C:/Windows/notepad.exe' }, suggest)", background.context);
  assert.equal(suggestions, 3);
  assert.equal(fetchCalls(background, "/download").length, 0);
  assert.deepEqual(background.downloads.cancelled, []);
});

test("desktop takeover OFF is authoritative: bridge rejection disables the extension and falls back", async () => {
  const background = createBackground({
    initial: { enabled: true },
    services: {
      5212: validService({
        config: { enabled: true },
        download: { success: false, error: "桌面端已关闭接管，已回退浏览器原生下载", code: "takeover_disabled" },
      }),
    },
  });
  await initialize(background);
  let suggestions = 0;
  background.context.suggest = () => { suggestions++; };
  await vm.runInContext("handleDownload({ id: 55, url: 'https://example.test/x.bin' }, suggest)", background.context);
  assert.equal(suggestions, 1);
  assert.deepEqual(background.downloads.cancelled, []);
  assert.equal(background.storage.data.enabled, false, "extension syncs itself to OFF after the bridge says takeover is disabled");
  assert.equal(background.action.badgeText, "OFF");
});

test("user toggling the extension icon pushes the switch to the desktop config endpoint", async () => {
  const background = createBackground({
    initial: { enabled: true },
    services: { 5212: validService({ config: { enabled: true } }) },
  });
  await initialize(background);
  const before = fetchCalls(background, "/extension/config").filter((call) => call.method === "POST").length;
  await background.action.onClicked.emit({ id: 1 });
  const posts = fetchCalls(background, "/extension/config").filter((call) => call.method === "POST");
  assert.equal(posts.length, before + 1);
  assert.deepEqual(JSON.parse(posts[posts.length - 1].body), { enabled: false });
});

test("failed strict discovery safely falls back to the browser suggestion", async () => {
  const background = createBackground({
    services: {
      5212: {
        status: { running: true, product: "Lunath Box" },
        version: { product: "Lunath Box" },
        download: { success: true },
      },
    },
  });
  await initialize(background);
  let suggestions = 0;
  background.context.suggest = () => { suggestions++; };
  await vm.runInContext("handleDownload({ id: 43, url: 'https://example.test/fallback.bin' }, suggest)", background.context);
  assert.equal(suggestions, 1);
  assert.equal(fetchCalls(background, "/download").length, 0);
  assert.deepEqual(background.downloads.cancelled, []);
});

function createPopup(initial, connected) {
  const elements = new Map();
  for (const id of ["enabled", "dot", "statusText"]) {
    elements.set(id, {
      checked: false,
      className: "",
      textContent: "",
      listeners: {},
      addEventListener(type, listener) { this.listeners[type] = listener; },
    });
  }
  const storage = createStorage(initial);
  const messages = [];
  const chrome = {
    storage: { local: storage, onChanged: storage.onChanged },
    runtime: {
      async sendMessage(message) {
        messages.push(message);
        return message.type === "probe" ? { ok: connected.value, port: connected.value ? 5212 : 0 } : { ok: true };
      },
    },
  };
  const context = vm.createContext({
    chrome,
    document: { getElementById(id) { return elements.get(id); } },
    console: { debug() {} },
    setTimeout,
    clearTimeout,
  });
  vm.runInContext(popupSource, context, { filename: "popup.js" });
  return { storage, messages, elements, connected };
}

test("optional popup follows storage changes and automatically refreshes connection status", async () => {
  const popup = createPopup({ enabled: false, bridgePort: 5212 }, { value: false });
  await settle();
  assert.equal(popup.elements.get("enabled").checked, false);
  assert.equal(popup.elements.get("statusText").textContent, "未连接");
  assert.equal(popup.elements.get("dot").className, "dot off");
  const before = popup.messages.length;

  await popup.storage.set({ enabled: true });
  await settle();
  assert.equal(popup.elements.get("enabled").checked, true);
  assert.ok(popup.messages.length > before, "enabled change refreshes status");

  popup.connected.value = true;
  const beforePortChange = popup.messages.length;
  await popup.storage.set({ bridgePort: 5213 });
  await settle();
  assert.ok(popup.messages.length > beforePortChange, "port change refreshes status");
  assert.equal(popup.elements.get("statusText").textContent, "已连接");
  assert.equal(popup.elements.get("dot").className, "dot on");

  popup.connected.value = false;
  await popup.storage.set({ lastDesktopEnabled: true });
  await settle();
  assert.equal(popup.elements.get("statusText").textContent, "未连接");
});

test("Firefox without onDeterminingFilename takes over from onCreated and removes the browser download", async () => {
  const background = createBackground({
    firefox: true,
    services: { 5212: validService({ config: { enabled: true }, download: { success: true } }) },
  });
  await initialize(background);
  assert.equal(background.chrome.downloads.onDeterminingFilename, undefined);
  await background.downloads.onCreated.emit({ id: 88, url: "https://example.test/firefox.bin" });
  const takenOver = await waitUntil(() => background.downloads.cancelled.includes(88));
  assert.equal(takenOver, true, "Firefox download must be cancelled after the desktop accepts it");
  assert.ok(background.downloads.erased.includes(88), "the cancelled browser download is also erased");
  assert.equal(fetchCalls(background, "/download").length, 1);
  assert.equal(JSON.parse(fetchCalls(background, "/download")[0].body).url, "https://example.test/firefox.bin");
});

test("Firefox keeps the native download untouched when the desktop rejects the takeover", async () => {
  const background = createBackground({
    firefox: true,
    services: {
      5212: validService({
        config: { enabled: true },
        download: { success: false, error: "disk full", code: "io_error" },
      }),
    },
  });
  await initialize(background);
  await background.downloads.onCreated.emit({ id: 89, url: "https://example.test/firefox-reject.bin" });
  const settled = await waitUntil(() => fetchCalls(background, "/download").length === 1);
  await settle();
  assert.equal(settled, true);
  assert.deepEqual(background.downloads.cancelled, [], "a rejected takeover must never cancel the browser download");
  assert.deepEqual(background.downloads.erased, []);
});
