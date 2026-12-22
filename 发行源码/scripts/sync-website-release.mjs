#!/usr/bin/env node
/** 把最终发行包、大小与 SHA-256 同步到官网源码，供本地预览与部署。 */
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import crypto from "node:crypto";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(HERE, "..");
const WORKSPACE = path.resolve(ROOT, "..");
const pkg = JSON.parse(fs.readFileSync(path.join(ROOT, "package.json"), "utf8"));
const version = pkg.version;
const outIndex = process.argv.indexOf("--out");
const OUT = path.resolve(outIndex >= 0 && process.argv[outIndex + 1] ? process.argv[outIndex + 1] : path.join(WORKSPACE, "发行版"));
const SITE = path.join(WORKSPACE, "官网源码");

const FILES = [
  {
    id: "setup",
    title: "安装版",
    name: `Lunath Download Tool v${version} 安装程序.exe`,
    desc: "自带安装与卸载，创建桌面与开始菜单快捷方式；默认装到当前用户目录，不需要管理员权限。",
  },
  {
    id: "portable",
    title: "绿色版",
    name: `Lunath Download Tool v${version} 绿色版.exe`,
    desc: "单个 exe，双击即用；支持断点续传、全量模式、队列、代理、MCP 与 BitTorrent。",
  },
  {
    id: "extension",
    title: "浏览器扩展（Chromium）",
    name: `Lunath-Extension-${version}.zip`,
    desc: "适用于 Edge / Chrome；手动安装后在扩展设置页粘贴桌面端复制的本机令牌。",
  },
  {
    id: "extension_firefox",
    title: "浏览器扩展（Firefox）",
    name: `Lunath-Extension-${version}-Firefox.zip`,
    desc: "适用于 Firefox；解压后通过 about:debugging 临时载入，或交 Mozilla 签名后分发。",
  },
];

function sha256(file) {
  return crypto.createHash("sha256").update(fs.readFileSync(file)).digest("hex");
}

const dateArg = process.argv.indexOf("--date");
const date =
  dateArg >= 0 && process.argv[dateArg + 1]
    ? process.argv[dateArg + 1]
    : new Date().toISOString().slice(0, 10);
const releaseDir = path.join(SITE, "releases", `v${version}`);
fs.mkdirSync(releaseDir, { recursive: true });

const files = FILES.map((spec) => {
  const source = path.join(OUT, spec.name);
  if (!fs.existsSync(source)) throw new Error(`缺少发行包: ${source}`);
  const size = fs.statSync(source).size;
  const hash = sha256(source);
  fs.copyFileSync(source, path.join(releaseDir, spec.name));
  const sidecar = `${spec.name}.sha256`;
  if (fs.existsSync(path.join(OUT, sidecar))) {
    fs.copyFileSync(path.join(OUT, sidecar), path.join(releaseDir, sidecar));
  }
  return {
    ...spec,
    path: `releases/v${version}/${spec.name}`,
    size,
    sha256: hash,
  };
});

const meta = { version, date, files };
fs.writeFileSync(path.join(SITE, "version.json"), JSON.stringify(meta, null, 2) + "\n", "utf8");
if (fs.existsSync(path.join(OUT, "SHA256值.txt"))) {
  fs.copyFileSync(path.join(OUT, "SHA256值.txt"), path.join(releaseDir, "SHA256值.txt"));
}

const siteJsPath = path.join(SITE, "assets", "js", "site.js");
let siteJs = fs.readFileSync(siteJsPath, "utf8");
const startMark = "/* RELEASE_FALLBACK_START */";
const endMark = "/* RELEASE_FALLBACK_END */";
let start = siteJs.indexOf(startMark);
let end = siteJs.indexOf(endMark);
let suffixStart;
if (start < 0 || end < 0) {
  start = siteJs.indexOf("var FALLBACK =");
  end = siteJs.indexOf("\n\n  function $", start);
  if (start < 0 || end < 0) throw new Error("site.js 找不到 FALLBACK 区块");
  suffixStart = end;
} else {
  suffixStart = end + endMark.length;
}
const fallback = `${startMark}\n  var FALLBACK = ${JSON.stringify(meta, null, 2).replace(/\n/g, "\n  ")};\n  ${endMark}`;
siteJs = siteJs.slice(0, start) + fallback + siteJs.slice(suffixStart);
fs.writeFileSync(siteJsPath, siteJs, "utf8");

// download.html 的静态校验值同样要跟随最终产物，避免无脚本/首屏时展示旧哈希。
const downloadHtmlPath = path.join(SITE, "download.html");
if (fs.existsSync(downloadHtmlPath)) {
  let html = fs.readFileSync(downloadHtmlPath, "utf8");
  const fmtSize = (bytes) => {
    if (bytes < 1024) return `${bytes} B`;
    if (bytes < 1048576) return `${(bytes / 1024).toFixed(0)} KB`;
    const mb = bytes / 1048576;
    return mb >= 1024 ? `${(mb / 1024).toFixed(2)} GB` : `${mb.toFixed(1)} MB`;
  };
  for (const file of files) {
    const pattern = new RegExp(
      `(<code class="sha-value" data-sha="${file.id}">)[0-9a-fA-F]{64}(</code>)`,
    );
    if (!pattern.test(html)) {
      throw new Error(`download.html 缺少 ${file.id} 的静态 SHA-256 占位`);
    }
    html = html.replace(pattern, `$1${file.sha256}$2`);
    const sizePattern = new RegExp(`(<span data-size="${file.id}">)[^<]*(</span>)`);
    if (!sizePattern.test(html)) {
      throw new Error(`download.html 缺少 ${file.id} 的静态大小占位`);
    }
    html = html.replace(sizePattern, `$1${fmtSize(file.size)}$2`);
  }
  fs.writeFileSync(downloadHtmlPath, html, "utf8");
}

console.log(`[website] ${version} · ${files.length} files · ${date}`);
for (const file of files) console.log(`  ${file.id}: ${file.size} bytes ${file.sha256}`);
