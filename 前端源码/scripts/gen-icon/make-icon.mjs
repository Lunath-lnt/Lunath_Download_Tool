/**
 * 生成 Lunath Download Tool 的应用图标。
 *
 * 用 SVG 手工绘制后转成 PNG/ICO —— 应用图标要在 16px 到 256px 都清晰，
 * 位图素材放大会糊，矢量重绘才靠谱。
 *
 * 用法: node scripts/gen-icon/make-icon.mjs
 */
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { execFileSync } from "node:child_process";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const OUT = path.resolve(HERE, "..", "..", "src-tauri", "icons");
const PUBLIC = path.resolve(HERE, "..", "..", "public");

/**
 * 图标主体：一个圆角方形底 + 居中的向下箭头 + 三条速度线。
 * 箭头 = 下载语义，速度线 = 加速语义（多线程下载器）。
 * 配色：深蓝紫渐变，和 Box 的蓝色系区分开。
 */
function svg(size) {
  const r = size * 0.22;          // 圆角
  const c = size / 2;
  const arrow = size * 0.115;     // 箭头半宽（窄一点才像箭头而不是梯形）
  const top = size * 0.34;        // 箭头顶部
  const bot = size * 0.66;        // 箭头底部（肩部）
  const tip = size * 0.79;        // 箭头尖端
  const barY = size * 0.855;      // 底座横条
  const barH = size * 0.055;
  const barW = size * 0.34;
  // 速度线：三条递减横线，放在箭头左上外侧
  const lx = size * 0.16;
  const lw = [size * 0.15, size * 0.22, size * 0.1];
  const ly = [size * 0.28, size * 0.38, size * 0.48];
  return `<svg xmlns="http://www.w3.org/2000/svg" width="${size}" height="${size}" viewBox="0 0 ${size} ${size}">
  <defs>
    <linearGradient id="bg" x1="0" y1="0" x2="1" y2="1">
      <stop offset="0%" stop-color="#2b5cff"/>
      <stop offset="55%" stop-color="#4b3bf0"/>
      <stop offset="100%" stop-color="#7b3ff2"/>
    </linearGradient>
  </defs>
  <rect x="0" y="0" width="${size}" height="${size}" rx="${r}" fill="url(#bg)"/>
  <g fill="#ffffff" opacity="0.4">
    ${ly.map((y, i) => `<rect x="${lx}" y="${y}" width="${lw[i]}" height="${size * 0.04}" rx="${size * 0.02}"/>`).join("\n    ")}
  </g>
  <!-- 向下箭头：矩形箭杆 + 三角箭头 -->
  <rect x="${c - size * 0.055}" y="${top}" width="${size * 0.11}" height="${bot - top}" fill="#ffffff"/>
  <path d="M ${c - arrow} ${bot} L ${c + arrow} ${bot} L ${c} ${tip} Z" fill="#ffffff"/>
  <!-- 底座横条 -->
  <rect x="${c - barW / 2}" y="${barY}" width="${barW}" height="${barH}" rx="${barH / 2}" fill="#ffffff" opacity="0.92"/>
</svg>`;
}
const sizes = [32, 64, 128, 256, 512];
fs.mkdirSync(OUT, { recursive: true });
fs.mkdirSync(PUBLIC, { recursive: true });

// 用 sharp（已在 devDependencies 里）把 SVG 光栅化
const sharp = (await import("sharp")).default;

for (const s of sizes) {
  const buf = Buffer.from(svg(s));
  const png = await sharp(buf, { density: 384 }).resize(s, s).png().toBuffer();
  const name = s === 256 ? "128x128@2x.png" : s === 512 ? "icon.png" : `${s}x${s}.png`;
  fs.writeFileSync(path.join(OUT, name), png);
  if (s === 512) fs.writeFileSync(path.join(PUBLIC, "icon.png"), png);
  console.log("生成", name, `${s}x${s}`);
}

// ICO：把 16/32/48/64/128/256 打包
const icoSizes = [16, 32, 48, 64, 128, 256];
const pngs = await Promise.all(
  icoSizes.map((s) => sharp(Buffer.from(svg(s)), { density: 384 }).resize(s, s).png().toBuffer())
);
const header = Buffer.alloc(6 + 16 * pngs.length);
header.writeUInt16LE(0, 0);
header.writeUInt16LE(1, 2);
header.writeUInt16LE(pngs.length, 4);
let off = header.length;
pngs.forEach((p, i) => {
  const e = 6 + i * 16;
  header.writeUInt8(icoSizes[i] === 256 ? 0 : icoSizes[i], e);
  header.writeUInt8(icoSizes[i] === 256 ? 0 : icoSizes[i], e + 1);
  header.writeUInt8(0, e + 2);
  header.writeUInt8(0, e + 3);
  header.writeUInt16LE(1, e + 4);
  header.writeUInt16LE(32, e + 6);
  header.writeUInt32LE(p.length, e + 8);
  header.writeUInt32LE(off, e + 12);
  off += p.length;
});
const ico = Buffer.concat([header, ...pngs]);
fs.writeFileSync(path.join(OUT, "icon.ico"), ico);
console.log("生成 icon.ico", icoSizes.join("/"));

// StoreLogo / Square* 系列：Windows 商店用，统一按主图标尺寸导出
const storeTargets = [
  ["Square30x30Logo.png", 30], ["Square44x44Logo.png", 44],
  ["Square71x71Logo.png", 71], ["Square89x89Logo.png", 89],
  ["Square107x107Logo.png", 107], ["Square142x142Logo.png", 142],
  ["Square150x150Logo.png", 150], ["Square284x284Logo.png", 284],
  ["Square310x310Logo.png", 310], ["StoreLogo.png", 50],
];
for (const [name, s] of storeTargets) {
  const png = await sharp(Buffer.from(svg(s)), { density: 384 }).resize(s, s).png().toBuffer();
  fs.writeFileSync(path.join(OUT, name), png);
}
console.log("生成商店图标", storeTargets.length, "个");
console.log("完成");
