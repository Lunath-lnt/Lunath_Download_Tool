# Lunath Download Tool v1.4.0

**多线程动态分段下载工具**，Windows 10/11 桌面应用，使用 Rust + Tauri 2 构建。支持 HTTP(S) 多连接 Range 分片、断点续传、Chromium/Edge/Firefox 浏览器接管、代理管理、全量队列、MCP 与 BitTorrent。代理与 Firefox 扩展在极简模式和全量模式下均可使用。

当前版本：**1.4.0**  
许可证：**GPL-3.0-only**  
仓库：<https://gitcode.com/Lunath/Lunath_Download_Tool>

## 下载

| 成品 | 文件 | 大小 | SHA-256（小写） |
|---|---|---|---|
| 安装版 | `Lunath Download Tool v1.4.0 安装程序.exe` | 9,428,992 B | `cc98538fa70bde38e4a232739936882dbc37529e31caeb59743711349ec4a6bd` |
| 绿色版 | `Lunath Download Tool v1.4.0 绿色版.exe` | 12,116,480 B | `aa9465772357b2698eb1ba16ba7b52ffbfa8776b04532563170ac5f51cfcb5e1` |
| Chromium 扩展 | `Lunath-Extension-1.4.0.zip` | 52,845 B | `70464ee9b83e12f6ea7ecf72c8a948facba86ccd96af7f703bb0ade582f151a2` |
| Firefox 扩展 | `Lunath-Extension-1.4.0-Firefox.zip` | 53,014 B | `72e5204b77d850476ca2d8f2d288204c027389a4ce6b6ee1803104464fa17814` |

`发行版/` 内每个成品均附同名 `.sha256` 文件，并另有一份汇总 `SHA256值.txt`。安装器载荷中的主程序与实际绿色版为同一份构建产物，发布门禁会自动比对哈希。

校验示例：

```powershell
Get-FileHash "Lunath Download Tool v1.4.0 绿色版.exe" -Algorithm SHA256
```

## v1.4.0 重点变化

### 全量模式

设置页新增「全量模式」总开关，**默认关闭**；关闭时保持极简下载界面。开启后界面发生明显变化：侧栏出现「队列调度 / MCP 终端 / 磁链引擎」快捷矩阵，下载页展开队列与磁链面板，设置页增加「全量引擎」分页与橙色识别。

- 同时下载上限：默认 5，可调 1–30（限制真正占用下载槽位的任务进程）
- 等待队列：FIFO、LIFO、按名称、大文件优先、手动上移/下移
- AI Agent MCP：本机 Streamable HTTP 端点，独立 Bearer 令牌，可复制客户端配置
- BitTorrent：magnet v1、持久化会话、fastresume、暂停/继续/移除（librqbit）

### 设置页分页（极简 / 全量通用）

- 「设置」主标题下改为分页导航：启动、下载、代理、扩展、系统与外观；开启全量模式后额外显示「全量引擎」。不再是一整条需要长距离滚动的设置列表。
- 代理管理不再局限于全量模式：全局默认线路、按 host / URL 通配规则选择代理或强制直连，支持新增、编辑、删除；协议覆盖 HTTP、HTTPS、SOCKS4、SOCKS4a、SOCKS5，代理密码由 Windows DPAPI 加密保存。
- Firefox 扩展为统一能力：在「设置 > 扩展」中生成带本机令牌的 MV3 临时加载目录，或复制手动扩展令牌，两种模式均可用。

### 安全修复

- 浏览器桥接要求每机随机 `X-LDT-Bridge-Token`，并校验 Host 与扩展 Origin；普通网页 Origin 与 DNS 重绑定 Host 被拒绝。
- 扩展探测改为随机 nonce 挑战，扩展先验证桌面端持有共享令牌的证明，再发送桥接令牌；自托管 CRX 更新地址带随机 secret。
- Chrome/Edge 的 CORS 只放行当前安装密钥派生出的确切扩展 ID；Firefox 仅接受合法 `moz-extension://<uuid>` 形式并同样要求桥接令牌。
- 本机扩展签名私钥 `extension-key.bin` 改为 Windows DPAPI 密文保存，旧版明文密钥可读并自动迁移，不会改变已安装扩展 ID。
- 浏览器捕获的 Cookie/Referer/User-Agent 与请求体规格经 Windows DPAPI 加密后落盘，暂停、继续、重启恢复均保留认证请求头。
- MCP 工具仅允许公网 http(s) 地址：初始 URL 与每次重定向都会校验，拒绝本机、RFC1918、CGNAT、链路本地、云元数据与 IPv4 映射地址。
- 修复探测完成改名时与取消/暂停之间的竞态窗口；探测失败不再留下永久“准备中”任务。
- 运行日志只记录脱敏后的协议、主机与端口（不含路径、查询串与用户信息），并在 5 MiB 处轮转保留一份历史。
- 安装器载荷与绿色版强制同源哈希；扩展 ZIP 改为精确白名单，公开包不含测试、说明、key 或本机令牌。
- 安装器解包校验拒绝绝对路径、盘符、UNC 与 `..` 路径穿越；Tauri capabilities 按主窗口/下载弹窗/历史窗口拆分最小权限。
- 默认卸载只删除程序文件、缓存、日志与浏览器扩展运行时，**保留**设置、下载历史与加速引擎数据；彻底删除仍需明确勾选。
- 清空历史会同时清除已完成任务状态与前端速度采样，不再遗留带签名 URL 的历史状态。
- Tauri 发行配置关闭 DevTools、启用显式 CSP、禁用未使用的 asset protocol；移除宽泛 `fs`/`opener` 权限，外部链接改走内置 HTTPS 白名单命令。
- 管理端密码改为至少 12 位且四类字符至少三类；重置密码先撤销全部既有会话；取消可被单个攻击者触发的全局登录锁；登录校验全局限流 2 个并发。
- 管理端上传发布改为事务提交：发行包、`version.json`、`SHA256值.txt` 先在内存准备并备份旧文件，任何一步失败都会回滚到替换前状态。
- 密钥扫描命中只输出文件、行号和规则名，不把命中原文写入 CI 日志。
- 移除许可不明的 `AiDianFengYaHei.ttf`；安装器随包补齐协议、NOTICE 与 GPL/AGPL/OFL 全文。

### 功能与体验

- 安装版、绿色版、Chromium/Firefox 扩展、官网和管理端统一为 `1.4.0`，由同步脚本检查 17 处版本目标。
- 主题默认为跟随系统，设置页改为与程序 UI 一致的下拉选择（跟随系统/浅色/深色）。
- 修复标题栏主题快捷按钮快速点击/双击时事件冒泡触发最大化的问题。
- 设置页新增 GitCode 仓库按钮，使用系统默认浏览器打开白名单仓库地址。
- 下载历史新增协议、代理线路、创建时间、排队等待、恢复次数，并支持全量模式下搜索与状态筛选。
- 代理策略或出口变化时清空域名连接学习缓存，避免旧出口的并发策略继续误用于新出口。
- BitTorrent 会话只在进入全量模式下载页时惰性初始化，不增加极简模式启动与常驻开销。
- 下载写入引擎：Windows 单文件直写改为全局单写泵（无缓冲直写 `NO_BUFFERING|WRITE_THROUGH`、1MB 对齐块、全局队列深度恒为 1），每个下载连接同一时刻只有 1 块在写入，磁盘慢时以自然背压平滑降速，不再在内核/页缓存中堆积，修复大文件下载中后段掉速与卡死；启动磁盘探测缩短为 16MB 单次探测，快盘约 10ms、慢盘约 1.2s 即开始下载。
- 界面流畅度与下拉：切页时不再重渲染未显示的页面，快速切换页面更跟手；下拉菜单会自动测量视口剩余空间，底部空间不足时向上展开，选项不再被窗口边缘裁切。
- 安装器扩展状态误报修复：以实际下载/解压/注册结果为准，不再显示与真实数据不符的“已安装”状态。

### 依赖安全基线

- 前端与安装器 npm/Bun 锁文件全部使用 `https://registry.npmjs.org`，关键包版本一致。
- `cross-spawn` 更新至 7.1.2，npm 官方审计 0 个已知漏洞。
- 主程序使用 `serde_json 1.0.157`、`zstd 0.14.5`、`ringbuf 0.5.3`、`librqbit 9.1.0`（rust-tls，无 `crypto-hash`）。
- 安装器使用 `zip 9.10.0`，不再包含 `zip 2.6.1`/`4.6.1` 的解析器、符号链接与 AES 认证公告。
- OSV 最终检查剩余项均为上游“未维护”提示：Windows 构建图不包含 `zbus`/`zvariant` 链；`chrono` 为 librqbit DHT 的上游传递依赖，未发现可利用 CVE。

## 三种下载方式

| | 安装版 | 绿色版 |
|---|---|---|
| 安装 | 自解压安装器，默认 `%LOCALAPPDATA%\Programs\Lunath Download Tool`，免管理员权限 | 单 exe，双击运行 |
| 快捷方式 | 自动创建桌面与开始菜单快捷方式 | 手动创建 |
| 卸载 | 使用安装目录内卸载器；默认保留设置与历史，可勾选彻底删除 | 删除 exe |
| 随附文档 | 安装目录 `文档/` 内包含协议、NOTICE 与三份许可全文 | 关于页可查看说明 |

绿色版已实测：`--silent` 启动后进程保持运行，并监听 `127.0.0.1:5212` 桥接端口。

## 浏览器扩展

- Chromium/Edge：桌面端首次启用时在本机生成 RSA 密钥、写入当前安装专属令牌并签名 CRX3。
- Firefox：使用 `manifest.firefox.json`（MV3 event page）；设置页可生成带本机令牌的临时加载目录。
- 手动安装公开 ZIP 时，在扩展设置页粘贴桌面端「复制手动扩展令牌」给出的本机令牌。
- 自动安装与手动安装都会拒绝空令牌；公开 ZIP 的 `runtime-config.js` 永远为空令牌模板。

## 数据与安全

| 内容 | 位置 |
|---|---|
| 设置 | `%APPDATA%\LunathDownloadTool\settings.json` |
| 下载历史 | `%LOCALAPPDATA%\LunathDownloadTool\download-history.json` |
| 加速引擎状态 | `%APPDATA%\LunathDownloadTool\accel-engine\` |
| 代理配置（密码 DPAPI 密文） | `%APPDATA%\LunathDownloadTool\proxy-config.json` |
| BT 会话持久化 | `%APPDATA%\LunathDownloadTool\bt-session\` |
| 扩展桥接 / MCP 随机令牌（DPAPI 密文） | `%APPDATA%\LunathDownloadTool\bridge-token.txt`、`mcp-token.txt` |
| 扩展签名私钥（DPAPI 密文） | `%APPDATA%\LunathDownloadTool\extension-key.bin` |
| 运行日志 | `%LOCALAPPDATA%\LunathDownloadTool\lunath-download-tool.log` |

桥接与 MCP 只监听回环地址。扩展接口受共享令牌保护；MCP 仅在全量模式启用，并要求独立 `Authorization: Bearer` 令牌。

## 从源码构建

环境：Rust 1.85+、Node 20+（或 Bun 1.4+）、Windows 10/11 与 WebView2。

```powershell
cd 发行源码
$env:npm_config_registry = "https://registry.npmjs.org/"
npm ci
npm test
npm run test:extension
npm run build

$env:CARGO_TARGET_DIR = "C:\cargo-target-ldt"
$env:CARGO_BUILD_JOBS = "2"
npm run release -- --no-icon
```

分步编译：

```powershell
cd 发行源码\src-tauri
cargo build --release --features custom-protocol --locked -j 2
```

`--features custom-protocol` 会内嵌 `dist/`，不可省略。Cargo 目标目录应使用纯 ASCII 路径；桌面 crate 只产出 `rlib`，避免无用的 `staticlib/cdylib` 占用数 GB 空间。

### 版本管理

版本号真值为 `发行源码/package.json`，运行：

```powershell
npm run version:set -- 1.4.0
npm run version:check
```

同步器覆盖：主程序/安装器 Tauri 配置与 Cargo 清单/锁、NSIS 定义、npm 锁、Chromium/Firefox 扩展清单、扩展 Rust 常量、管理端及官网 `version.json`。

### 代码签名

发行脚本支持从当前用户证书存储按指纹签名；不会读取 PFX/密码文件，也不会伪造自签名发布签名：

```powershell
$env:LDT_SIGN_CERT_THUMBPRINT = "<受信任代码签名证书 SHA-1 指纹>"
$env:LDT_REQUIRE_SIGN = "1"
npm run release
```

未提供证书时 `verify-release.mjs` 会明确报告 EXE 未签名。当前本地交付构建因环境未提供受信任代码签名证书，保持未签名状态。

## 验证

```powershell
cd 发行源码
npm run version:check
npm test
npm run test:extension
npm run build
node scripts/verify-release.mjs --out ..\发行版
```

`verify-release.mjs` 检查：四件产物存在、同名 SHA-256、安装载荷主程序/绿色版哈希、payload 哈希、扩展 ZIP 精确清单与空令牌、Tauri 安全配置、依赖基线、官网版本/哈希/副本以及签名状态。

已实测：下载引擎 203 项、主程序 39 项、前端 13 项自动化测试通过；安装器载荷完整性与路径穿越测试通过；设置页分页、极简/全量两套 UI、代理与 Firefox 统一入口均由实际构建的主程序截图核对；正式包绿色版与安装程序均通过干净目录启动冒烟。

## 项目结构

```text
发行源码/                 主程序、下载引擎、安装器、全量模式与构建脚本
扩展源码/浏览器扩展/      Chromium + Firefox MV3 扩展源码与测试
官网源码/                 静态官网与 releases/v1.4.0 副本
管理平台源码/             标准库 Python 发行管理端
文档/                     协议、许可与扩展材料
发行版/                   最终成品、同名 .sha256 与 SHA256值.txt
```

构建必需的重复资源仅保留主程序/安装器各自 Tauri 图标配置；公开扩展 ZIP 与桌面端内嵌清单由同一份源码重新生成，不保留重复成品。

## 许可与第三方

- 主许可：[文档/协议/LICENSE.md](文档/协议/LICENSE.md)
- 第三方清单：[文档/协议/NOTICE.md](文档/协议/NOTICE.md)
- 用户协议：[文档/协议/使用协议.md](文档/协议/使用协议.md)
- 第三方中源自 FluxDown 的文件继续按 AGPL-3.0-only 授权，文件头声明原样保留。

再分发时须保留许可全文、版权声明与对应源码，并遵守 GPL-3.0 第 6 条及 AGPL-3.0 的源码提供义务。
