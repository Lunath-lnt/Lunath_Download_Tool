/**
 * 图标覆盖自检：列出每一个图标位、文件是否存在、ICO 里含哪些尺寸。
 *
 *   node scripts/check-icons.mjs
 *
 * 退出码 0 = 全部覆盖；1 = 有缺失（会在输出里标 [缺失]）。
 */
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(HERE, "..");
const WORK = path.resolve(ROOT, "..");

/** 读取 ICO 头里的尺寸表。 */
function icoSizes(file) {
  const b = fs.readFileSync(file);
  const count = b.readUInt16LE(4);
  const out = [];
  for (let i = 0; i < count; i++) {
    const w = b.readUInt8(6 + i * 16);
    out.push(w === 0 ? 256 : w);
  }
  return out.sort((a, b2) => a - b2);
}

const REQUIRED_ICO = [16, 20, 24, 32, 40, 48, 64, 96, 128, 256];

const checks = [
  ["主程序 exe 图标源", path.join(ROOT, "src-tauri/icons/icon.ico"), "ico"],
  ["安装/卸载程序图标", path.join(ROOT, "installer/src-tauri/icons/icon.ico"), "ico"],
  ["Tauri 窗口图标 32", path.join(ROOT, "src-tauri/icons/32x32.png"), "png"],
  ["Tauri 窗口图标 128", path.join(ROOT, "src-tauri/icons/128x128.png"), "png"],
  ["Tauri 窗口图标 256", path.join(ROOT, "src-tauri/icons/128x128@2x.png"), "png"],
  ["Tauri 应用图标 512", path.join(ROOT, "src-tauri/icons/icon.png"), "png"],
  ["界面关于页图标", path.join(ROOT, "public/icon.png"), "png"],
  ["页面 favicon", path.join(ROOT, "public/favicon-32.png"), "png"],
  ["商店图标 StoreLogo", path.join(ROOT, "src-tauri/icons/StoreLogo.png"), "png"],
  ["商店图标 44", path.join(ROOT, "src-tauri/icons/Square44x44Logo.png"), "png"],
  ["商店图标 150", path.join(ROOT, "src-tauri/icons/Square150x150Logo.png"), "png"],
  ["商店图标 310", path.join(ROOT, "src-tauri/icons/Square310x310Logo.png"), "png"],
  ["扩展图标 16", path.join(WORK, "扩展源码/浏览器扩展/icons/16.png"), "png"],
  ["扩展图标 32", path.join(WORK, "扩展源码/浏览器扩展/icons/32.png"), "png"],
  ["扩展图标 48", path.join(WORK, "扩展源码/浏览器扩展/icons/48.png"), "png"],
  ["扩展图标 128", path.join(WORK, "扩展源码/浏览器扩展/icons/128.png"), "png"],
];

let bad = 0;
console.log("图标位".padEnd(22), "状态".padEnd(8), "详情");
console.log("-".repeat(64));
for (const [name, file, kind] of checks) {
  if (!fs.existsSync(file)) {
    bad++;
    console.log(name.padEnd(22), "[缺失]".padEnd(8), path.relative(WORK, file));
    continue;
  }
  const size = fs.statSync(file).size;
  if (kind === "ico") {
    const sizes = icoSizes(file);
    const missing = REQUIRED_ICO.filter((s) => !sizes.includes(s));
    if (missing.length) {
      bad++;
      console.log(name.padEnd(22), "[不全]".padEnd(8), `缺 ${missing.join("/")}`);
    } else {
      console.log(name.padEnd(22), "[OK]".padEnd(8), `${sizes.length} 档 ${sizes.join("/")} · ${size}B`);
    }
  } else {
    console.log(name.padEnd(22), "[OK]".padEnd(8), `${size}B`);
  }
}
console.log("-".repeat(64));
console.log(bad === 0 ? "图标覆盖：全部命中" : `图标覆盖：${bad} 项不合格`);
process.exit(bad === 0 ? 0 : 1);
