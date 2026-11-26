//! 链接规范化。
//!
//! GitCode（以及部分国内代码托管平台）返回的 release 资产 URL 可能落在
//! test.gitcode.net / download.gitcode.net 这类在当前网络环境不可达的 CDN 域名上。
//! 统一替换为主站域名 gitcode.com，由其 302 重定向到可达的文件 CDN 并生成签名链接。
//! reqwest 默认自动跟随重定向，因此替换后即可正常下载。

/// 不可达的 CDN 域名 → 主站域名。
const UNREACHABLE_CDN_HOSTS: [&str; 2] = ["test.gitcode.net", "download.gitcode.net"];

/// 规范化下载链接：把不可达的 CDN 域名换成主站域名。
pub fn normalize_url(url: &str) -> String {
    let mut normalized = url.to_string();
    for host in UNREACHABLE_CDN_HOSTS {
        normalized = normalized.replace(&format!("https://{host}/"), "https://gitcode.com/");
        normalized = normalized.replace(&format!("http://{host}/"), "https://gitcode.com/");
    }
    normalized
}
