/**
 * 生成应用图标与界面图标（全部来自同一张新母版）。
 *
 * 母版：`assets/app-icon-source.png`（用户提供的 1K_256x256.ico 转成的
 * 1024×1024 透明 PNG，黑色圆角方块 + 白色下载箭头）。
 *
 * 覆盖的图标位：
 *   - src-tauri/icons/icon.ico        16/20/24/28/32/36/40/48/56/64/96/128/256
 *   - src-tauri/icons/NxN.png         按 DPI 精确取用的单尺寸 PNG（窗口/托盘图标用）
 *   - src-tauri/icons/*.png           Tauri 打包与商店图标
 *   - installer/src-tauri/icons/*     安装器同一套
 *   - installer-nsis/installer.ico    兼容旧 NSIS 脚本
 *   - public/icon.png / favicon-32.png
 *   - installer/public/icon.png
 *   - 扩展源码/浏览器扩展/icons/*.png   16/32/48/128
 *
 * 用法: node scripts/gen-icon/make-icon.mjs
 */
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(HERE, "..", "..");
const WORK = path.resolve(ROOT, "..");
const OUT = path.join(ROOT, "src-tauri", "icons");
const INSTALLER_ICONS = path.join(ROOT, "installer", "src-tauri", "icons");
const PUBLIC = path.join(ROOT, "public");
const INSTALLER_PUBLIC = path.join(ROOT, "installer", "public");
const NSIS = path.join(ROOT, "installer-nsis");
const EXT_ICONS = path.join(WORK, "扩展源码", "浏览器扩展", "icons");
const SOURCE = path.join(ROOT, "assets", "app-icon-source.png");

if (!fs.existsSync(SOURCE)) {
  console.error("缺少图标母版:", SOURCE);
  process.exit(1);
}

const sharp = (await import("sharp")).default;

/** 从母版按目标尺寸直接缩放（Lanczos），不做白底或描边二次加工。 */
async function render(size) {
  return sharp(SOURCE)
    .resize(size, size, { fit: "fill", kernel: "lanczos3" })
    .png({ compressionLevel: 9 })
    .toBuffer();
}

/** 把若干 PNG 打包成多尺寸 ICO（PNG 压缩的 ICO，Vista 以后全支持）。 */
async function buildIco(sizes, outPath) {
  const pngs = await Promise.all(sizes.map((s) => render(s)));
  const header = Buffer.alloc(6 + 16 * pngs.length);
  header.writeUInt16LE(0, 0);
  header.writeUInt16LE(1, 2);
  header.writeUInt16LE(pngs.length, 4);
  let off = header.length;
  pngs.forEach((p, i) => {
    const e = 6 + i * 16;
    const d = sizes[i] >= 256 ? 0 : sizes[i];
    header.writeUInt8(d, e);
    header.writeUInt8(d, e + 1);
    header.writeUInt8(0, e + 2);
    header.writeUInt8(0, e + 3);
    header.writeUInt16LE(1, e + 4);
    header.writeUInt16LE(32, e + 6);
    header.writeUInt32LE(p.length, e + 8);
    header.writeUInt32LE(off, e + 12);
    off += p.length;
  });
  fs.writeFileSync(outPath, Buffer.concat([header, ...pngs]));
}

/** 把一套生成物复制到安装器图标目录（保持两处完全一致）。 */
function mirrorToInstaller() {
  if (!fs.existsSync(INSTALLER_ICONS)) return;
  for (const name of fs.readdirSync(OUT)) {
    const src = path.join(OUT, name);
    if (!fs.statSync(src).isFile()) continue;
    fs.copyFileSync(src, path.join(INSTALLER_ICONS, name));
  }
}

fs.mkdirSync(OUT, { recursive: true });
fs.mkdirSync(PUBLIC, { recursive: true });
fs.mkdirSync(INSTALLER_PUBLIC, { recursive: true });
fs.mkdirSync(NSIS, { recursive: true });

// ── 按 DPI 精确取用的单尺寸 PNG（窗口/托盘图标在运行时按缩放挑最近一档）──
const dpiSizes = [16, 20, 24, 28, 32, 36, 40, 48, 56, 64, 96, 128, 256];
for (const s of dpiSizes) {
  fs.writeFileSync(path.join(OUT, `${s}x${s}.png`), await render(s));
}
console.log("生成 DPI 图标", dpiSizes.join("/"));

// ── Tauri 打包/商店用固定文件名 ──
fs.writeFileSync(path.join(OUT, "128x128@2x.png"), await render(256));
fs.writeFileSync(path.join(OUT, "icon.png"), await render(512));
fs.writeFileSync(path.join(OUT, "app-icon.png"), await render(1024));
console.log("生成 Tauri 打包图标 128x128@2x / icon.png / app-icon.png");

// ── 界面用图标：新母版透明底 ──
fs.writeFileSync(path.join(PUBLIC, "icon.png"), await render(512));
fs.writeFileSync(path.join(PUBLIC, "favicon-32.png"), await render(32));
fs.writeFileSync(path.join(INSTALLER_PUBLIC, "icon.png"), await render(512));
console.log("生成 public/icon.png 与 favicon-32.png");

// ── ICO：覆盖 100%~350% 常见缩放所需的物理像素档 ──
const icoSizes = [16, 20, 24, 28, 32, 36, 40, 48, 56, 64, 96, 128, 256];
await buildIco(icoSizes, path.join(OUT, "icon.ico"));
await buildIco(icoSizes, path.join(NSIS, "installer.ico"));
console.log("生成 icon.ico / installer.ico", icoSizes.join("/"));

// ── Windows 商店图标系列 ──
const storeTargets = [
  ["Square30x30Logo.png", 30],
  ["Square44x44Logo.png", 44],
  ["Square71x71Logo.png", 71],
  ["Square89x89Logo.png", 89],
  ["Square107x107Logo.png", 107],
  ["Square142x142Logo.png", 142],
  ["Square150x150Logo.png", 150],
  ["Square284x284Logo.png", 284],
  ["Square310x310Logo.png", 310],
  ["StoreLogo.png", 50],
];
for (const [name, s] of storeTargets) {
  fs.writeFileSync(path.join(OUT, name), await render(s));
}
console.log("生成商店图标", storeTargets.length, "个");

// ── 安装器同套 ──
mirrorToInstaller();
console.log("同步安装器图标目录");

// ── 浏览器扩展 4 档（目录存在才写；发行源码里扩展源码在项目上级）──
if (fs.existsSync(EXT_ICONS)) {
  for (const s of [16, 32, 48, 128]) {
    fs.writeFileSync(path.join(EXT_ICONS, `${s}.png`), await render(s));
  }
  console.log("生成扩展图标 16/32/48/128");
}

console.log("完成");