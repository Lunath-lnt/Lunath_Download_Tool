#!/usr/bin/env node
/**
 * 生成 Chromium 与 Firefox 扩展发行 ZIP。
 *
 * 只接受显式白名单，tests/说明.md 永远不会混入。两个包使用同一套运行时代码，
 * 分别采用各自 manifest；公开 ZIP 的 runtime-config.js 必须保持空令牌。
 */
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(HERE, "..");
const EXT = path.resolve(ROOT, "..", "扩展源码", "浏览器扩展");
const pkg = JSON.parse(fs.readFileSync(path.join(ROOT, "package.json"), "utf8"));
const version = pkg.version;
const outArg = process.argv.indexOf("--out");
const OUT = path.resolve(outArg >= 0 && process.argv[outArg + 1] ? process.argv[outArg + 1] : path.join(ROOT, "..", "发行版"));

const COMMON_FILES = [
  "background.js",
  "runtime-config.js",
  "popup.html",
  "popup.js",
  "options.html",
  "options.js",
  "icons/16.png",
  "icons/32.png",
  "icons/48.png",
  "icons/128.png",
];
const CHROMIUM_MANIFEST = "manifest.json";
const FIREFOX_MANIFEST = "manifest.firefox.json";
const EXPECTED_PERMISSIONS = ["downloads", "storage", "alarms", "contextMenus", "cookies"];

function fail(message) {
  console.error(`[ext-build] ${message}`);
  process.exit(1);
}

function read(file) {
  try {
    return fs.readFileSync(path.join(EXT, file));
  } catch (e) {
    fail(`缺少扩展源文件 ${file}: ${e.message}`);
  }
}

function validateManifest(name, bytes) {
  let manifest;
  try {
    manifest = JSON.parse(bytes.toString("utf8"));
  } catch (e) {
    fail(`${name} 不是有效 JSON: ${e.message}`);
  }
  if (manifest.version !== version || manifest.version_name !== version) {
    fail(`${name} 版本 ${manifest.version}/${manifest.version_name} 与项目 ${version} 不一致`);
  }
  if (manifest.manifest_version !== 3) fail(`${name} 必须为 Manifest V3`);
  for (const permission of EXPECTED_PERMISSIONS) {
    if (!Array.isArray(manifest.permissions) || !manifest.permissions.includes(permission)) {
      fail(`${name} 缺少已披露权限 ${permission}`);
    }
  }
}

function assertPublicRuntimeConfig(bytes) {
  const text = bytes.toString("utf8");
  if (!/token\s*:\s*""/.test(text)) {
    fail("公开扩展包 runtime-config.js 含非空令牌，已停止打包");
  }
  if (/bridgeToken\s*:\s*["'][^"']+["']/.test(text)) {
    fail("公开扩展包疑似包含本机令牌");
  }
}

function crc32(buf) {
  let crc = 0xffffffff;
  for (const byte of buf) {
    crc ^= byte;
    for (let i = 0; i < 8; i++) {
      crc = (crc >>> 1) ^ (0xedb88320 & -(crc & 1));
    }
  }
  return (crc ^ 0xffffffff) >>> 0;
}

function makeZip(entries) {
  const chunks = [];
  const central = [];
  let offset = 0;
  const dosTime = 0;
  const dosDate = ((2026 - 1980) << 9) | (1 << 5) | 1;
  for (const { name, data } of entries) {
    const nameBytes = Buffer.from(name, "utf8");
    const local = Buffer.alloc(30);
    local.writeUInt32LE(0x04034b50, 0);
    local.writeUInt16LE(20, 4);
    local.writeUInt16LE(0x0800, 6);
    local.writeUInt16LE(0, 8);
    local.writeUInt16LE(dosTime, 10);
    local.writeUInt16LE(dosDate, 12);
    local.writeUInt32LE(crc32(data), 14);
    local.writeUInt32LE(data.length, 18);
    local.writeUInt32LE(data.length, 22);
    local.writeUInt16LE(nameBytes.length, 26);
    local.writeUInt16LE(0, 28);

    const centralHeader = Buffer.alloc(46);
    centralHeader.writeUInt32LE(0x02014b50, 0);
    centralHeader.writeUInt16LE(20, 4);
    centralHeader.writeUInt16LE(20, 6);
    centralHeader.writeUInt16LE(0x0800, 8);
    centralHeader.writeUInt16LE(0, 10);
    centralHeader.writeUInt16LE(dosTime, 12);
    centralHeader.writeUInt16LE(dosDate, 14);
    centralHeader.writeUInt32LE(crc32(data), 16);
    centralHeader.writeUInt32LE(data.length, 20);
    centralHeader.writeUInt32LE(data.length, 24);
    centralHeader.writeUInt16LE(nameBytes.length, 28);
    centralHeader.writeUInt16LE(0, 30);
    centralHeader.writeUInt16LE(0, 32);
    centralHeader.writeUInt16LE(0, 34);
    centralHeader.writeUInt16LE(0, 36);
    centralHeader.writeUInt32LE(0, 38);
    centralHeader.writeUInt32LE(offset, 42);

    chunks.push(local, nameBytes, data);
    central.push(centralHeader, nameBytes);
    offset += local.length + nameBytes.length + data.length;
  }
  const centralSize = central.reduce((sum, part) => sum + part.length, 0);
  const end = Buffer.alloc(22);
  end.writeUInt32LE(0x06054b50, 0);
  end.writeUInt16LE(0, 4);
  end.writeUInt16LE(0, 6);
  end.writeUInt16LE(entries.length, 8);
  end.writeUInt16LE(entries.length, 10);
  end.writeUInt32LE(centralSize, 12);
  end.writeUInt32LE(offset, 16);
  end.writeUInt16LE(0, 20);
  return Buffer.concat([...chunks, ...central, end]);
}

function buildPackage(kind) {
  const sourceManifest = kind === "firefox" ? FIREFOX_MANIFEST : CHROMIUM_MANIFEST;
  const runtime = read("runtime-config.js");
  assertPublicRuntimeConfig(runtime);
  const manifest = read(sourceManifest);
  validateManifest(sourceManifest, manifest);

  const entries = [{ name: "manifest.json", data: manifest }];
  for (const rel of COMMON_FILES) {
    entries.push({ name: rel, data: rel === "runtime-config.js" ? runtime : read(rel) });
  }
  entries.sort((a, b) => a.name.localeCompare(b.name));

  if (entries.some((e) => e.name.startsWith("/") || e.name.includes("\\") || e.name.split("/").includes(".."))) {
    fail("扩展包出现非法路径");
  }
  if (entries.some((e) => /(^|\/)(tests?|说明\.md)(\/|$)/i.test(e.name))) {
    fail("扩展包混入了测试或说明文档");
  }
  const zip = makeZip(entries);
  const suffix = kind === "firefox" ? "-Firefox" : "";
  const name = `Lunath-Extension-${version}${suffix}.zip`;
  const output = path.join(OUT, name);
  fs.mkdirSync(OUT, { recursive: true });
  fs.writeFileSync(output, zip);
  console.log(`[ext-build] ${name} (${entries.length} files, ${zip.length} bytes)`);
}

// 写出任何包之前先完成两种清单与公开运行配置预检，避免第二个包失败时已覆盖第一个包。
assertPublicRuntimeConfig(read("runtime-config.js"));
validateManifest(CHROMIUM_MANIFEST, read(CHROMIUM_MANIFEST));
validateManifest(FIREFOX_MANIFEST, read(FIREFOX_MANIFEST));
fs.mkdirSync(OUT, { recursive: true });
buildPackage("chromium");
buildPackage("firefox");
