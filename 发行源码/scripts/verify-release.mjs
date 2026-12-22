#!/usr/bin/env node
/** 发行门禁：产物、哈希、安装载荷、扩展白名单、站点与安全基线一次核对。 */
import fs from "node:fs";
import path from "node:path";
import crypto from "node:crypto";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(HERE, "..");
const WORKSPACE = path.resolve(ROOT, "..");
const OUT = path.resolve(
  process.argv.includes("--out")
    ? process.argv[process.argv.indexOf("--out") + 1]
    : path.join(WORKSPACE, "发行版"),
);
const requireSign = process.argv.includes("--require-sign") || process.env.LDT_REQUIRE_SIGN === "1";
const version = JSON.parse(fs.readFileSync(path.join(ROOT, "package.json"), "utf8")).version;
const artifactNames = [
  `Lunath Download Tool v${version} 安装程序.exe`,
  `Lunath Download Tool v${version} 绿色版.exe`,
  `Lunath-Extension-${version}.zip`,
  `Lunath-Extension-${version}-Firefox.zip`,
];
const failures = [];
const notes = [];

function fail(message) {
  failures.push(message);
}

function assert(condition, message) {
  if (!condition) fail(message);
}

function sha256(file) {
  return crypto.createHash("sha256").update(fs.readFileSync(file)).digest("hex");
}

function readJson(file) {
  return JSON.parse(fs.readFileSync(file, "utf8").replace(/^\uFEFF/, ""));
}

function parseShaSidecar(file) {
  if (!fs.existsSync(file)) return "";
  const match = fs.readFileSync(file, "utf8").match(/^[ \t]*([0-9a-fA-F]{64})[ \t]+\*?/m);
  return match ? match[1].toLowerCase() : "";
}

function readStoreZip(file) {
  const buf = fs.readFileSync(file);
  let eocd = -1;
  for (let i = buf.length - 22; i >= Math.max(0, buf.length - 65557); i -= 1) {
    if (buf.readUInt32LE(i) === 0x06054b50) {
      eocd = i;
      break;
    }
  }
  if (eocd < 0) throw new Error(`ZIP 缺少 EOCD: ${file}`);
  const count = buf.readUInt16LE(eocd + 10);
  let p = buf.readUInt32LE(eocd + 16);
  const entries = new Map();
  for (let i = 0; i < count; i += 1) {
    if (buf.readUInt32LE(p) !== 0x02014b50) throw new Error("ZIP 中央目录损坏");
    const flags = buf.readUInt16LE(p + 8);
    const method = buf.readUInt16LE(p + 10);
    const compSize = buf.readUInt32LE(p + 20);
    const uncompSize = buf.readUInt32LE(p + 24);
    const nameLen = buf.readUInt16LE(p + 28);
    const extraLen = buf.readUInt16LE(p + 30);
    const commentLen = buf.readUInt16LE(p + 32);
    const localOffset = buf.readUInt32LE(p + 42);
    const name = buf.subarray(p + 46, p + 46 + nameLen).toString("utf8");
    if (flags & 1) throw new Error(`ZIP 条目被加密: ${name}`);
    if (method !== 0 || compSize !== uncompSize) throw new Error(`ZIP 条目不是可核对的 store 模式: ${name}`);
    p += 46 + nameLen + extraLen + commentLen;
    if (buf.readUInt32LE(localOffset) !== 0x04034b50) throw new Error(`ZIP 本地头损坏: ${name}`);
    const lName = buf.readUInt16LE(localOffset + 26);
    const lExtra = buf.readUInt16LE(localOffset + 28);
    const start = localOffset + 30 + lName + lExtra;
    entries.set(name, buf.subarray(start, start + compSize));
  }
  return entries;
}

function findVersion(text) {
  return text.match(/version\s*=\s*"([^"]+)"/)?.[1] || "";
}

function checkExactZip(file, firefox) {
  const expected = [
    "background.js",
    "icons/128.png",
    "icons/16.png",
    "icons/32.png",
    "icons/48.png",
    "manifest.json",
    "options.html",
    "options.js",
    "popup.html",
    "popup.js",
    "runtime-config.js",
  ];
  let entries;
  try {
    entries = readStoreZip(file);
  } catch (error) {
    fail(`${path.basename(file)}: ${error.message}`);
    return;
  }
  const names = [...entries.keys()].sort();
  assert(JSON.stringify(names) === JSON.stringify(expected), `${path.basename(file)} 文件清单不符: ${names.join(", ")}`);
  const manifest = JSON.parse(entries.get("manifest.json")?.toString("utf8") || "{}");
  assert(manifest.version === version && manifest.version_name === version, `${path.basename(file)} 版本不一致`);
  assert(manifest.manifest_version === 3, `${path.basename(file)} 不是 MV3`);
  assert(
    JSON.stringify([...(manifest.permissions || [])].sort()) ===
      JSON.stringify(["alarms", "contextMenus", "cookies", "downloads", "storage"]),
    `${path.basename(file)} permissions 未按最小集合/隐私披露锁定`,
  );
  assert((manifest.host_permissions || []).includes("<all_urls>"), `${path.basename(file)} 缺少下载接管所需 host 权限`);
  if (firefox) {
    assert(Boolean(manifest.browser_specific_settings?.gecko?.id), "Firefox 清单缺少 gecko id");
    assert(Array.isArray(manifest.background?.scripts), "Firefox 清单必须以 background.scripts 载入运行配置");
  } else {
    assert(manifest.background?.service_worker === "background.js", "Chromium 清单缺少 service worker");
  }
  const runtime = entries.get("runtime-config.js")?.toString("utf8") || "";
  assert(/token\s*:\s*""/.test(runtime), `${path.basename(file)} 公开包含非空运行令牌`);
  assert(!/bridgeToken\s*:\s*["'][^"']+["']/.test(runtime), `${path.basename(file)} 公开包含桥接令牌`);
}

function checkTauriConfig() {
  const main = readJson(path.join(ROOT, "src-tauri", "tauri.conf.json"));
  const win = main.app?.windows?.[0] || {};
  assert(win.devtools === false, "主程序 release 配置仍启用 DevTools");
  assert(typeof main.app?.security?.csp === "string" && main.app.security.csp.length > 30, "主程序缺少显式 CSP");
  assert(
    (main.app.security.dangerousDisableAssetCspModification || []).includes("style-src"),
    "主程序未关闭 style-src 哈希注入，Chakra/Emotion 运行时样式会被 CSP 拦截",
  );
  assert(main.app?.security?.assetProtocol?.enable === false, "未使用的 assetProtocol 仍启用");
  assert(!String(win.additionalBrowserArgs || "").includes("msSmartScreenProtection"), "浏览器参数仍禁用 SmartScreen");
  const caps = readJson(path.join(ROOT, "src-tauri", "capabilities", "default.json"));
  const permissions = caps.permissions || [];
  assert(!permissions.includes("fs:default"), "能力表仍开放未使用的 fs:default");
  assert(!permissions.some((p) => String(p).startsWith("opener:")), "能力表仍开放宽泛 opener 权限");
  const installer = readJson(path.join(ROOT, "installer", "src-tauri", "tauri.conf.json"));
  assert(typeof installer.app?.security?.csp === "string", "安装器缺少显式 CSP");
  assert(
    (installer.app.security.dangerousDisableAssetCspModification || []).includes("style-src"),
    "安装器未关闭 style-src 哈希注入，运行时样式会被 CSP 拦截",
  );
}

function checkDependencyBaseline() {
  for (const lockFile of [
    path.join(ROOT, "package-lock.json"),
    path.join(ROOT, "bun.lock"),
    path.join(ROOT, "installer", "package-lock.json"),
    path.join(ROOT, "installer", "bun.lock"),
  ]) {
    const text = fs.readFileSync(lockFile, "utf8");
    assert(!text.includes("registry.npmmirror.com"), `${path.relative(ROOT, lockFile)} 仍指向第三方 npm 镜像`);
  }
  const mainLock = fs.readFileSync(path.join(ROOT, "src-tauri", "Cargo.lock"), "utf8");
  assert(!/name = "serde_json"\r?\nversion = "1\.0\.149"/.test(mainLock), "serde_json 仍为存在审计命中的 1.0.149");
  assert(!/name = "zstd"\r?\nversion = "0\.13\.3"/.test(mainLock), "zstd 仍为旧版本 0.13.3");
  assert(!/name = "crypto-hash"\r?\n/.test(mainLock), "librqbit 仍启用未维护的 crypto-hash");
  assert(!/name = "ringbuf"\r?\nversion = "0\.4\./.test(mainLock), "ringbuf 仍为有内存安全公告的 0.4.x");
  const installerLock = fs.readFileSync(path.join(ROOT, "installer", "src-tauri", "Cargo.lock"), "utf8");
  const zipVersion = installerLock.match(/name = "zip"\r?\nversion = "([^"]+)"/)?.[1] || "";
  assert(Number.parseInt(zipVersion, 10) >= 9, `安装器 zip 仍为存在公告的旧版本 ${zipVersion || "(缺失)"}`);
  const npmLock = readJson(path.join(ROOT, "package-lock.json"));
  const crossSpawn = npmLock.packages?.["node_modules/cross-spawn"]?.version || "";
  const [csMajor, csMinor, csPatch] = crossSpawn.split(".").map((v) => Number.parseInt(v, 10));
  const crossSpawnFixed =
    !crossSpawn ||
    csMajor > 7 ||
    (csMajor === 7 && (csMinor > 1 || (csMinor === 1 && csPatch >= 1)));
  assert(crossSpawnFixed, `cross-spawn 仍为漏洞版本 ${crossSpawn}`);
  const bunLock = fs.readFileSync(path.join(ROOT, "bun.lock"), "utf8");
  for (const name of ["cross-spawn", "@tauri-apps/api", "@tauri-apps/plugin-dialog", "eslint"]) {
    const npmVersion = npmLock.packages?.[`node_modules/${name}`]?.version || "";
    const escaped = name.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
    const bunVersion = bunLock.match(new RegExp(`"${escaped}": \\["${escaped}@([^"]+)"`))?.[1] || "";
    assert(npmVersion === bunVersion, `bun.lock 与 package-lock 的 ${name} 版本不一致: ${bunVersion} != ${npmVersion}`);
  }
}

function checkSignatures() {
  const exes = artifactNames.filter((name) => name.toLowerCase().endsWith(".exe"));
  const quoted = exes.map((name) => `'${path.join(OUT, name).replace(/'/g, "''")}'`);
  if (requireSign) {
    const command = quoted
      .map((file) => `Import-Module Microsoft.PowerShell.Security -ErrorAction Stop; $s=Get-AuthenticodeSignature -LiteralPath ${file}; Write-Output ("{0}|{1}" -f $s.Status, $s.SignerCertificate.Subject)`)
      .join("; ");
    const output = execFileSync("powershell", ["-NoProfile", "-Command", command], {
      encoding: "utf8",
      stdio: ["ignore", "pipe", "pipe"],
    }).trim();
    const rows = output.split(/\r?\n/).filter(Boolean);
    const allValid = rows.length === exes.length && rows.every((row) => row.startsWith("Valid|"));
    assert(allValid, `Authenticode 未全部有效: ${rows.join(" ; ") || "无输出"}`);
  } else {
    const command = quoted
      .map((file) => `try { $c=[System.Security.Cryptography.X509Certificates.X509Certificate]::CreateFromSignedFile(${file}); Write-Output "Present|" } catch { Write-Output "NotSigned|" }`)
      .join("; ");
    const output = execFileSync("powershell", ["-NoProfile", "-Command", command], {
      encoding: "utf8",
      stdio: ["ignore", "pipe", "pipe"],
    }).trim();
    const present = output.split(/\r?\n/).filter((row) => row.startsWith("Present|")).length;
    notes.push(
      present === exes.length
        ? "Authenticode：检测到签名证书（未启用 --require-sign，未做信任链放行）"
        : `Authenticode：${exes.length - present}/${exes.length} 个 EXE 未签名（未配置受信任证书）`,
    );
  }
}

if (!fs.existsSync(OUT)) fail(`发行目录不存在: ${OUT}`);
if (failures.length === 0) {
  for (const name of artifactNames) {
    const file = path.join(OUT, name);
    if (!fs.existsSync(file)) {
      fail(`缺少发行产物: ${name}`);
      continue;
    }
    const hash = sha256(file);
    const sidecar = parseShaSidecar(`${file}.sha256`);
    assert(/^[0-9a-f]{64}$/.test(sidecar), `${name}.sha256 缺失或不是小写十六进制`);
    assert(sidecar === hash, `${name}.sha256 与最终产物不一致`);
  }
  const payloadMain = fs
    .readFileSync(path.join(ROOT, "installer", "src-tauri", "payload-main.sha256"), "utf8")
    .trim()
    .split(/\s+/)[0]
    .toLowerCase();
  const portableHash = sha256(path.join(OUT, artifactNames[1]));
  assert(payloadMain === portableHash, "安装载荷主程序哈希与最终绿色版不一致");
  const payloadZipHash = sha256(path.join(ROOT, "installer", "src-tauri", "payload.zip"));
  const payloadManifest = fs
    .readFileSync(path.join(ROOT, "installer", "src-tauri", "payload.sha256"), "utf8")
    .trim()
    .split(/\s+/)[0]
    .toLowerCase();
  assert(payloadZipHash === payloadManifest, "安装器内嵌 payload.sha256 与 payload.zip 不一致");

  checkExactZip(path.join(OUT, artifactNames[2]), false);
  checkExactZip(path.join(OUT, artifactNames[3]), true);
  checkTauriConfig();
  checkDependencyBaseline();
  checkSignatures();

  const summary = fs.readFileSync(path.join(OUT, "SHA256值.txt"), "utf8").toLowerCase();
  for (const name of artifactNames) {
    const hash = sha256(path.join(OUT, name));
    assert(summary.includes(name.toLowerCase()) && summary.includes(hash), `SHA256值.txt 缺少 ${name} 的最终哈希`);
  }

  const site = path.join(WORKSPACE, "官网源码");
  const meta = readJson(path.join(site, "version.json"));
  assert(meta.version === version, "官网 version.json 版本不一致");
  assert(meta.files?.length === artifactNames.length, "官网 version.json 文件数量不一致");
  for (const name of artifactNames) {
    const entry = meta.files.find((f) => f.name === name);
    assert(Boolean(entry), `官网 version.json 缺少 ${name}`);
    if (entry) {
      const outHash = sha256(path.join(OUT, name));
      assert(entry.size === fs.statSync(path.join(OUT, name)).size, `官网大小不一致: ${name}`);
      assert(entry.sha256 === outHash, `官网哈希不一致: ${name}`);
      const siteCopy = path.join(site, "releases", `v${version}`, name);
      assert(fs.existsSync(siteCopy) && sha256(siteCopy) === outHash, `官网 release 副本不一致: ${name}`);
    }
  }
  const siteJs = fs.readFileSync(path.join(site, "assets", "js", "site.js"), "utf8");
  for (const name of artifactNames) {
    assert(siteJs.includes(sha256(path.join(OUT, name))), `site.js 回退数据缺少 ${name} 的哈希`);
  }

  for (const rel of [
    "文档/协议/使用协议.md",
    "文档/协议/NOTICE.md",
    "文档/协议/LICENSE.md",
    "文档/协议/LICENSE.md",
    "文档/协议/LICENSES/AGPL-3.0.txt",
    "文档/协议/LICENSES/OFL-1.1.txt",
  ]) {
    assert(fs.existsSync(path.join(WORKSPACE, rel)), `安装随附许可/文档缺失: ${rel}`);
  }
  assert(
    !fs.existsSync(path.join(ROOT, "assets", "fonts", "AiDianFengYaHei.ttf")),
    "许可不明的 AiDianFengYaHei.ttf 仍留在发行源码",
  );
}

for (const note of notes) console.log(`[verify] ${note}`);
if (failures.length > 0) {
  for (const message of failures) console.error(`[verify] FAIL: ${message}`);
  process.exit(1);
}
const files = artifactNames.map((name) => path.join(OUT, name));
const total = files.reduce((sum, file) => sum + fs.statSync(file).size, 0);
console.log(`[verify] OK: v${version} · ${files.length} 个主产物 · ${total} bytes`);
