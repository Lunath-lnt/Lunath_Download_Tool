#!/usr/bin/env node
/**
 * 打包脚本：同时产出「安装版」与「绿色版」。
 *
 *   node scripts/build-release.mjs
 *
 * 产物在 ../发布版/：
 *   - Lunath Download Tool 安装程序.exe   安装版（自带 payload，双击即装）
 *   - Lunath Download Tool 绿色版.zip      绿色版（解压即用）
 *
 * 安装版做法：安装器 exe 与主程序 exe 放在同一目录，安装器启动时把
 * 旁边的 payload 复制到用户目录并建快捷方式。
 */
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { execFileSync } from "node:child_process";

// npm 在部分机器上是坏的（Cannot find module './cache/policy.js'），
// 一律用 bun 跑前端构建。bun 不在 PATH 时回落到 npm。
const PKG_RUNNER = (() => {
  try {
    execFileSync("bun", ["--version"], { stdio: "ignore", shell: true });
    return "bun";
  } catch {
    return "npm";
  }
})();
console.log("前端构建工具:", PKG_RUNNER);

const HERE = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(HERE, "..");
const OUT = path.resolve(ROOT, "..", "发布版");
const TAURI_DIR = path.join(ROOT, "src-tauri");
const INSTALLER_DIR = path.join(ROOT, "installer");
const INSTALLER_TAURI = path.join(INSTALLER_DIR, "src-tauri");

const PAYLOAD_NAME = "Lunath Download Tool.exe";
const INSTALLER_NAME = "Lunath Download Tool 安装程序.exe";

function sh(cmd, args, cwd) {
  console.log(`> ${cmd} ${args.join(" ")}`);
  execFileSync(cmd, args, { cwd, stdio: "inherit", shell: true });
}

function exists(p) {
  return fs.existsSync(p);
}

fs.mkdirSync(OUT, { recursive: true });

// ── 1. 前端产物 ──
const dist = path.join(ROOT, "dist");
if (!exists(dist)) {
  console.log("前端 dist 不存在，先构建前端…");
  sh(PKG_RUNNER, ["run", "build"], ROOT);
}

// ── 2. 主程序（release，带 custom-protocol 才能内嵌前端资源）──
// 图标变更后必须让 build.rs 重跑，否则 exe 里的资源图标仍是旧的。
const mainBuildRs = path.join(TAURI_DIR, "build.rs");
if (exists(mainBuildRs)) {
  const now = new Date();
  fs.utimesSync(mainBuildRs, now, now);
}
console.log("构建主程序…");
sh("cargo", ["build", "--release", "--features", "custom-protocol"], TAURI_DIR);

const payloadSrc = path.join(TAURI_DIR, "target", "release", "lunath-download-tool.exe");
if (!exists(payloadSrc)) {
  console.error("主程序构建产物不存在:", payloadSrc);
  process.exit(1);
}

// ── 3. 安装器前端 ──
console.log("构建安装器前端…");
sh(PKG_RUNNER, ["run", "build"], INSTALLER_DIR);

// 图标变更后必须让 build.rs 重跑，否则 exe 里的资源图标仍是旧的
// （tauri-build 只在 build.rs 自身变化时重新注入图标资源）。
const installerBuildRs = path.join(INSTALLER_TAURI, "build.rs");
if (exists(installerBuildRs)) {
  const now = new Date();
  fs.utimesSync(installerBuildRs, now, now);
}

console.log("构建安装器…");
sh("cargo", ["build", "--release", "--features", "custom-protocol"], INSTALLER_TAURI);

const installerSrc = path.join(INSTALLER_TAURI, "target", "release", "lunath-download-tool-installer.exe");
if (!exists(installerSrc)) {
  console.error("安装器构建产物不存在:", installerSrc);
  process.exit(1);
}

// ── 4. 产出：安装版 ──
const installerOut = path.join(OUT, INSTALLER_NAME);
fs.copyFileSync(installerSrc, installerOut);
// payload 必须和安装器同目录，安装器才能找到它
fs.copyFileSync(payloadSrc, path.join(OUT, PAYLOAD_NAME));
console.log("✓ 安装版:", installerOut);

// ── 5. 产出：绿色版 ──
const portableDir = path.join(OUT, "Lunath Download Tool 绿色版");
fs.rmSync(portableDir, { recursive: true, force: true });
fs.mkdirSync(portableDir, { recursive: true });
fs.copyFileSync(payloadSrc, path.join(portableDir, PAYLOAD_NAME));
// 浏览器扩展一并带上，方便用户直接装
const extSrc = path.resolve(ROOT, "..", "浏览器扩展");
if (exists(extSrc)) {
  fs.cpSync(extSrc, path.join(portableDir, "浏览器扩展"), { recursive: true });
}
console.log("✓ 绿色版目录:", portableDir);

// ── 6. 校验 ──
const sha = (p) => execFileSync("certutil", ["-hashfile", p, "SHA256"], { encoding: "utf8" })
  .split("\n").filter(l => /^[0-9A-F]{64}$/i.test(l.trim())).map(l => l.trim())[0] || "";
const shaInstaller = sha(installerOut);
const shaPayload = sha(path.join(OUT, PAYLOAD_NAME));
console.log("\n=== 发布版清单 ===");
console.log(`安装程序 : ${INSTALLER_NAME}`);
console.log(`  SHA256 : ${shaInstaller}`);
console.log(`主程序 : ${PAYLOAD_NAME}`);
console.log(`  SHA256 : ${shaPayload}`);
console.log(`绿色版 : Lunath Download Tool 绿色版/`);
console.log("\n完成");
