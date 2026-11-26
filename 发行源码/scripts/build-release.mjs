#!/usr/bin/env node
/**
 * 打包脚本：产出「自解压安装程序」与「绿色版」。
 *
 *   node scripts/build-release.mjs            # 全量：图标 → 前端 → 主程序 → 安装包 → 绿色版
 *   node scripts/build-release.mjs --no-icon  # 跳过图标重绘
 *   node scripts/build-release.mjs --no-cargo --no-icon  # 复用上次 release 产物
 *
 * 产物在 ../发行版/：
 *   - Lunath Download Tool v1.2.0 安装程序.exe   （自解压安装器，内嵌载荷 + payload.sha256 完整性校验）
 *   - Lunath Download Tool v1.2.0 绿色版.exe     （单 exe 双击即用）
 *   - SHA256值.txt                                （发行版全部成品的 SHA-256）
 *
 * v1.2.0：安装包改为自解压安装器（scripts/pack-installer-payload.ps1 打载荷 +
 * scripts/build-selfextracting-installer.ps1 编安装器），不再走 NSIS。
 *
 * 包管理器自动探测：优先 bun，没有就用 npm。
 */
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { execFileSync } from "node:child_process";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(HERE, "..");            // 发行源码/
const WORKSPACE = path.resolve(ROOT, "..");       // 项目根（Lunath_Download_Tool_v1.2.0）
const OUT = path.join(WORKSPACE, "发行版");
const TAURI_DIR = path.join(ROOT, "src-tauri");

const pkg = JSON.parse(fs.readFileSync(path.join(ROOT, "package.json"), "utf8"));
const VERSION = pkg.version;
const APP_EXE = "Lunath Download Tool.exe";
const INSTALLER_NAME = `Lunath Download Tool v${VERSION} 安装程序.exe`;
const PORTABLE_NAME = `Lunath Download Tool v${VERSION} 绿色版.exe`;
// ⚠️ 本机路径含中文（前端源码），MSVC 编译 ring 的 C 文件时会在中文路径下失败。
// 构建目标目录固定到纯 ASCII 路径；可用 CARGO_TARGET_DIR 覆盖。
const TARGET_DIR = process.env.CARGO_TARGET_DIR || "D:/cargo-target-ldt";

const PKG_RUNNER = (() => {
  try {
    execFileSync("bun", ["--version"], { stdio: "ignore", shell: true });
    return "bun";
  } catch {
    return "npm";
  }
})();
// Windows 上 npm 是 npm.cmd（批处理），execFileSync 无 shell 找不到，必须带扩展名
const PKG_CMD = PKG_RUNNER === "npm" && process.platform === "win32" ? "npm.cmd" : PKG_RUNNER;

const skipIcon = process.argv.includes("--no-icon");
// 只重打安装包/绿色版，复用上一次的 release 产物（改安装器或载荷时用，省 2 分钟编译）
const skipCargo = process.argv.includes("--no-cargo");

function sh(cmd, args, cwd, env) {
  console.log(`> ${cmd} ${args.join(" ")}`);
  // Windows 上 npm 是 npm.cmd 批处理：Node 的 spawnSync 拒绝无 shell 执行 .cmd（EINVAL），必须经 shell
  execFileSync(cmd, args, {
    cwd,
    stdio: "inherit",
    shell: process.platform === "win32" && /\.(cmd|bat)$/i.test(cmd),
    env: env ? { ...process.env, ...env } : process.env,
  });
}

function exists(p) {
  return fs.existsSync(p);
}



// ── 0. 环境检查 ──────────────────────────────────────────────────────────
console.log("版本:", VERSION, "| 包管理器:", PKG_RUNNER);

// ── 1. 图标（所有图标位同一母版）────────────────────────────────────────
if (!skipIcon) {
  console.log("\n[1/7] 重绘图标…");
  sh(PKG_CMD, ["run", "icon:build"], ROOT);
} else {
  console.log("\n[1/7] 跳过图标（--no-icon）");
}

// ── 2. 前端 ──────────────────────────────────────────────────────────────
console.log("\n[2/7] 构建前端…");
sh(PKG_CMD, ["run", "build"], ROOT);

// ── 3. 主程序（release，必须带 custom-protocol 才能内嵌前端资源）──────────
console.log("\n[3/7] 构建主程序（-j 2，限制编译并发）…");
if (skipCargo) {
  console.log("  跳过 cargo（--no-cargo），复用上一次的 release 产物");
} else {
  // 图标变更后必须让 build.rs 重跑，否则 exe 里的资源图标还是旧的
  const buildRs = path.join(TAURI_DIR, "build.rs");
  if (exists(buildRs)) {
    const now = new Date();
    fs.utimesSync(buildRs, now, now);
  }
  sh(
    "cargo",
    ["build", "--release", "--features", "custom-protocol", "--locked", "-j", "2"],
    TAURI_DIR,
    { CARGO_TARGET_DIR: TARGET_DIR }
  );
}

const payloadSrc = path.join(TARGET_DIR, "release", "lunath-download-tool.exe");
if (!exists(payloadSrc)) {
  console.error("主程序构建产物不存在:", payloadSrc);
  process.exit(1);
}

// ── 4. 载荷与安装器素材（v1.2.0：pack-installer-payload.ps1 直接取 文档\协议\，不再走 NSIS 暂存目录）──


// ── 5-6. 自解压安装程序 ────────────────────────────────────────────────
// v1.2.0：参考 Lunath Box 改为自解压安装器，载荷内嵌、版本断言、SHA256 校验。
console.log("\n[5-6/7] 构建自解压安装程序…");
sh("powershell", ["-NoProfile", "-ExecutionPolicy", "Bypass", "-File",
  path.join(ROOT, "scripts", "build-selfextracting-installer.ps1"), "-Root", ROOT], ROOT,
  { CARGO_TARGET_DIR: TARGET_DIR });
const installerOut = path.join(OUT, INSTALLER_NAME);
if (!exists(installerOut)) {
  console.error("自解压安装程序未产出:", installerOut);
  process.exit(1);
}
// 绿色版仍为单 exe（与主程序相同），可继续使用。
console.log("\n[6/7] 组装绿色版（单 exe）…");
const portableExe = path.join(OUT, PORTABLE_NAME);
fs.copyFileSync(payloadSrc, portableExe);
console.log("✓ 绿色版:", portableExe);

// ── 6.5 完整性标签自愈 ───────────────────────────────────────────────────
// 本机 D:\AI_Workspace 根带 Low Mandatory Label，子树产物会被继承为低完整性，
// 从该目录运行 Tauri 程序会卡在隐藏的 -siw 窗口、解压/启动异常。
// 打包完成后把 OUT 整树标签洗回 Medium，杜绝再发。
console.log("\n[6.5/7] 完整性标签自愈（Low → Medium）…");
try {
  sh("icacls", [OUT, "/setintegritylevel", "(OI)(CI)M", "/T", "/C", "/Q"], ROOT);
  console.log("  ✓ 发行版标签已归一");
} catch (e) {
  console.warn("  标签归一失败（不阻塞打包）:", e.message);
}

// ── 7. 校验 ──────────────────────────────────────────────────────────────
console.log("\n[7/7] 校验产物…");
const sha = (p) =>
  execFileSync("certutil", ["-hashfile", p, "SHA256"], { encoding: "utf8" })
    .split("\n")
    .map((l) => l.trim())
    .filter((l) => /^[0-9A-F]{64}$/i.test(l))[0] || "";

console.log("\n=== 发行版清单 ===");
console.log(`安装程序 : ${INSTALLER_NAME}`);
console.log(`  SHA256 : ${sha(installerOut)}`);
console.log(` 大小   : ${(fs.statSync(installerOut).size / 1048576).toFixed(2)} MB`);
console.log(`绿色版   : ${PORTABLE_NAME}`);
console.log(`  SHA256 : ${sha(portableExe)}`);
console.log(` 大小   : ${(fs.statSync(portableExe).size / 1048576).toFixed(2)} MB`);
// SHA256值.txt：覆盖「发行版」全部成品（格式照抄交付件：文件/SHA256/大小，块间空行）
const shaFile = path.join(OUT, "SHA256值.txt");
const blocks = fs
  .readdirSync(OUT, { withFileTypes: true })
  .filter((e) => e.isFile() && e.name !== "SHA256值.txt")
  .map((e) => e.name)
  .sort()
  .map((name) => {
    const p = path.join(OUT, name);
    return "文件: " + name + "\nSHA256: " + sha(p).toUpperCase() + "\n大小: " + fs.statSync(p).size + " bytes";
  });
fs.writeFileSync(shaFile, blocks.join("\n\n") + "\n", "utf8");
console.log("✓ 校验文件:", shaFile, "（" + blocks.length + " 条）");
console.log("\n完成（产物在 " + OUT + "）");
