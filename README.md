# Lunath Download Tool

**多线程动态分段下载工具** —— 独立的 Windows 桌面程序（Rust + Tauri 2）。

浏览器与手动粘贴的下载都交给同一套分段引擎：探测 → 动态分段 → 并发拉取 → 落盘改名。
下载期间可用 NDM 式任务弹窗查看进度，程序可常驻系统托盘。

Windows 10 / 11 · 免管理员权限 · 不需要账号 · 以 **GPL-3.0-only** 开源

当前版本：**1.3.0-BETA2**

---

## 下载

| 版本 | 文件 | 大小 | SHA256 |
|---|---|---|---|
| 安装版 | `Lunath Download Tool v1.3.0-BETA2 安装程序.exe` | 8.06 MB | `e25a137ac69dc838722dc553486533522b2cc327bfb42a9f6c7c4190c4106576` |
| 绿色版 | `Lunath Download Tool v1.3.0-BETA2 绿色版.exe` | 7.68 MB | `6ba30b1cd25553d3f8a1b3350066e53fad1f16e9347f1e9b502daa2a3c580a85` |

浏览器扩展：`Lunath-Extension-1.2.4-BETA2.zip`（解压后在扩展页「加载解压缩」即可，
26,017 B，SHA256 `87280bd5beb70641ed2da72c8e74b3a6cd0598f5254680d44396d03da7b8c141`）。

校验值见 Releases 附件中的 SHA256 文件（覆盖全部成品）。

发行版页面：<https://gitcode.com/Lunath/Lunath_Download_Tool/releases>

校验：

```powershell
certutil -hashfile "Lunath Download Tool v1.3.0-BETA2 绿色版.exe" SHA256
```

| | 安装版 | 绿色版 |
|---|---|---|
| 安装方式 | 自解压安装器（内嵌程序与许可文件，装前逐文件校验载荷） | 单个 exe，双击即用 |
| 使用协议页 | 有（不同意无法继续） | 程序内「关于」页可查看 |
| 快捷方式 | 可勾选桌面（默认勾选）/ 开始菜单（默认不勾选） | 手动创建 |
| 数据位置 | `%APPDATA%` / `%LOCALAPPDATA%` | 同左 |

安装版默认装到 `%LOCALAPPDATA%\Programs\Lunath Download Tool`，**全程免 UAC**。

---

## v1.3 重点变化

| 变化 | 说明 |
|---|---|
| 线程档位 | 自动档按文件大小与 IO 自适应，上限 64；手动档第一毫秒按选定线程同时建连，可锁定 1–64 |
| 收尾不塌速 | 固定线程在最后 20% 对异常慢段启用 2 MiB 救援拆分；同一慢连接 A/B 总耗时 3.986 → 2.704 秒 |
| 配置真落盘 | 线程、下载窗数据显示、退出行为、主题、语言、限速等自动保存；串行写入、迟到水合保护、失败回滚 |
| 下载窗置顶 | 窗口出现时短暂置顶约 1 秒，随后恢复原层级且不移动位置 |
| 线程真生效 | 手选线程是硬上限，不再被站点学习缓存或 hint 降档；活跃连接显示引擎真实 worker 数 |
| 读数稳定 | 速度统计窗口 1.2 → 0.6 秒、显示平滑 0.8 → 0.4 秒，过滤起步与收尾的假峰值/假最低值 |
| 限速重做 | 任意数值 + KB/秒或 MB/秒，0 表示不限速，改完即时生效并记住 |
| 扩展可点可用 | 名称统一为 Lunath-Extension；点击工具栏图标直接开/关接管，关闭显示红色 OFF；默认开启并在启动时自检桌面端 |
| 轻量与响应 | 设置/关于页按需加载，空闲内存约 35 MB；关窗约 39 ms 隐藏到托盘，取消任务立即消失 |
| 安装器修正 | 安装程序图标与绿色版一致，卸载注册表 InstallLocation / DisplayIcon 修正 |

---

## v1.2 重点变化

| 变化 | 说明 |
|---|---|
| 深色模式重做 | 壁纸自动压暗降饱和，输入框/下拉/按钮全部随主题；下载弹窗跟随系统深色，不再有主界面黑、弹窗白的拼接感 |
| 提速上限放开 | 自动档分段上限 32 → 64；修复"选过 32 线程就永远 32"的旧档位钉死问题；实测大文件可到 158 MB/s（以链路与服务器为准） |
| 进度条顺滑 | 弹窗与主界面进度改为逐帧平滑推进，不再一截一截跳；仅渲染层变化，不影响真实进度数据 |
| 自解压安装器 | 安装程序改为单文件自解压：体积更小、一步装完，装前内嵌校验载荷哈希，对不上直接拦下 |
| 扩展交互简化 | 图标单击直接开/关接管，不再需要展开弹窗；状态文字显示真实连接状态（连接成功 / 未连接） |
| 响应即时化 | 下载完成、取消任务、弹窗关闭全部改为即时响应；重复提示自动合并 |

---

## v1.1 重点变化

| 变化 | 说明 |
|---|---|
| 扩展安装重做 | 签名 CRX + 外部扩展注册表，不再要求开发者模式；托管设备可由策略静默安装 |
| 安装/启用分离 | 「安装/修复」负责部署与核验；「启用接管」独立开关，扩展经 `/extension/config` 同步 |
| 安装后核验 | 文件、密钥、CRX、清单、注册表、策略、桥接、心跳 8 项逐条显示 |
| 与 Box 共用扩展 | 同一份 `Lunath_Download_Expand`（1.2.2）同时服务 Box 与下载器，优先下载器 |
| 扩展安装向导 | 向导单独页启动自动进入：自动解压扩展到程序目录的深层文件夹并打开 + 复制文件夹路径 + 打开扩展管理页；教程与 3 张实拍截图内嵌进 exe |
| 包体瘦身 | 移除 33.6 MB 未使用字体，release 启用 LTO/strip/单 codegen；安装包 25.45 → 3.45 MB（含内嵌教程截图） |
| 绿色版单文件 | 扩展、图标、许可文本全部内嵌进 exe，不再有一堆同目录文件 |
| 起步更快 | 首个 ramp 评估窗 2s → 500ms，起步连接上限 16 → 24，扩容判据放宽到 1.05 |
| 断点续传 | 应用重启后自动接续未完成任务（用户主动暂停的除外）；单流也支持 Range 续传 |
| 错峰启动 | 开机自启可设置延迟秒数，等桌面加载完再启动 |
| 弹窗更快 | 下载弹窗改为独立轻量入口，不再加载整套主界面框架 |
| 弹窗行为修正 | 「下载后不关闭窗口」真正生效；不勾选时立即关闭，不再等 1.5 秒 |
| 记录去重 | 完成的任务只在历史区出现一条，活动区不再重复 |
| 图标清晰 | 程序/安装器/托盘/扩展/网页图标统一使用同一新母版，多尺寸 ICO + 按 DPI 单尺寸 PNG |
| 下拉可滚动 | 线程档位展开后可用滚轮选择，不再一滚就收起 |

---

## 特色功能

| 功能 | 说明 |
|---|---|
| 动态分段 | 按文件大小与服务器实际表现自适应；自动档与手动档上限均为 64，手动档可锁定并发数 |
| 磁盘写入优化 | 分段预分配 + 后台合并刷盘，减少随机写与落盘等待 |
| 站点学习 | 记住各域名最优并发（正面 hint + 负面 cap），24h 过期；设置页可重置 |
| 连接复用 | 600s 连接池保活，分段之间不重复握手 |
| 断点续传 | 暂停/继续；重启后自动接续；单流 Range 续传带 If-Range 校验 |
| 单流回退 | 服务器不支持 Range 时自动降级，不报错 |
| 代理支持 | 系统代理 / WPAD 探测 / 多级回退 |
| 进度展示 | NDM 式一任务一窗；可设「不展示」 |
| 浏览器接管 | 扩展拦截下载交给桌面端；桌面端离线时回退浏览器下载 |
| 下载历史 | 完成/取消/失败；可展开看平均/峰值/最低速度、耗时、目录、来源链接 |
| 限速 | 全局限速器，作用于所有任务 |
| 退出方式 | 关闭程序 / 最小化到托盘 / 每次询问 |
| 开机自启 | 可选静默启动与错峰延迟（0–300 秒） |
| 明文报错 | 底层报错转成「是什么错 + 为什么 + 怎么办」，可展开看原文 |
| 多语言 | 简体中文（默认）/ English |

---

## 快速开始

1. 运行 `Lunath Download Tool.exe`
2. 顶部输入框粘贴链接，回车开始
3. 右侧「下载线程数」可选「自动」或锁定并发数
4. 设置 → 退出与托盘：决定关闭按钮的行为
5. 设置 → 全局限速：随时限制总带宽

---

## 浏览器扩展安装

**设置 → 浏览器扩展 → 打开开关**。程序会：

1. 把内嵌扩展释放到 `%APPDATA%\LunathDownloadTool\browser-extension`；
2. 生成本机 RSA 密钥并签名出 CRX3；
3. 写入浏览器外部扩展注册表（Edge / Chrome 都写）；
4. 尽力写入企业策略（托管设备可完全静默）；
5. 自动核验 8 项并显示结果。

安装完成后用「启用接管」开关控制是否接管浏览器下载（扩展每分钟与下载前同步）。

之后**完全退出浏览器再打开**。个人电脑上 Chromium 会把非商店扩展标为「未验证」，
首次需要你在扩展页点一次开关；点过之后一直有效，不会再有开发者模式提示。

> 为什么不能做到零提示：Chrome / Edge 137+ 对非商店扩展强制标记未验证；
> 未加入域、未 MDM 注册的设备上，企业策略强制安装会被浏览器标成 `BLOCKED`。
> 唯一完全无提示的公开分发方式是发布到 Edge 加载项 / Chrome 应用商店。
> 本项目不通过篡改浏览器 `Secure Preferences` 来绕过这条安全边界。
> 详见 [文档/扩展/说明.md](文档/扩展/说明.md)。

桌面端离线时扩展自动回退浏览器原生下载，不会卡住下载。

---

## 数据存放位置

| 内容 | 路径 |
|---|---|
| 设置 | `%APPDATA%\LunathDownloadTool\settings.json` |
| 下载历史 | `%LOCALAPPDATA%\LunathDownloadTool\download-history.json` |
| 引擎缓存（站点学习） | `%APPDATA%\LunathDownloadTool\accel-engine\` |
| 扩展工作区（CRX/更新清单/本机密钥） | `%APPDATA%\LunathDownloadTool\` |
| 实际桥接端口（诊断） | `%LOCALAPPDATA%\LunathDownloadTool\bridge-port.txt` |
| 运行日志 | `%LOCALAPPDATA%\LunathDownloadTool\lunath-download-tool.log` |

卸载时程序会询问是否一并删除这些数据；选「否」则保留。

> 扩展私钥 `extension-key.bin` 只在本机生成与使用，不会上传，也不进入仓库。

---

## 桥接服务

扩展通过 `127.0.0.1:5212`（被占用时顺延到 5232）与桌面端通信。**只监听回环地址**，
外部网络不可达，程序不连接任何自有服务器。

| 路由 | 方法 | 用途 |
|---|---|---|
| `/download` | POST | 提交下载任务 |
| `/status` | GET | 桥接是否在线 + 实际端口 + `product: LunathDownloadTool` |
| `/version` | GET | 版本号 + `product: LunathDownloadTool`，扩展双重身份校验 |
| `/extension/ping` | GET | 扩展心跳 |
| `/ext/update.xml` | GET | 自托管扩展更新清单 |
| `/ext/extension.crx` | GET | 自托管签名 CRX |

保存目录**不接受扩展指定**，统一走应用内「下载位置」——否则任何本地网页都能借扩展之手
把文件写到任意路径。

---

## 从源码构建

环境：Rust 1.85+、Node 20+（或 Bun 1.4+）、Windows 10/11 + WebView2；**不再需要 NSIS**。

```bash
cd 发行源码
npm install
npm run release              # 图标 → 前端 → 主程序 → 自解压安装程序 → 绿色版单 exe
npm run release -- --no-icon # 只改代码时跳过图标重绘
npm run release -- --no-cargo --no-icon   # 只改安装器/许可文本时复用主程序
```

分步：

```bash
cd 发行源码
npm run icon:build
npm run icon:check
npm run build
cd src-tauri
cargo build --release --features custom-protocol -j 2
```

#### 构建目录必须在纯 ASCII 路径

`cargo` 的目标目录**不要放在含中文的路径下**。MSVC 编译 `ring` 的 C 文件时，
输出路径含中文会失败（`cl.exe` 退出码 2）。本机默认目标目录是 `D:\cargo-target-ldt`，
可用环境变量覆盖：

```powershell
$env:CARGO_TARGET_DIR = "D:\cargo-target-ldt"
cargo build --release --features custom-protocol -j 2
```

`scripts/build-release.mjs` 已默认使用该路径，并把它传给 `cargo` 与产物定位。

> `--features custom-protocol` 不能省：少了它 release 版会去找开发服务器而白屏。

版本号只在 `发行源码/package.json` 写一次，由 `scripts/sync-version.mjs` 同步到
`tauri.conf.json`、主程序与安装器的 `Cargo.toml` / `Cargo.lock`、`installer.nsi` 和 npm 锁文件。扩展版本独立维护为 `1.2.4-BETA2`（manifest 数字版本 `1.2.4`）：

```bash
npm run version:set 1.3.0-BETA2
npm run version:check
```

---

## 项目结构

```
├── 发行源码/                       主程序源码
│   ├── src/                          主界面（React 19 + Chakra UI 2 + i18next）
│   │   ├── pages/                    DownloadPage / SettingsPage / AboutPage
│   │   ├── popup/                    下载弹窗的独立轻量入口（不含 Chakra/i18n）
│   │   ├── lib/                      错误明文、速度统计、历史、线程配置
│   │   ├── components/               外壳、标题栏、壁纸、卡片、下拉
│   │   └── locales/                  zh / en
│   ├── popup.html                    弹窗入口（Vite 多页构建）
│   ├── src-tauri/
│   │   ├── src/                      任务宿主、弹窗、桥接、托盘、扩展安装、设置
│   │   ├── src/extension_pack.rs     ZIP / CRX3 / RSA 签名 / 扩展 ID
│   │   └── nx-dl-engine/             下载引擎 crate（分段调度核心）
│   ├── installer/                     自解压安装器源码
│   ├── installer-nsis/                旧安装器脚本（当前构建不使用）
│   └── scripts/                      构建 / 图标 / 版本同步 / 密钥扫描
├── 扩展源码/浏览器扩展/               MV3 扩展（只有一个总开关）
├── 文档/                              使用协议、更新日志、开发与扩展说明
└── 发行版/                            构建输出（不入库）
```

构建必需的重复资源保留在原位：主程序与安装器各自持有 Tauri 图标/配置副本，扩展源码与
`发行版/Lunath-Extension-1.2.4-BETA2/` 内容一致，后者用于本地加载；商店 ZIP 与本地加载目录同源。
交付源码不包含 `node_modules`、`target`、`dist` 和自动生成的 schema，构建时按锁文件重新生成。

---

## 常见问题

**下载速度上不去？** 看任务卡的「峰值 / 最低」：最低远低于峰值多半是链路抖动或服务器限速；
再看设置页「全局限速」是否被压住。引擎会自动探测服务器能承受的并发。

**扩展装了但显示未连接？** 确认桌面端在运行；浏览器是否已完全重启；
设置页会分别显示「桥接 / 扩展连接 / 扩展文件」三个状态，卡在哪一步一目了然。
`%LOCALAPPDATA%\LunathDownloadTool\bridge-port.txt` 里有实际端口。

**扩展页显示「未验证」？** 个人电脑的正常表现，点一次启用即可；要彻底消除需发布到商店。

**关掉窗口程序还在？** 「退出时」设成了「最小化到托盘」。托盘左键唤回，右键可退出。

**卸载后设置还在？** 卸载时会询问是否一并删除设置与历史，选「否」就保留。

**杀软报毒？** 安装包未做代码签名，属常见误报。可自行从源码构建比对，或核对发行页 SHA256。

---

## 许可与第三方

- 主许可：**GNU General Public License v3.0**（SPDX：`GPL-3.0-only`）
- 许可全文：[LICENSE](文档/协议/LICENSE.md)
- 第三方清单：[NOTICE](文档/协议/NOTICE.md)（含下载引擎中源自 FluxDown 的 AGPL-3.0 文件与随包字体）
- 版权与许可总说明：[版权与开源许可说明.md](文档/协议/版权与开源许可说明_v1.1.0.md)
- 最终用户使用协议：[文档/协议/使用协议_v1.1.0.md](文档/协议/使用协议_v1.1.0.md)

再分发时请保留上述文件与源码中的版权、许可声明，并按 GPL-3.0 第 6 条提供完整对应源代码。

---

## 反馈

Issues：<https://gitcode.com/Lunath/Lunath_Download_Tool/issues>

提交改动前建议运行：

```bash
npm run icon:check
powershell -File 发行源码/scripts/scan-secrets.ps1
cargo test -p nx-dl-engine
cd 发行源码/src-tauri && cargo test --lib --features custom-protocol
```
