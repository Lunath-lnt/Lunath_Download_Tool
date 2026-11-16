/**
 * 生成应用图标与界面图标。
 *
 * 图形来源：用户提供的「极简黑色下载图标」（1254×1254 白底黑标），
 * 这里按同样的比例**矢量重绘**，而不是直接缩放位图 ——
 * 16px 到 512px 都能保持边缘干净，位图缩到 16px 会糊成一团。
 *
 * 覆盖的图标位（全部同一母版，改一处全跟着变）：
 *   - src-tauri/icons/icon.ico        16/20/24/32/40/48/64/96/128/256 十档
 *     （Windows 任务栏在 100%~500% 缩放下会挑 16/20/24/32/40/48/64/96/128/256，
 *      缺哪一档就由系统拉伸替代，任务栏就糊）
 *   - src-tauri/icons/*.png           Tauri 窗口/打包用
 *   - src-tauri/icons/Square*.png     Windows 商店图标系列
 *   - public/icon.png                 界面「关于」页
 *   - public/favicon-32.png           页面图标
 *   - installer-nsis/installer.ico    安装程序 / 卸载程序（与主程序同一母版）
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

/**
 * 图标主体：向下箭头 + 底部托盘（U 形）。
 * 坐标按 100×100 视口给，再按目标尺寸缩放。
 */
function svg(size, { fg = "#000000", bg = null } = {}) {
  // 原图比例：箭头竖杆从 y=27 到 y=58，箭头头部宽 38，底托盘 y=60..69、宽 46
  const S = size / 100;
  const stroke = 5.2;        // viewBox 单位（100），原图线宽约 65/1254 ≈ 5.2%

  const bgRect = bg
    ? `<rect x="0" y="0" width="${size}" height="${size}" fill="${bg}"/>`
    : "";
  return `<svg xmlns="http://www.w3.org/2000/svg" width="${size}" height="${size}" viewBox="0 0 100 100">
  ${bgRect}
  <g fill="none" stroke="${fg}" stroke-width="${stroke}" stroke-linecap="round" stroke-linejoin="round">
    <!-- 箭杆 -->
    <path d="M50 27 L50 58"/>
    <!-- 箭头两翼 -->
    <path d="M34 44 L50 60 L66 44"/>
    <!-- 底部托盘：左竖 + 底横 + 右竖 -->
    <path d="M27 59 L27 69 L73 69 L73 59"/>
  </g>
</svg>`;
}

const sharp = (await import("sharp")).default;
const render = (s, opts) =>
  sharp(Buffer.from(svg(s, opts)), { density: 384 })
    .resize(s, s, { fit: "contain", background: { r: 0, g: 0, b: 0, alpha: 0 } })
    .png()
    .toBuffer();

/** 把若干 PNG 打包成多尺寸 ICO（PNG 压缩的 ICO，Vista 以后全支持）。 */
async function buildIco(sizes, outPath) {
  const pngs = await Promise.all(sizes.map((s) => render(s)));
  const header = Buffer.alloc(6 + 16 * pngs.length);
  header.writeUInt16LE(0, 0);            // reserved
  header.writeUInt16LE(1, 2);            // type = icon
  header.writeUInt16LE(pngs.length, 4);  // count
  let off = header.length;
  pngs.forEach((p, i) => {
    const e = 6 + i * 16;
    const d = sizes[i] >= 256 ? 0 : sizes[i];
    header.writeUInt8(d, e);             // width（256 记 0）
    header.writeUInt8(d, e + 1);         // height
    header.writeUInt8(0, e + 2);         // 调色板数
    header.writeUInt8(0, e + 3);         // reserved
    header.writeUInt16LE(1, e + 4);      // planes
    header.writeUInt16LE(32, e + 6);     // bpp
    header.writeUInt32LE(p.length, e + 8);
    header.writeUInt32LE(off, e + 12);
    off += p.length;
  });
  fs.writeFileSync(outPath, Buffer.concat([header, ...pngs]));
}

fs.mkdirSync(OUT, { recursive: true });
fs.mkdirSync(PUBLIC, { recursive: true });
fs.mkdirSync(NSIS, { recursive: true });

// ── Tauri 打包用 PNG ──
const sizes = [32, 64, 128, 256, 512];
for (const s of sizes) {
  const png = await render(s);
  const name = s === 256 ? "128x128@2x.png" : s === 512 ? "icon.png" : `${s}x${s}.png`;
  fs.writeFileSync(path.join(OUT, name), png);
  console.log("生成", name, `${s}x${s}`);
}

// ── 界面用图标：白底黑标（对齐原图）──
fs.writeFileSync(path.join(PUBLIC, "icon.png"), await render(256, { fg: "#000000", bg: "#ffffff" }));
console.log("生成 public/icon.png (白底黑标 256)");
fs.writeFileSync(path.join(PUBLIC, "favicon-32.png"), await render(32, { fg: "#000000", bg: "#ffffff" }));
console.log("生成 public/favicon-32.png (白底黑标 32)");

// ── ICO：任务栏在 100%~500% 缩放下会挑这十档 ──
const icoSizes = [16, 20, 24, 32, 40, 48, 64, 96, 128, 256];
await buildIco(icoSizes, path.join(OUT, "icon.ico"));
console.log("生成 icon.ico", icoSizes.join("/"));

// 安装程序与卸载程序用同一母版（NSIS 需要独立文件，避免路径耦合）
await buildIco(icoSizes, path.join(NSIS, "installer.ico"));
console.log("生成 installer-nsis/installer.ico");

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
