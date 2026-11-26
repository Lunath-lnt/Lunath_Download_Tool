#!/usr/bin/env node
/* Lunath Download Tool 版本号唯一来源同步器
 *
 * 版本号只在 package.json 里手写一次，其余文件由本脚本注入，
 * 避免多文件手写漂移（历史上出现过 package.json 与 tauri.conf 版本不一致）。
 *
 *   node scripts/sync-version.mjs           写入（已一致则不落盘）
 *   node scripts/sync-version.mjs --check   只校验，不一致就 exit 1（发版前置门）
 *   node scripts/sync-version.mjs 1.0.1    先把真值写成 1.0.1，再同步全部文件
 */
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

const TARGETS = [
  { file: "src-tauri/tauri.conf.json", kind: "json-field", label: "Tauri 配置" },
  { file: "src-tauri/Cargo.toml", kind: "cargo-package", label: "Cargo 清单" },
  { file: "src-tauri/Cargo.lock", kind: "cargo-lock", pkg: "lunath-download-tool", label: "Cargo 锁" },
  { file: "installer-nsis/installer.nsi", kind: "nsi-define", label: "NSIS 安装脚本" },
  { file: "installer/package.json", kind: "json-field", label: "自解压安装器 npm 清单" },
  { file: "installer/src-tauri/tauri.conf.json", kind: "json-field", label: "自解压安装器 Tauri 配置" },
  { file: "installer/src-tauri/Cargo.toml", kind: "cargo-package", label: "自解压安装器 Cargo 清单" },
  { file: "installer/src-tauri/Cargo.lock", kind: "cargo-lock", pkg: "lunath-download-tool-installer", label: "自解压安装器 Cargo 锁" },
  { file: "package-lock.json", kind: "npm-lock", label: "npm 锁" },
  { file: "installer/package-lock.json", kind: "npm-lock", label: "安装器 npm 锁" },
];

const SEMVER = /^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$/;

function readJSON(rel) {
  return JSON.parse(fs.readFileSync(path.join(ROOT, rel), "utf8"));
}

function fail(msg) {
  console.error(`[version] ${msg}`);
  process.exit(1);
}

// Cargo.lock 里的包名必须先核实，写错名字会让 --check 永远查不到而静默放行
function assertLockPackages() {
  for (const t of TARGETS) {
    if (t.kind !== "cargo-lock") continue;
    const p = path.join(ROOT, t.file);
    if (!fs.existsSync(p)) {
      fail(`${t.file} 不存在：${t.label}（新克隆需先 cargo fetch 生成锁文件）`);
    }
    const text = fs.readFileSync(p, "utf8");
    if (!lockRe(t.pkg).test(text)) {
      fail(`${t.file} 中匹配不到 ${t.pkg} 的 name+version 块 —— 包名写错或锁文件被改写过`);
    }
  }
}

// 仓库文件可能是 CRLF，正则必须容忍 \r
// 包名里的 '-' 在正则里不是元字符，但保险起见做转义
function lockRe(pkg) {
  const esc = pkg.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  return new RegExp(`(\\[\\[package\\]\\]\\r?\\nname = "${esc}"\\r?\\nversion = ")([^"]*)"`);
}

function readVersion(rel, kind) {
  const p = path.join(ROOT, rel);
  if (!fs.existsSync(p)) return null;
  const text = fs.readFileSync(p, "utf8");
  if (kind === "json-field") return JSON.parse(text).version ?? null;
  if (kind === "cargo-package") {
    const m = text.match(/^version\s*=\s*"([^"]+)"/m);
    return m ? m[1] : null;
  }
  if (kind === "cargo-lock") {
    const t = TARGETS.find((x) => x.file === rel);
    const m = text.match(lockRe(t.pkg));
    return m ? m[2] : null;   // 组1=前缀，组2=版本号本体
  }
  if (kind === "npm-lock") {
    const json = JSON.parse(text);
    return json.version ?? json.packages?.[""]?.version ?? null;
  }
  if (kind === "nsi-define") {
    const m = text.match(/^!define APP_VERSION\s+"([^"]+)"/m);
    return m ? m[1] : null;
  }
  return null;
}

function writeVersion(rel, kind, version) {
  const p = path.join(ROOT, rel);
  const text = fs.readFileSync(p, "utf8");
  let next = text;
  if (kind === "json-field") {
    const eol = text.includes("\r\n") ? "\r\n" : "\n";
    next = text.replace(
      /^([ \t]*)"version":[ \t]*"[^"]*"(,?)[ \t]*\r?$/m,
      (_m, indent, comma) => `${indent}"version": "${version}"${comma}${eol}`,
    );
  } else if (kind === "cargo-package") {
    next = text.replace(/^version\s*=\s*"[^"]*"/m, `version = "${version}"`);
  } else if (kind === "cargo-lock") {
    const t = TARGETS.find((x) => x.file === rel);
    next = text.replace(lockRe(t.pkg), (_m, head) => `${head}${version}"`);
  } else if (kind === "npm-lock") {
    const marker = '  "packages":';
    const at = text.indexOf(marker);
    if (at < 0) return false;
    const update = (part) => part.replace(/^([ \t]*"version":[ \t]*)"[^"]*"/m, `$1"${version}"`);
    next = update(text.slice(0, at)) + text.slice(at, at + marker.length) + update(text.slice(at + marker.length));
  } else if (kind === "nsi-define") {
    next = text.replace(/^(!define APP_VERSION\s+)"[^"]*"/m, `$1"${version}"`);
  }
  if (next === text) return false;
  fs.writeFileSync(p, next, "utf8");
  return true;
}

const checkOnly = process.argv.includes("--check");
const setArg = process.argv.slice(2).find((a) => !a.startsWith("-"));

const pkg = readJSON("package.json");

if (setArg) {
  if (!SEMVER.test(setArg)) fail(`版本号不是 x.y.z 形式: ${setArg}`);
  if (!checkOnly) writeVersion("package.json", "json-field", setArg);
  pkg.version = setArg;
}

const want = pkg.version;
if (!SEMVER.test(want || "")) fail(`package.json 的 version 不是 x.y.z: ${want}`);

assertLockPackages();

const drift = [];
const changed = [];
for (const t of TARGETS) {
  const p = path.join(ROOT, t.file);
  if (!fs.existsSync(p)) {
    drift.push(`${t.file} 缺失`);
    continue;
  }
  const have = readVersion(t.file, t.kind);
  if (have === want) continue;
  if (checkOnly) {
    drift.push(`${t.file} = ${have ?? "(读不到)"}  应为 ${want}   [${t.label}]`);
  } else if (writeVersion(t.file, t.kind, want)) {
    changed.push(`${t.file}: ${have} -> ${want}`);
  }
}

if (checkOnly) {
  if (drift.length) {
    console.error(`[version] 真值 ${want}，但以下文件不一致（运行 npm run version:set 修正）:`);
    drift.forEach((d) => console.error("  - " + d));
    process.exit(1);
  }
  console.log(`[version] 一致: ${want}（${TARGETS.length} 处）`);
} else {
  if (changed.length) {
    console.log(`[version] 真值 ${want}，已同步 ${changed.length} 个文件:`);
    changed.forEach((c) => console.log("  - " + c));
  } else {
    console.log(`[version] 全部已是 ${want}，无需改动`);
  }
  if (drift.length) {
    drift.forEach((d) => console.error("[version] 未解决: " + d));
    process.exit(1);
  }
}
