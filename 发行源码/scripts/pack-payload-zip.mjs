#!/usr/bin/env node
/**
 * 生成安装器内嵌载荷 payload.zip（大文件用 zstd 压缩）。
 *
 * 用法: node --no-warnings scripts/pack-payload-zip.mjs <暂存目录> <输出 payload.zip>
 *
 * 为什么不用 .NET 的 ZipFile：
 * - ZipFile 只会 Deflate，主程序 7.76 MiB 只能压到 3.80 MiB；
 *   zstd-19 能压到约 3.09 MiB，解压耗时与 Deflate 相当（约 20 毫秒），
 *   安装器整体因此小了约 0.7 MiB。
 * - ZIP 由本脚本直接写：不小于 64 KiB 的文件用 zstd（方法 93），
 *   更小的用 Deflate（方法 8，zstd 帧头在小文件上不划算），压不动就原样存储。
 * - 写完逐条解压回读比对 SHA-256，解不回原样就不产出。
 *
 * 解压端是安装器的 zip crate（features = deflate + zstd），两边方法编号必须对得上。
 */
import { closeSync, openSync, readFileSync, readdirSync, statSync, writeSync } from "node:fs";
import { createHash } from "node:crypto";
import { join } from "node:path";
import {
  constants,
  crc32,
  deflateRawSync,
  inflateRawSync,
  zstdCompressSync,
  zstdDecompressSync,
} from "node:zlib";

const [, , srcDir, outFile] = process.argv;
if (!srcDir || !outFile) {
  console.error("用法: node --no-warnings scripts/pack-payload-zip.mjs <暂存目录> <输出 payload.zip>");
  process.exit(2);
}
if (typeof zstdCompressSync !== "function") {
  console.error("当前 Node 不支持 zstd（需要 22.15 及以上），无法生成载荷");
  process.exit(3);
}

const STORE = 0;
const DEFLATE = 8;
const ZSTD = 93;
const FLAG_UTF8 = 0x0800;
const ZSTD_MIN = 64 * 1024;
const MAX_OUT = 64 * 1024 * 1024;

/** 递归列出暂存目录下的文件，相对路径用 / 分隔，按名称排序保证产物稳定。 */
function walk(dir, base = "") {
  const out = [];
  for (const name of readdirSync(dir)) {
    const full = join(dir, name);
    const rel = base ? `${base}/${name}` : name;
    if (statSync(full).isDirectory()) out.push(...walk(full, rel));
    else out.push({ name: rel, full });
  }
  return out.sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0));
}

function dosDateTime(d) {
  return {
    time: (d.getHours() << 11) | (d.getMinutes() << 5) | (d.getSeconds() >> 1),
    date: ((d.getFullYear() - 1980) << 9) | ((d.getMonth() + 1) << 5) | d.getDate(),
  };
}

const sha256 = (b) => createHash("sha256").update(b).digest("hex");

const files = walk(srcDir);
const parts = [];
const central = [];
const summary = [];
let offset = 0;

for (const f of files) {
  const raw = readFileSync(f.full);
  let method = STORE;
  let data = raw;
  let note = "store";
  if (raw.length > 0) {
    const zstd = raw.length >= ZSTD_MIN;
    const packed = zstd
      ? zstdCompressSync(raw, {
          params: { [constants.ZSTD_c_compressionLevel]: 19 },
        })
      : deflateRawSync(raw, { level: 9 });
    if (packed.length < raw.length) {
      method = zstd ? ZSTD : DEFLATE;
      data = packed;
      note = zstd ? "zstd-19" : "deflate-9";
    }
  }

  // 回读：按写进去的方法解一遍，必须与源文件逐字节一致
  const back =
    method === ZSTD
      ? zstdDecompressSync(data, { maxOutputLength: MAX_OUT })
      : method === DEFLATE
        ? inflateRawSync(data)
        : data;
  if (back.length !== raw.length || sha256(back) !== sha256(raw)) {
    console.error(`回读校验失败：${f.name}`);
    process.exit(4);
  }

  const name = Buffer.from(f.name, "utf8");
  const version = method === ZSTD ? 63 : 20;
  const { time, date } = dosDateTime(statSync(f.full).mtime);
  const checksum = crc32(raw) >>> 0;

  const local = Buffer.alloc(30);
  local.writeUInt32LE(0x04034b50, 0);
  local.writeUInt16LE(version, 4);
  local.writeUInt16LE(FLAG_UTF8, 6);
  local.writeUInt16LE(method, 8);
  local.writeUInt16LE(time, 10);
  local.writeUInt16LE(date, 12);
  local.writeUInt32LE(checksum, 14);
  local.writeUInt32LE(data.length, 18);
  local.writeUInt32LE(raw.length, 22);
  local.writeUInt16LE(name.length, 26);
  local.writeUInt16LE(0, 28);
  parts.push(local, name, data);

  const entry = Buffer.alloc(46);
  entry.writeUInt32LE(0x02014b50, 0);
  entry.writeUInt16LE(63, 4); // version made by：MS-DOS 6.3
  entry.writeUInt16LE(version, 6);
  entry.writeUInt16LE(FLAG_UTF8, 8);
  entry.writeUInt16LE(method, 10);
  entry.writeUInt16LE(time, 12);
  entry.writeUInt16LE(date, 14);
  entry.writeUInt32LE(checksum, 16);
  entry.writeUInt32LE(data.length, 20);
  entry.writeUInt32LE(raw.length, 24);
  entry.writeUInt16LE(name.length, 28);
  entry.writeUInt32LE(offset, 42);
  central.push(entry, name);

  summary.push(`  ${f.name}: ${raw.length} -> ${data.length} 字节（${note}）`);
  offset += local.length + name.length + data.length;
}

const cdOffset = offset;
const cdSize = central.reduce((n, b) => n + b.length, 0);
const eocd = Buffer.alloc(22);
eocd.writeUInt32LE(0x06054b50, 0);
eocd.writeUInt16LE(files.length, 8);
eocd.writeUInt16LE(files.length, 10);
eocd.writeUInt32LE(cdSize, 12);
eocd.writeUInt32LE(cdOffset, 16);

const fd = openSync(outFile, "w");
try {
  for (const chunk of [...parts, ...central, eocd]) {
    const view = chunk instanceof Uint8Array ? chunk : Uint8Array.from(chunk);
    writeAll(fd, view);
  }
} finally {
  closeSync(fd);
}
summary.forEach((line) => console.log(line));
console.log(`payload.zip 写出 ${files.length} 个条目，共 ${eocd.length + cdSize + cdOffset} 字节`);

function writeAll(fd, view) {
  let written = 0;
  while (written < view.length) {
    written += writeSync(fd, view, written, view.length - written);
  }
}
