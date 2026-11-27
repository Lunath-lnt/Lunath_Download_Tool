//! 浏览器扩展的打包与签名（CRX3）。
//!
//! 为什么要自己签 CRX：Chrome / Edge 对「加载已解压的扩展程序」只给开发者模式，
//! 重启浏览器就禁用，并伴随「不安全 / 未在商店中列出」提示。要从根源上消掉
//! 这些提示，只有一条合法路径 —— 由企业策略下发的、带签名自托管更新源的 CRX。
//!
//! 流程：
//!   1. 把内嵌在 exe 里的扩展文件写成 ZIP（store 模式，扩展很小）
//!   2. 首次启用时用 Windows CNG 生成 2048 位 RSA 密钥，私钥留在本机应用数据目录
//!   3. 用私钥对 `CRX3 SignedData\0 + header + zip` 做 SHA-256 / PKCS#1 v1.5 签名
//!   4. 扩展 ID = SHA256(SPKI 公钥) 前 16 字节，按 Chrome 规则映射成 a-p
//!
//! 私钥只在本机生成、只在本机使用，不进仓库、不上传（红线第 2 条）。

use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// 随程序分发的扩展文件（编译期内嵌）。
///
/// 内嵌而不是读同目录，是为了绿色版做到「单个 exe」：换机器、换目录、
/// 只拷一个 exe 出去也能完整安装扩展。
pub const EXT_FILES: &[(&str, &[u8])] = &[
    (
        "manifest.json",
        include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../扩展源码/浏览器扩展/manifest.json")),
    ),
    (
        "background.js",
        include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../扩展源码/浏览器扩展/background.js")),
    ),
    (
        "popup.html",
        include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../扩展源码/浏览器扩展/popup.html")),
    ),
    (
        "popup.js",
        include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../扩展源码/浏览器扩展/popup.js")),
    ),
    (
        "options.html",
        include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../扩展源码/浏览器扩展/options.html")),
    ),
    (
        "options.js",
        include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../扩展源码/浏览器扩展/options.js")),
    ),
    (
        "icons/16.png",
        include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../扩展源码/浏览器扩展/icons/16.png")),
    ),
    (
        "icons/32.png",
        include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../扩展源码/浏览器扩展/icons/32.png")),
    ),
    (
        "icons/48.png",
        include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../扩展源码/浏览器扩展/icons/48.png")),
    ),
    (
        "icons/128.png",
        include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../扩展源码/浏览器扩展/icons/128.png")),
    ),
];

/// 用户可见的扩展版本（与桌面端版本号同步，v1.3.2 起不再带 BETA 后缀）。
pub const EXT_VERSION: &str = "1.3.2";
/// Chromium manifest、CRX 更新清单和外部注册表只接受点分数字版本。
pub const EXT_VERSION_NUMERIC: &str = "1.3.2";

/// 扩展在应用数据目录下的固定位置。
pub fn extension_dir(app_data: &Path) -> PathBuf {
    app_data.join("browser-extension")
}

/// 把内嵌的扩展文件写到磁盘（覆盖旧文件）。
pub fn extract_files(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    for (rel, bytes) in EXT_FILES {
        let path = dir.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, bytes)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// ZIP（store，不压缩）
// ---------------------------------------------------------------------------

fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (i, entry) in table.iter_mut().enumerate() {
        let mut c = i as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB88320 ^ (c >> 1) } else { c >> 1 };
        }
        *entry = c;
    }
    let mut crc = 0xFFFF_FFFFu32;
    for b in data {
        crc = table[((crc ^ *b as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc ^ 0xFFFF_FFFF
}

fn put_u16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_le_bytes());
}
fn put_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

/// 生成只含 store 条目的 ZIP。扩展总共几十 KB，没必要引入压缩依赖。
pub fn build_zip(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    let mut central: Vec<u8> = Vec::new();
    // 固定的 DOS 时间戳（2026-01-01 00:00），避免每次构建产物哈希漂移
    let dos_time: u16 = 0;
    let dos_date: u16 = ((2026u16 - 1980) << 9) | (1 << 5) | 1;

    for (name, data) in files {
        let crc = crc32(data);
        let offset = out.len() as u32;
        let name_bytes = name.as_bytes();

        put_u32(&mut out, 0x0403_4B50);
        put_u16(&mut out, 20);
        put_u16(&mut out, 0x0800); // UTF-8 文件名
        put_u16(&mut out, 0); // store
        put_u16(&mut out, dos_time);
        put_u16(&mut out, dos_date);
        put_u32(&mut out, crc);
        put_u32(&mut out, data.len() as u32);
        put_u32(&mut out, data.len() as u32);
        put_u16(&mut out, name_bytes.len() as u16);
        put_u16(&mut out, 0);
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(data);

        put_u32(&mut central, 0x0201_4B50);
        put_u16(&mut central, 20); // version made by
        put_u16(&mut central, 20); // version needed
        put_u16(&mut central, 0x0800);
        put_u16(&mut central, 0);
        put_u16(&mut central, dos_time);
        put_u16(&mut central, dos_date);
        put_u32(&mut central, crc);
        put_u32(&mut central, data.len() as u32);
        put_u32(&mut central, data.len() as u32);
        put_u16(&mut central, name_bytes.len() as u16);
        put_u16(&mut central, 0); // extra
        put_u16(&mut central, 0); // comment
        put_u16(&mut central, 0); // disk
        put_u16(&mut central, 0); // internal attrs
        put_u32(&mut central, 0); // external attrs
        put_u32(&mut central, offset);
        central.extend_from_slice(name_bytes);
    }

    let central_offset = out.len() as u32;
    out.extend_from_slice(&central);
    put_u32(&mut out, 0x0605_4B50);
    put_u16(&mut out, 0);
    put_u16(&mut out, 0);
    put_u16(&mut out, files.len() as u16);
    put_u16(&mut out, files.len() as u16);
    put_u32(&mut out, central.len() as u32);
    put_u32(&mut out, central_offset);
    put_u16(&mut out, 0);
    out
}

// ---------------------------------------------------------------------------
// Protobuf / DER 最小编码
// ---------------------------------------------------------------------------

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let mut b = (v & 0x7F) as u8;
        v >>= 7;
        if v != 0 {
            b |= 0x80;
        }
        out.push(b);
        if v == 0 {
            break;
        }
    }
}

fn put_len_delimited(out: &mut Vec<u8>, field: u64, payload: &[u8]) {
    put_varint(out, (field << 3) | 2);
    put_varint(out, payload.len() as u64);
    out.extend_from_slice(payload);
}

fn der_len(out: &mut Vec<u8>, len: usize) {
    if len < 0x80 {
        out.push(len as u8);
    } else if len <= 0xFF {
        out.push(0x81);
        out.push(len as u8);
    } else {
        out.push(0x82);
        out.extend_from_slice(&(len as u16).to_be_bytes());
    }
}

fn der_tlv(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    der_len(&mut out, body.len());
    out.extend_from_slice(body);
    out
}

/// 由 RSA 模数与指数拼出 SubjectPublicKeyInfo（DER）。
fn spki_from_rsa(modulus: &[u8], exponent: &[u8]) -> Vec<u8> {
    // INTEGER 需要保留符号位：最高位为 1 时补 0x00
    let mut int_mod = vec![0x02];
    let mod_body_len = modulus.len() + usize::from(modulus.first().map(|b| b & 0x80 != 0).unwrap_or(false));
    der_len(&mut int_mod, mod_body_len);
    if modulus.first().map(|b| b & 0x80 != 0).unwrap_or(false) {
        int_mod.push(0);
    }
    int_mod.extend_from_slice(modulus);

    let mut int_exp = vec![0x02];
    der_len(&mut int_exp, exponent.len());
    int_exp.extend_from_slice(exponent);

    let mut rsa_pub_body = Vec::new();
    rsa_pub_body.extend_from_slice(&int_mod);
    rsa_pub_body.extend_from_slice(&int_exp);
    let rsa_pub = der_tlv(0x30, &rsa_pub_body);

    // AlgorithmIdentifier: rsaEncryption + NULL
    let oid = [0x06, 0x09, 0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01, 0x01];
    let null = [0x05, 0x00];
    let mut alg_body = Vec::new();
    alg_body.extend_from_slice(&oid);
    alg_body.extend_from_slice(&null);
    let alg = der_tlv(0x30, &alg_body);

    // BIT STRING：0 个未用位 + rsa_pub
    let mut bit_body = vec![0x00];
    bit_body.extend_from_slice(&rsa_pub);
    let bit = der_tlv(0x03, &bit_body);

    let mut spki_body = Vec::new();
    spki_body.extend_from_slice(&alg);
    spki_body.extend_from_slice(&bit);
    der_tlv(0x30, &spki_body)
}

/// Chrome 扩展 ID：SHA256(SPKI) 前 16 字节，每个 nibble 映射 0-9a-f → a-p。
pub fn extension_id(spki: &[u8]) -> String {
    let digest = Sha256::digest(spki);
    let mut id = String::with_capacity(32);
    for b in &digest[..16] {
        for nibble in [b >> 4, b & 0x0F] {
            id.push(char::from(b'a' + nibble));
        }
    }
    id
}

// ---------------------------------------------------------------------------
// Windows CNG：RSA 生成 / 导入 / 签名
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod cng {
    use super::spki_from_rsa;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Security::Cryptography::{
        BCryptCloseAlgorithmProvider, BCryptDestroyKey, BCryptExportKey, BCryptFinalizeKeyPair,
        BCryptGenerateKeyPair, BCryptImportKeyPair, BCryptOpenAlgorithmProvider, BCryptSignHash,
        BCRYPT_PKCS1_PADDING_INFO,
    };

    fn wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
    }

    pub struct RsaKey {
        pub spki: Vec<u8>,
        pub private_blob: Vec<u8>,
    }

    /// 生成 2048 位 RSA 密钥，返回 SPKI 与私钥 BLOB。
    pub fn generate() -> Result<RsaKey, String> {
        unsafe {
            let alg_name = wide("RSA");
            let mut alg = std::ptr::null_mut();
            let st = BCryptOpenAlgorithmProvider(&mut alg, alg_name.as_ptr(), std::ptr::null(), 0);
            if st < 0 {
                return Err(format!("打开 RSA 算法失败: 0x{st:08x}"));
            }
            let mut key = std::ptr::null_mut();
            let st = BCryptGenerateKeyPair(alg, &mut key, 2048, 0);
            if st < 0 {
                BCryptCloseAlgorithmProvider(alg, 0);
                return Err(format!("生成密钥失败: 0x{st:08x}"));
            }
            let st = BCryptFinalizeKeyPair(key, 0);
            if st < 0 {
                BCryptDestroyKey(key);
                BCryptCloseAlgorithmProvider(alg, 0);
                return Err(format!("完成密钥失败: 0x{st:08x}"));
            }

            let priv_blob = export(key, "RSAPRIVATEBLOB")?;
            let pub_blob = export(key, "RSAPUBLICBLOB")?;
            BCryptDestroyKey(key);
            BCryptCloseAlgorithmProvider(alg, 0);

            let (modulus, exponent) = split_public_blob(&pub_blob)?;
            Ok(RsaKey {
                spki: spki_from_rsa(modulus, exponent),
                private_blob: priv_blob,
            })
        }
    }

    pub fn spki_from_private_blob(blob: &[u8]) -> Result<Vec<u8>, String> {
        unsafe {
            let alg_name = wide("RSA");
            let mut alg = std::ptr::null_mut();
            let st = BCryptOpenAlgorithmProvider(&mut alg, alg_name.as_ptr(), std::ptr::null(), 0);
            if st < 0 {
                return Err(format!("打开 RSA 算法失败: 0x{st:08x}"));
            }
            let mut key = std::ptr::null_mut();
            let blob_type = wide("RSAPRIVATEBLOB");
            let st = BCryptImportKeyPair(
                alg,
                std::ptr::null_mut(),
                blob_type.as_ptr(),
                &mut key,
                blob.as_ptr(),
                blob.len() as u32,
                0,
            );
            if st < 0 {
                BCryptCloseAlgorithmProvider(alg, 0);
                return Err(format!("导入私钥失败: 0x{st:08x}"));
            }
            let pub_blob = export(key, "RSAPUBLICBLOB")?;
            BCryptDestroyKey(key);
            BCryptCloseAlgorithmProvider(alg, 0);
            let (modulus, exponent) = split_public_blob(&pub_blob)?;
            Ok(spki_from_rsa(modulus, exponent))
        }
    }

    unsafe fn export(
        key: windows_sys::Win32::Foundation::HANDLE,
        blob_type: &str,
    ) -> Result<Vec<u8>, String> {
        let ty = wide(blob_type);
        let mut needed: u32 = 0;
        let st = BCryptExportKey(
            key,
            std::ptr::null_mut(),
            ty.as_ptr(),
            std::ptr::null_mut(),
            0,
            &mut needed,
            0,
        );
        if st < 0 || needed == 0 {
            return Err(format!("读取密钥长度失败: 0x{st:08x}"));
        }
        let mut buf = vec![0u8; needed as usize];
        let st = BCryptExportKey(
            key,
            std::ptr::null_mut(),
            ty.as_ptr(),
            buf.as_mut_ptr(),
            needed,
            &mut needed,
            0,
        );
        if st < 0 {
            return Err(format!("导出密钥失败: 0x{st:08x}"));
        }
        buf.truncate(needed as usize);
        Ok(buf)
    }

    /// BCRYPT_RSAKEY_BLOB 头部是 6 个 ULONG（24 字节）：
    /// magic(4) bitlen(4) cbPublicExp(4) cbModulus(4) cbPrime1(4) cbPrime2(4)，
    /// 随后是 publicExp 与 modulus（均大端）。公钥 BLOB 的两个 cbPrime 为 0。
    fn split_public_blob(blob: &[u8]) -> Result<(&[u8], &[u8]), String> {
        const HEADER: usize = 24;
        if blob.len() < HEADER {
            return Err("公钥 BLOB 长度异常".into());
        }
        let cb_exp = u32::from_le_bytes(blob[8..12].try_into().unwrap()) as usize;
        let cb_mod = u32::from_le_bytes(blob[12..16].try_into().unwrap()) as usize;
        let exp_start = HEADER;
        let mod_start = exp_start + cb_exp;
        if blob.len() < mod_start + cb_mod {
            return Err("公钥 BLOB 截断".into());
        }
        Ok((&blob[mod_start..mod_start + cb_mod], &blob[exp_start..mod_start]))
    }

    /// 用私钥对 SHA-256 摘要做 PKCS#1 v1.5 签名。
    pub fn sign(private_blob: &[u8], digest: &[u8]) -> Result<Vec<u8>, String> {
        let sha256_name = wide("SHA256");
        unsafe {
            let alg_name = wide("RSA");
            let mut alg = std::ptr::null_mut();
            let st = BCryptOpenAlgorithmProvider(&mut alg, alg_name.as_ptr(), std::ptr::null(), 0);
            if st < 0 {
                return Err(format!("打开 RSA 算法失败: 0x{st:08x}"));
            }
            let mut key = std::ptr::null_mut();
            let blob_type = wide("RSAPRIVATEBLOB");
            let st = BCryptImportKeyPair(
                alg,
                std::ptr::null_mut(),
                blob_type.as_ptr(),
                &mut key,
                private_blob.as_ptr(),
                private_blob.len() as u32,
                0,
            );
            if st < 0 {
                BCryptCloseAlgorithmProvider(alg, 0);
                return Err(format!("导入私钥失败: 0x{st:08x}"));
            }
            let mut needed: u32 = 0;
            // PKCS#1 v1.5 必须带 padding info 指明摘要算法，否则 CNG 返回
            // STATUS_INVALID_PARAMETER（0xC000000D）。
            let mut padding = BCRYPT_PKCS1_PADDING_INFO {
                pszAlgId: sha256_name.as_ptr(),
            };
            let padding_ptr = &mut padding as *mut _ as *const std::ffi::c_void;
            // BCRYPT_PAD_PKCS1 = 0x00000002
            let st = BCryptSignHash(
                key,
                padding_ptr,
                digest.as_ptr(),
                digest.len() as u32,
                std::ptr::null_mut(),
                0,
                &mut needed,
                0x0000_0002,
            );
            if st < 0 || needed == 0 {
                BCryptDestroyKey(key);
                BCryptCloseAlgorithmProvider(alg, 0);
                return Err(format!("读取签名长度失败: 0x{st:08x}"));
            }
            let mut sig = vec![0u8; needed as usize];
            let st = BCryptSignHash(
                key,
                padding_ptr,
                digest.as_ptr(),
                digest.len() as u32,
                sig.as_mut_ptr(),
                needed,
                &mut needed,
                0x0000_0002,
            );
            BCryptDestroyKey(key);
            BCryptCloseAlgorithmProvider(alg, 0);
            if st < 0 {
                return Err(format!("签名失败: 0x{st:08x}"));
            }
            sig.truncate(needed as usize);
            Ok(sig)
        }
    }
}

#[cfg(windows)]
pub use cng::{generate as cng_generate, sign, spki_from_private_blob, RsaKey};

/// 未在 Windows 上时（开发机 lint）给出可编译的空实现。
#[cfg(not(windows))]
pub fn spki_from_private_blob(_blob: &[u8]) -> Result<Vec<u8>, String> {
    Err("仅支持 Windows".into())
}
#[cfg(not(windows))]
pub fn sign(_blob: &[u8], _digest: &[u8]) -> Result<Vec<u8>, String> {
    Err("仅支持 Windows".into())
}

/// 生成 CRX3 包。
pub fn build_crx(zip: &[u8], spki: &[u8], private_blob: &[u8], ext_id: &str) -> Result<Vec<u8>, String> {
    // SignedData { 1: crx_id }
    let mut crx_id_bytes = vec![0u8; 16];
    let raw_id = decode_extension_id(ext_id)?;
    crx_id_bytes.copy_from_slice(&raw_id);
    let mut signed_data = Vec::new();
    put_len_delimited(&mut signed_data, 1, &crx_id_bytes);

    let mut signed_message = Vec::new();
    signed_message.extend_from_slice(b"CRX3 SignedData\x00");
    signed_message.extend_from_slice(&(signed_data.len() as u32).to_le_bytes());
    signed_message.extend_from_slice(&signed_data);
    signed_message.extend_from_slice(zip);

    let digest = Sha256::digest(&signed_message);
    let signature = sign(private_blob, &digest)?;

    // AsymmetricKeyProof { 1: public_key, 2: signature }
    let mut proof = Vec::new();
    put_len_delimited(&mut proof, 1, spki);
    put_len_delimited(&mut proof, 2, &signature);

    let mut header = Vec::new();
    put_len_delimited(&mut header, 2, &proof); // sha256_with_rsa
    put_len_delimited(&mut header, 10_000, &signed_data); // signed_header_data

    let mut out = Vec::with_capacity(12 + header.len() + zip.len());
    out.extend_from_slice(b"Cr24");
    out.extend_from_slice(&3u32.to_le_bytes());
    out.extend_from_slice(&(header.len() as u32).to_le_bytes());
    out.extend_from_slice(&header);
    out.extend_from_slice(zip);
    Ok(out)
}

fn decode_extension_id(id: &str) -> Result<[u8; 16], String> {
    let bytes = id.as_bytes();
    if bytes.len() != 32 {
        return Err(format!("扩展 ID 长度非法: {id}"));
    }
    let mut out = [0u8; 16];
    for (i, pair) in bytes.chunks(2).enumerate() {
        let hi = pair[0].checked_sub(b'a').ok_or("扩展 ID 含非法字符")?;
        let lo = pair[1].checked_sub(b'a').ok_or("扩展 ID 含非法字符")?;
        if hi > 15 || lo > 15 {
            return Err("扩展 ID 含非法字符".into());
        }
        out[i] = (hi << 4) | lo;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_manifest_keeps_chromium_version_numeric() {
        let manifest: serde_json::Value =
            serde_json::from_slice(EXT_FILES[0].1).expect("manifest must be valid JSON");
        assert_eq!(manifest["version"], EXT_VERSION_NUMERIC);
        assert_eq!(manifest["version_name"], EXT_VERSION);
        assert!(EXT_VERSION_NUMERIC.split('.').all(|part| {
            !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit())
        }));
    }

    #[test]
    fn zip_has_expected_magic_and_entries() {
        let zip = build_zip(&[("a.txt", b"hello"), ("b/c.txt", b"world")]);
        assert_eq!(&zip[..4], b"PK\x03\x04");
        // EOCD 在末尾
        assert_eq!(&zip[zip.len() - 22..zip.len() - 18], b"PK\x05\x06");
    }

    #[test]
    fn extension_id_is_32_chars_in_range() {
        let id = extension_id(b"not-really-spki");
        assert_eq!(id.len(), 32);
        assert!(id.bytes().all(|b| (b'a'..=b'p').contains(&b)));
    }

    #[test]
    fn spki_wraps_rsa_key() {
        let spki = spki_from_rsa(&[0xAB; 256], &[0x01, 0x00, 0x01]);
        // SEQUENCE 头 + rsaEncryption OID 必须在
        assert_eq!(spki[0], 0x30);
        assert!(spki
            .windows(9)
            .any(|w| w == [0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01, 0x01]));
    }

    /// 签名原语自检：把 sha256("hello") 的签名与公钥导出，供 Node 验签。
    #[test]
    #[cfg(windows)]
    fn signature_primitive_fixture() {
        let key = cng_generate().expect("生成密钥失败");
        let digest = Sha256::digest(b"hello");
        let sig = sign(&key.private_blob, &digest).expect("签名失败");
        let dir = std::env::temp_dir().join("agent-lunath-ext");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("hello.sig"), &sig).unwrap();
        std::fs::write(dir.join("hello.der"), &key.spki).unwrap();
    }

    /// 生成一份真实签名的 CRX，供外部脚本用标准库验签（node crypto）。
    /// 产物写到 %TEMP%\agent-lunath-ext\，不在仓库里留私钥。
    #[test]
    #[cfg(windows)]
    fn crx_signature_fixture() {
        let key = match cng_generate() {
            Ok(k) => k,
            Err(e) => panic!("CNG 生成密钥失败: {e}"),
        };
        let id = extension_id(&key.spki);
        let zip = build_zip(EXT_FILES);
        let crx = build_crx(&zip, &key.spki, &key.private_blob, &id).expect("CRX 生成失败");
        let dir = std::env::temp_dir().join("agent-lunath-ext");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("extension.crx"), &crx).unwrap();
        std::fs::write(dir.join("public.der"), &key.spki).unwrap();
        std::fs::write(dir.join("id.txt"), &id).unwrap();
        std::fs::write(dir.join("manifest.json"), EXT_FILES[0].1).unwrap();
        assert_eq!(&crx[..4], b"Cr24");
    }
}
