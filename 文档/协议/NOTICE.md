Lunath Download Tool
Copyright (C) 2026 Lunath

主许可   : GNU General Public License v3.0 (SPDX: GPL-3.0-only)
许可全文 : 文档/LICENSE.md  |  文档/LICENSES/GPL-3.0.txt（安装目录）
项目说明 : 文档/协议/版权与开源许可说明_v1.1.0.md（源码）
用户协议 : 文档/使用协议.md

This product includes software developed by third parties.
第三方组件清单（每项一行：名称 | 来源 URL | 许可 (SPDX) | 涉及文件 | 是否修改）

FluxDown | https://github.com/zerx-lab/FluxDown | AGPL-3.0-only | 发行源码/src-tauri/nx-dl-engine/src/downloader.rs | 是（裁剪：移除 DownloadParams/run_download 管理层，仅保留协调器所需原语）
FluxDown | https://github.com/zerx-lab/FluxDown | AGPL-3.0-only | 发行源码/src-tauri/nx-dl-engine/src/segment_coordinator.rs | 是（接口适配）
FluxDown | https://github.com/zerx-lab/FluxDown | AGPL-3.0-only | 发行源码/src-tauri/nx-dl-engine/src/segment_advisor.rs | 是（接口适配）
FluxDown | https://github.com/zerx-lab/FluxDown | AGPL-3.0-only | 发行源码/src-tauri/nx-dl-engine/src/proxy_config.rs | 是（接口适配）
FluxDown | https://github.com/zerx-lab/FluxDown | AGPL-3.0-only | 发行源码/src-tauri/nx-dl-engine/src/speed_limiter.rs | 是（接口适配）
FluxDown | https://github.com/zerx-lab/FluxDown | AGPL-3.0-only | 发行源码/src-tauri/nx-dl-engine/src/perf_probe.rs | 是（接口适配）
Tauri / Tauri 插件 | https://github.com/tauri-apps/tauri | MIT OR Apache-2.0 | 发行源码/src-tauri/Cargo.toml, 发行源码/src-tauri/tauri.conf.json | 否
React / React DOM | https://github.com/facebook/react | MIT | 发行源码/package.json, 发行源码/src | 否
Chakra UI | https://github.com/chakra-ui/chakra-ui | MIT | 发行源码/package.json, 发行源码/src | 否
Emotion | https://github.com/emotion-js/emotion | MIT | 发行源码/package.json | 否
i18next / react-i18next | https://github.com/i18next/i18next | MIT | 发行源码/package.json, 发行源码/src | 否
lucide-react | https://github.com/lucide-icons/lucide | ISC | 发行源码/package.json | 否
react-router-dom | https://github.com/remix-run/react-router | MIT | 发行源码/package.json | 否
React Icons | https://github.com/react-icons/react-icons | MIT | 发行源码/package.json | 否
zustand | https://github.com/pmndrs/zustand | MIT | 发行源码/package.json | 否
framer-motion | https://github.com/framer/motion | MIT | 发行源码/package.json | 否
reqwest | https://github.com/seanmonstar/reqwest | MIT OR Apache-2.0 | 发行源码/src-tauri/Cargo.toml, 发行源码/src-tauri/nx-dl-engine/Cargo.toml | 否
tokio | https://github.com/tokio-rs/tokio | MIT | 发行源码/src-tauri/Cargo.toml, 发行源码/src-tauri/nx-dl-engine/Cargo.toml | 否
axum | https://github.com/tokio-rs/axum | MIT | 发行源码/src-tauri/Cargo.toml | 否
serde / serde_json | https://github.com/serde-rs/serde | MIT OR Apache-2.0 | 发行源码/src-tauri/Cargo.toml, 发行源码/src-tauri/nx-dl-engine/Cargo.toml | 否
windows-sys / windows | https://github.com/microsoft/windows-rs | MIT OR Apache-2.0 | 发行源码/src-tauri/Cargo.toml, 发行源码/src-tauri/nx-dl-engine/Cargo.toml | 否
async-compression | https://github.com/Nullus157/async-compression | MIT OR Apache-2.0 | 发行源码/src-tauri/nx-dl-engine/Cargo.toml | 否
thiserror | https://github.com/dtolnay/thiserror | MIT OR Apache-2.0 | 发行源码/src-tauri/nx-dl-engine/Cargo.toml | 否
librqbit | https://github.com/ikatson/rqbit | Apache-2.0 | 发行源码/src-tauri/Cargo.toml | 否（BitTorrent 核心库）
librqbit-utp | https://github.com/ikatson/librqbit-utp | Apache-2.0 | 发行源码/src-tauri/vendor/librqbit-utp | 是（仅将 ringbuf 依赖升至修复内存安全公告的 0.5.2+；未改算法）
其他 Rust 间接依赖（bytes/base64/encoding_rs/url/chrono/uuid/dirs/sha2/log/futures-util/tokio-util/winreg/tower-http/env_logger 等） | https://crates.io | MIT OR Apache-2.0 | 发行源码/src-tauri/Cargo.toml, 发行源码/src-tauri/nx-dl-engine/Cargo.toml | 否
其他前端间接依赖（@tauri-apps/* 插件、i18next-browser-languagedetector、sharp/vite/typescript/eslint/vitest/prettier 等构建工具） | https://www.npmjs.com | MIT / Apache-2.0 / ISC | 发行源码/package.json | 否

源码保留字体（不编入可执行文件；逐项证据见 assets/fonts/README.md）
Sinter-Regular.otf | Adobe / The Inter Project Authors | SIL OFL 1.1 | 发行源码/assets/fonts/Sinter-Regular.otf | 否（未修改字形）
MiSansVF.ttf | Beijing Xiaomi Mobile Software Co.,Ltd. | 小米 MiSans 字体授权 | 发行源码/assets/fonts/MiSansVF.ttf | 否
Cubic.ttf | Cubic 11 (俐方體11號) | 字体内嵌自由软件声明（可商用、可修改） | 发行源码/assets/fonts/Cubic.ttf | 否

SIL Open Font License 1.1 全文：文档/LICENSES/OFL-1.1.txt

AGPL-3.0 义务声明（不弱化、不删除）
1. 上述 6 个 FluxDown 来源文件（downloader.rs、segment_coordinator.rs、segment_advisor.rs、proxy_config.rs、speed_limiter.rs、perf_probe.rs）继续以 AGPL-3.0 授权，文件头的 "AGPL-3.0 SOURCE PORT NOTICE" 声明必须原样保留。
2. 对上述文件的任何修改（含裁剪、接口适配）仍受 AGPL-3.0 约束；再分发时必须继续以 AGPL-3.0 授权、保留原始声明，并按 AGPL-3.0 第 13 条提供完整对应源码。
3. 上述文件依据 GPL-3.0 第 13 条并入本项目（GPL-3.0-only）；本项目以源码形式开源分发，AGPL-3.0 的源码提供义务由源码公开本身及随附源码包满足。
4. 本 NOTICE 不构成对 AGPL-3.0 任何权利、义务或限制的削减；AGPL-3.0 全文见 文档/LICENSES/AGPL-3.0.txt。

---
