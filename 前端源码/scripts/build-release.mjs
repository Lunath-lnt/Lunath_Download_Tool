#!/usr/bin/env node
/**
 * 打包脚本：产出「NSIS 安装程序」与「绿色版」。
 *
 *   node scripts/build-release.mjs            # 全量：图标 → 前端 → 主程序 → 安装包 → 绿色版
 *   node scripts/build-release.mjs --no-icon  # 跳过图标重绘
 *
 * 产物在 ../发布版/：
 *   - Lunath Download Tool v1.0.0 安装程序.exe      （NSIS 成品安装包，自带许可协议页）
 *   - Lunath Download Tool v1.0.0 绿色版/           （解压即用，含浏览器扩展与许可文件）
 *   - Lunath Download Tool v1.0.0 绿色版.zip
 *
 * 与旧做法的区别：安装程序不再自己实现解压与快捷方式，而是交给 NSIS
 * （成熟安装器），许可证页、组件勾选、卸载项都由 NSIS 提供。
 *
 * 注意：npm 在这台机器上是坏的（Cannot find module './cache/policy.js'），一律用 bun。
 */
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { execFileSync } from "node:child_process";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(HERE, "..");            // 前端源码/
const WORKSPACE = path.resolve(ROOT, "..");       // 项目根
const OUT = path.join(WORKSPACE, "发布版");
const TAURI_DIR = path.join(ROOT, "src-tauri");
const NSIS_DIR = path.join(ROOT, "installer-nsis");
const STAGE = path.join(os.tmpdir(), "agent-lunath-installer");

const pkg = JSON.parse(fs.readFileSync(path.join(ROOT, "package.json"), "utf8"));
const VERSION = pkg.version;
const APP_EXE = "Lunath Download Tool.exe";
const INSTALLER_NAME = `Lunath Download Tool v${VERSION} 安装程序.exe`;
const PORTABLE_NAME = `Lunath Download Tool v${VERSION} 绿色版`;

const MAKENSIS =
  process.env.NSIS_MAKENSIS || "C:/Program Files (x86)/NSIS/makensis.exe";

const PKG_RUNNER = (() => {
  try {
    execFileSync("bun", ["--version"], { stdio: "ignore", shell: true });
    return "bun";
  } catch {
    return "npm";
  }
})();

const skipIcon = process.argv.includes("--no-icon");
// 只重打安装包/绿色版，复用上一次的 release 产物（改 NSIS 脚本或许可文本时用，省 2 分钟编译）
const skipCargo = process.argv.includes("--no-cargo");

function sh(cmd, args, cwd) {
  console.log(`> ${cmd} ${args.join(" ")}`);
  execFileSync(cmd, args, { cwd, stdio: "inherit", shell: false });
}

function exists(p) {
  return fs.existsSync(p);
}

/** 复制文件/目录，覆盖同名项，不做任何删除。 */
function copy(src, dst) {
  fs.mkdirSync(path.dirname(dst), { recursive: true });
  fs.cpSync(src, dst, { recursive: true, force: true });
}

/** Markdown → 纯文本：安装程序的许可页只吃纯文本。 */
function mdToText(md) {
  return md
    .replace(/^\s*#{1,6}\s*/gm, "")
    .replace(/^\s*>\s?/gm, "")
    .replace(/\*\*(.+?)\*\*/g, "$1")
    .replace(/`(.+?)`/g, "$1")
    .replace(/\[([^\]]+)\]\(([^)]+)\)/g, "$1（$2）")
    .replace(/^\s*\|\s*/gm, "")
    .replace(/\s*\|\s*$/gm, "")
    .replace(/^---+$/gm, "")
    .replace(/\n{3,}/g, "\n\n");
}

// ── 0. 环境检查 ──────────────────────────────────────────────────────────
if (!exists(MAKENSIS)) {
  console.error("找不到 NSIS 的 makensis：", MAKENSIS);
  console.error("装 NSIS 3.x，或用环境变量 NSIS_MAKENSIS 指定路径。");
  process.exit(1);
}
console.log("版本:", VERSION, "| 包管理器:", PKG_RUNNER, "| NSIS:", MAKENSIS);

// ── 1. 图标（所有图标位同一母版）────────────────────────────────────────
if (!skipIcon) {
  console.log("\n[1/7] 重绘图标…");
  sh(PKG_RUNNER, ["run", "icon:build"], ROOT);
} else {
  console.log("\n[1/7] 跳过图标（--no-icon）");
}

// ── 2. 前端 ──────────────────────────────────────────────────────────────
console.log("\n[2/7] 构建前端…");
sh(PKG_RUNNER, ["run", "build"], ROOT);

// ── 3. 主程序（release，必须带 custom-protocol 才能内嵌前端资源）──────────
console.log("\n[3/7] 构建主程序（-j 8，留出余量）…");
if (skipCargo) {
  console.log("  跳过 cargo（--no-cargo），复用上一次的 release 产物");
} else {
  // 图标变更后必须让 build.rs 重跑，否则 exe 里的资源图标还是旧的
  const buildRs = path.join(TAURI_DIR, "build.rs");
  if (exists(buildRs)) {
    const now = new Date();
    fs.utimesSync(buildRs, now, now);
  }
  sh("cargo", ["build", "--release", "--features", "custom-protocol", "-j", "8"], TAURI_DIR);
}

const payloadSrc = path.join(TAURI_DIR, "target", "release", "lunath-download-tool.exe");
if (!exists(payloadSrc)) {
  console.error("主程序构建产物不存在:", payloadSrc);
  process.exit(1);
}

// ── 4. 暂存目录（NSIS 的输入）───────────────────────────────────────────
console.log("\n[4/7] 准备安装包素材…");
fs.mkdirSync(STAGE, { recursive: true });
copy(payloadSrc, path.join(STAGE, APP_EXE));
copy(path.join(WORKSPACE, "浏览器扩展"), path.join(STAGE, "浏览器扩展"));
copy(path.join(WORKSPACE, "LICENSE"), path.join(STAGE, "LICENSE"));
copy(path.join(WORKSPACE, "NOTICE"), path.join(STAGE, "NOTICE"));
copy(path.join(WORKSPACE, "版权与开源许可说明.md"), path.join(STAGE, "版权与开源许可说明.md"));
copy(path.join(WORKSPACE, "LICENSES"), path.join(STAGE, "LICENSES"));
copy(path.join(WORKSPACE, "文档", "README.md"), path.join(STAGE, "README.md"));
copy(path.join(WORKSPACE, "文档", "使用协议.md"), path.join(STAGE, "使用协议.txt"));
copy(
  path.join(WORKSPACE, "文档", `Lunath_Download_Tool_v${VERSION}更新日志.txt`),
  path.join(STAGE, "更新日志.txt")
);

// 许可页用的纯文本：使用协议正文 + 开源许可提示
const agreement = mdToText(fs.readFileSync(path.join(WORKSPACE, "文档", "使用协议.md"), "utf8"));
// ⚠️ 必须带 UTF-8 BOM：NSIS 的 FileRead 靠 BOM 判断编码，
// 没有 BOM 时中文会按系统 ANSI 码页解码，许可页与「关于」页会显示成乱码。
const BOM = "﻿";
fs.writeFileSync(
  path.join(STAGE, "使用协议.txt"),
  BOM + agreement,
  "utf8"
);
fs.writeFileSync(
  path.join(STAGE, "LICENSE.txt"),
  BOM +
    [
      `Lunath Download Tool ${VERSION} 最终用户使用协议`,
      "Copyright (C) 2026 Lunath",
      "主许可 GNU General Public License v3.0（SPDX：GPL-3.0-only）。",
      "本程序是自由软件，本协议不替代、不缩减 GPL-3.0 授予你的任何权利。",
      "",
      agreement.trimEnd(),
      "",
      "开源许可全文",
      "GNU General Public License v3.0：LICENSES/GPL-3.0.txt（安装目录内）",
      "GNU Affero General Public License v3.0：LICENSES/AGPL-3.0.txt（安装目录内）",
      "第三方组件清单：NOTICE（安装目录内）",
      "",
    ].join("\r\n"),
  "utf8"
);


// ── 5. 编译安装程序（NSIS）──────────────────────────────────────────────
console.log("\n[5/7] 编译 NSIS 安装程序…");
// ⚠️ installer.nsi 必须是 UTF-8 with BOM：NSIS 靠 BOM 判断编码，
// 没有 BOM 时按系统 ANSI 解析，脚本里的中文会直接报 "Bad text encoding"。
// 编辑器/工具很容易把 BOM 吃掉，所以这里每次编译前自愈一次。
const nsiPath = path.join(NSIS_DIR, "installer.nsi");
{
  const buf = fs.readFileSync(nsiPath);
  if (!(buf[0] === 0xef && buf[1] === 0xbb && buf[2] === 0xbf)) {
    fs.writeFileSync(nsiPath, Buffer.concat([Buffer.from([0xef, 0xbb, 0xbf]), buf]));
    console.log("  已为 installer.nsi 补回 UTF-8 BOM");
  }
}
const outDir = path.join(STAGE, "..", "out");
fs.rmSync(outDir, { recursive: true, force: true });
fs.mkdirSync(outDir, { recursive: true });   // makensis 不会自己建输出目录
sh(MAKENSIS, ["/DBUILD_DIR=" + STAGE, "installer.nsi"], NSIS_DIR);

const builtInstaller = path.join(STAGE, "..", "out", "installer.exe");
if (!exists(builtInstaller)) {
  console.error("NSIS 没有产出安装程序:", builtInstaller);
  process.exit(1);
}
fs.mkdirSync(OUT, { recursive: true });
const installerOut = path.join(OUT, INSTALLER_NAME);
fs.copyFileSync(builtInstaller, installerOut);
console.log("✓ 安装程序:", installerOut);

// ── 6. 绿色版 ────────────────────────────────────────────────────────────
console.log("\n[6/7] 组装绿色版…");
const portableDir = path.join(OUT, PORTABLE_NAME);
fs.mkdirSync(portableDir, { recursive: true });
copy(payloadSrc, path.join(portableDir, APP_EXE));
copy(path.join(WORKSPACE, "浏览器扩展"), path.join(portableDir, "浏览器扩展"));
copy(path.join(WORKSPACE, "LICENSE"), path.join(portableDir, "LICENSE"));
copy(path.join(WORKSPACE, "NOTICE"), path.join(portableDir, "NOTICE"));
copy(path.join(WORKSPACE, "版权与开源许可说明.md"), path.join(portableDir, "版权与开源许可说明.md"));
copy(path.join(WORKSPACE, "LICENSES"), path.join(portableDir, "LICENSES"));
copy(path.join(WORKSPACE, "文档", "README.md"), path.join(portableDir, "README.md"));
copy(path.join(STAGE, "使用协议.txt"), path.join(portableDir, "使用协议.txt"));
copy(path.join(WORKSPACE, "文档", `Lunath_Download_Tool_v${VERSION}更新日志.txt`), path.join(portableDir, "更新日志.txt"));

const zipPath = path.join(OUT, `${PORTABLE_NAME}.zip`);
if (exists(zipPath)) fs.rmSync(zipPath);   // 自己的临时产物，允许覆盖
sh("powershell", [
  "-NoProfile",
  "-Command",
  `Compress-Archive -Path '${portableDir}' -DestinationPath '${zipPath}' -Force`,
], OUT);
console.log("✓ 绿色版:", portableDir);
console.log("✓ 绿色版压缩包:", zipPath);

// ── 7. 校验 ──────────────────────────────────────────────────────────────
console.log("\n[7/7] 校验产物…");
const sha = (p) =>
  execFileSync("certutil", ["-hashfile", p, "SHA256"], { encoding: "utf8" })
    .split("\n")
    .map((l) => l.trim())
    .filter((l) => /^[0-9A-F]{64}$/i.test(l))[0] || "";

console.log("\n=== 发布版清单 ===");
console.log(`安装程序 : ${INSTALLER_NAME}`);
console.log(`  SHA256 : ${sha(installerOut)}`);
console.log(` 大小   : ${(fs.statSync(installerOut).size / 1048576).toFixed(2)} MB`);
console.log(`绿色版   : ${PORTABLE_NAME}/`);
console.log(`  SHA256 : ${sha(path.join(portableDir, APP_EXE))}`);
console.log(` 大小   : ${(fs.statSync(path.join(portableDir, APP_EXE)).size / 1048576).toFixed(2)} MB`);
console.log("\n完成（暂存目录保留在 " + STAGE + "，可复现复检）");
