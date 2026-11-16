// 生成浏览器扩展图标 16/32/48/128 PNG。
//
// 图标来源（唯一真源）：
//   D:/AI_Workspace/Lunath_Download_Tool_v1.0/前端源码/public/icon.png  (256x256 PNG)
//   相对本脚本：<repo>/前端源码/public/icon.png
//
// 依赖：sharp（复用前端源码已安装的 前端源码/node_modules/sharp，不额外安装）
//
// 用法（在仓库任意位置执行均可）：
//   node 浏览器扩展/icons/generate-icons.mjs
//   node 浏览器扩展/icons/generate-icons.mjs <自定义源图路径> <输出目录>
//
// 输出：同目录下 16.png / 32.png / 48.png / 128.png

import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
import path from "node:path";

const here = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(here, "..", "..");

const src = process.argv[2] || path.join(repoRoot, "前端源码", "public", "icon.png");
const outDir = process.argv[3] || here;

const require = createRequire(import.meta.url);
let sharp;
try {
  sharp = require(path.join(repoRoot, "前端源码", "node_modules", "sharp"));
} catch (e) {
  sharp = require("sharp"); // 兜底：全局或本目录安装了 sharp
}

const sizes = [16, 32, 48, 128];

for (const size of sizes) {
  const out = path.join(outDir, size + ".png");
  await sharp(src)
    .resize(size, size, { fit: "contain", background: { r: 0, g: 0, b: 0, alpha: 0 } })
    .png()
    .toFile(out);
  console.log("生成 " + out);
}

console.log("完成：源图 " + src);
