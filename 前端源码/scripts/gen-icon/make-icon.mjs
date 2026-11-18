/**
 * 生成应用图标与界面图标。
 *
 * 图形来源：用户提供的「极简黑色下载图标」（1254×1254 白底黑标）。
 * 这里按同样比例矢量重绘，关键点是**按目标像素尺寸直接渲染并吸附到像素网格**，
 * 而不是先放大再缩小（二次缩放会把很小的图标糊掉）。
 *
 * 覆盖的图标位（全部同一母版）：
 *   - src-tauri/icons/icon.ico        16/20/24/28/32/36/40/48/56/64/96/128/256
 *   - src-tauri/icons/NxN.png         按 DPI 精确取用的单尺寸 PNG（窗口/托盘图标用）
 *   - src-tauri/icons/*.png           Tauri 打包与商店图标
 *   - public/icon.png / favicon-32.png
 *   - installer-nsis/installer.ico
 *
 * 用法: node scripts/gen-icon/make-icon.mjs
 */
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(HERE, "..", "..");
const OUT = path.join(ROOT, "src-tauri", "icons");
const PUBLIC = path.join(ROOT, "public");
const NSIS = path.join(ROOT, "installer-nsis");

/** 吸附到半像素：线宽 <1px 时让线落在像素中心，避免灰边扩散。 */
const snap = (v) => Math.round(v * 2) / 2 + 0.5;

/**
 * 图标主体：向下箭头 + 底部托盘（U 形）。
 *
 * 坐标系直接用目标像素（viewBox 0 0 size size），所有横竖线吸附到像素中心；
 * 斜线保留矢量抗锯齿，这是小尺寸下能得到的最干净结果。
 */
function svg(size, { fg = "#000000", bg = null } = {}) {
  const s = size;
  // 小尺寸走像素网格：1/2px 线宽 + crispEdges，避免抗锯齿把细线糊成灰边。
  const crisp = s <= 32;
  const stroke = crisp ? Math.max(1, Math.round(s * 0.052)) : +(s * 0.052).toFixed(2);
  const cx = Math.round(s / 2) + 0.5;
  const shaftTop = snap(s * 0.27);
  const shaftBottom = snap(s * 0.58);
  const headHalf = Math.round(s * 0.16);
  const headTipY = snap(s * 0.60);
  const headTopY = snap(s * 0.44);
  const trayY = snap(s * 0.69);
  const trayTop = snap(s * 0.59);
  const trayL = snap(s * 0.27);
  const trayR = snap(s * 0.73);

  const bgRect = bg
    ? `<rect x="0" y="0" width="${s}" height="${s}" fill="${bg}"/>`
    : "";
  return `<svg xmlns="http://www.w3.org/2000/svg" width="${s}" height="${s}" viewBox="0 0 ${s} ${s}">
  ${bgRect}
  <g fill="none" stroke="${fg}" stroke-width="${stroke}" stroke-linecap="${crisp ? "butt" : "round"}" stroke-linejoin="${crisp ? "miter" : "round"}" shape-rendering="${crisp ? "crispEdges" : "geometricPrecision"}">
    <path d="M${cx} ${shaftTop} L${cx} ${shaftBottom}"/>
    <path d="M${cx - headHalf} ${headTopY} L${cx} ${headTipY} L${cx + headHalf} ${headTopY}"/>
    <path d="M${trayL} ${trayTop} L${trayL} ${trayY} L${trayR} ${trayY} L${trayR} ${trayTop}"/>
  </g>
</svg>`;
}

const sharp = (await import("sharp")).default;

/** 按目标尺寸直接栅格化（density 72 = 1:1），不做二次缩放。 */
const render = async (s, opts) =>
  sharp(Buffer.from(svg(s, opts)), { density: 72 })
    .png()
    .toBuffer();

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

fs.mkdirSync(OUT, { recursive: true });
fs.mkdirSync(PUBLIC, { recursive: true });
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
console.log("生成 Tauri 打包图标 128x128@2x / icon.png");

// ── 界面用图标：白底黑标（对齐原图）──
fs.writeFileSync(path.join(PUBLIC, "icon.png"), await render(256, { fg: "#000000", bg: "#ffffff" }));
fs.writeFileSync(path.join(PUBLIC, "favicon-32.png"), await render(32, { fg: "#000000", bg: "#ffffff" }));
console.log("生成 public/icon.png 与 favicon-32.png");

// ── ICO：覆盖 100%~350% 常见缩放所需的物理像素档 ──
const icoSizes = [16, 20, 24, 28, 32, 36, 40, 48, 56, 64, 96, 128, 256];
await buildIco(icoSizes, path.join(OUT, "icon.ico"));
await buildIco(icoSizes, path.join(NSIS, "installer.ico"));
console.log("生成 icon.ico / installer.ico", icoSizes.join("/"));

// ── Windows 商店图标系列 ──
const storeTargets = [
  ["Square30x30Logo.png", 30], ["Square44x44Logo.png", 44],
  ["Square71x71Logo.png", 71], ["Square89x89Logo.png", 89],
  ["Square107x107Logo.png", 107], ["Square142x142Logo.png", 142],
  ["Square150x150Logo.png", 150], ["Square284x284Logo.png", 284],
  ["Square310x310Logo.png", 310], ["StoreLogo.png", 50],
];
for (const [name, s] of storeTargets) {
  fs.writeFileSync(path.join(OUT, name), await render(s));
}
console.log("生成商店图标", storeTargets.length, "个");
console.log("完成");
