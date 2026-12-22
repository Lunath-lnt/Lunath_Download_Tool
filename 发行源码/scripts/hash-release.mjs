#!/usr/bin/env node
/** 对已组装完成的发行目录生成同名 .sha256 与 SHA256值.txt。 */
import fs from "node:fs";
import path from "node:path";
import crypto from "node:crypto";
import { fileURLToPath } from "node:url";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(HERE, "..");
const version = JSON.parse(fs.readFileSync(path.join(ROOT, "package.json"), "utf8")).version;
const outIndex = process.argv.indexOf("--out");
const OUT = path.resolve(outIndex >= 0 ? process.argv[outIndex + 1] : path.join(ROOT, "..", "发行版"));
const names = [
  `Lunath Download Tool v${version} 安装程序.exe`,
  `Lunath Download Tool v${version} 绿色版.exe`,
  `Lunath-Extension-${version}.zip`,
  `Lunath-Extension-${version}-Firefox.zip`,
];
const sha = (file) => crypto.createHash("sha256").update(fs.readFileSync(file)).digest("hex");
const blocks = [];
for (const name of names) {
  const file = path.join(OUT, name);
  if (!fs.existsSync(file)) throw new Error(`缺少产物: ${file}`);
  const digest = sha(file);
  fs.writeFileSync(`${file}.sha256`, `${digest}  ${name}\n`, "utf8");
  blocks.push(`文件: ${name}\nSHA256: ${digest.toUpperCase()}\n大小: ${fs.statSync(file).size} bytes`);
  console.log(`${name}\n  SHA256 : ${digest}\n  大小   : ${(fs.statSync(file).size / 1048576).toFixed(2)} MB`);
}
fs.writeFileSync(path.join(OUT, "SHA256值.txt"), `${blocks.join("\n\n")}\n`, "utf8");
