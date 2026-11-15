/**
 * 生成 1024×1024 透明底图标母版（app-icon.png）。
 *
 * 图形来源：用户提供的「极简黑色下载图标」（1254×1254 白底黑标）。
 * 这里按原图比例**矢量重绘**，而不是缩放位图：
 * 16px 到 1024px 都保持边缘干净，位图缩到 16px 会糊成一团。
 *
 * 两个关键取舍：
 * 1. **透明底 + 深色图形**：用户原图是白底黑标。白底会在深色任务栏上变成
 *    一个白色方块（Windows 任务栏图标必须透明底）。
 * 2. **图形占画布约 78%**：直接照搬原图比例只占 51%，在 16px 任务栏上
 *    有效图形只剩 8px 左右，Windows 还要做 alpha 混合和网格对齐，
 *    看起来就是「又小又糊」。放大后 16px 下有效笔画仍有 12px。
 *
 * 用法: node scripts/gen-icon/make-source.mjs
 */
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(HERE, "..", "..");
const OUT = path.join(ROOT, "src-tauri", "icons", "app-icon.png");

/**
 * 100×100 视口的图形定义（与用户原图同比例，整体放大到约 78%）。
 * 原图几何：箭杆 x=50 y=27..58，箭头两翼 x=34..66 y=44，底托盘 x=27..73 y=59..69。
 * 放大 1.52 倍并以 (50,50) 为中心等比缩放。
 */
const SCALE = 1.52;
const CX = 50;
const CY = 50;

/** 等比缩放 path 里的绝对坐标（本文件只用到 M/L 绝对坐标）。 */
function scalePath(d) {
  return d.replace(/(-?\d+(?:\.\d+)?)\s+(-?\d+(?:\.\d+)?)/g, (_m, x, y) => {
    const nx = CX + (parseFloat(x) - CX) * SCALE;
    const ny = CY + (parseFloat(y) - CY) * SCALE;
    return nx.toFixed(2) + " " + ny.toFixed(2);
  });
}

function svg(size, fg) {
  const stroke = 5.2 * SCALE;
  return [
    '<svg xmlns="http://www.w3.org/2000/svg" width="' + size + '" height="' + size + '" viewBox="0 0 100 100">',
    '  <g fill="none" stroke="' + fg + '" stroke-width="' + stroke.toFixed(2) +
      '" stroke-linecap="round" stroke-linejoin="round">',
    '    <path d="' + scalePath("M50 27 L50 58") + '"/>',
    '    <path d="' + scalePath("M34 44 L50 60 L66 44") + '"/>',
    '    <path d="' + scalePath("M27 59 L27 69 L73 69 L73 59") + '"/>',
    "  </g>",
    "</svg>",
  ].join("\n");
}

const sharp = (await import("sharp")).default;
const size = 1024;
const png = await sharp(Buffer.from(svg(size, "#000000")), { density: 384 })
  .resize(size, size, { fit: "contain", background: { r: 0, g: 0, b: 0, alpha: 0 } })
  .png()
  .toBuffer();
fs.mkdirSync(path.dirname(OUT), { recursive: true });
fs.writeFileSync(OUT, png);

// 自检：图形实际占画布多少（占得太小就是「图标看起来很小」的根因）
const { data, info } = await sharp(png).ensureAlpha().raw().toBuffer({ resolveWithObject: true });
let minX = info.width, minY = info.height, maxX = -1, maxY = -1;
for (let y = 0; y < info.height; y++) {
  for (let x = 0; x < info.width; x++) {
    if (data[(y * info.width + x) * 4 + 3] > 16) {
      if (x < minX) minX = x;
      if (x > maxX) maxX = x;
      if (y < minY) minY = y;
      if (y > maxY) maxY = y;
    }
  }
}
const pctW = ((maxX - minX + 1) / info.width * 100).toFixed(1);
const pctH = ((maxY - minY + 1) / info.height * 100).toFixed(1);
console.log("生成 " + OUT + " " + size + "x" + size + " " + png.length + "B");
console.log(
  "图形包围盒 x:" + minX + "-" + maxX + " y:" + minY + "-" + maxY +
  "，占画布 " + pctW + "% × " + pctH + "%"
);
