# Lunath Download Tool

多线程动态分段下载工具 —— 独立 Windows 桌面程序（Rust + Tauri 2）。

把浏览器与手动粘贴的下载任务交给同一套分段引擎处理：探测 → 动态分段 → 并发拉取 → 落盘改名，
下载期间可用 NDM 式任务弹窗查看进度，程序可常驻系统托盘。

---

## 特色功能

| 功能 | 说明 |
|---|---|
| 动态分段 | 引擎按文件大小与服务器实际表现自适应分段数；自动档最多 32 条连接，手动档可锁到 64 |
| 站点学习 | 记住各域名最优并发连接数（正面 hint + 负面 cap），下次直接用；服务器行为变化后可一键重置 |
| 连接复用 | 长连接池保活（600s），大文件分段之间不重复握手 |
| 断点续传 | 任务可暂停 / 继续；应用重启后能扫描未完成任务并重建 |
| 单流回退 | 服务器不支持 Range 时自动降级为单连接下载，不报错 |
| 磁盘写入优化 | 分段预分配 + 按段剩余量动态调整写缓冲（512KB / 1MB / 4MB），大文件写入不占界面线程 |
| 代理支持 | 自动探测系统代理，含 WPAD 探测与失败重试 |
| 进制展示 | 任务弹窗（NDM 式，一任务一窗）／ 不展示 |
| 浏览器接管 | 扩展拦截下载交给桌面端引擎处理，桌面端不在时回退浏览器原生下载 |
| 一键装扩展 | 设置页一个按钮：释放扩展文件、打开浏览器扩展管理页、路径自动进剪贴板 |
| 下载历史 | 记录完成 / 取消 / 失败的任务，含大小、耗时、保存目录，可重新打开 |
| 下载位置 | 应用内统一配置，扩展交来的任务也落到同一目录 |
| 限速 | 全局限速器，作用于所有任务 |
| 退出方式 | 设置页三选一：关闭程序 / 最小化到托盘 / 每次询问（默认关闭程序） |
| 系统托盘 | 左键唤回主窗口；右键菜单：显示主窗口 / 设置 / 退出 |
| 明文报错 | 底层报错自动转成「是什么错 + 为什么 + 怎么办」，原始信息可展开查看 |
| 多语言 | 简体中文（默认）/ English 两档切换，不跟随系统语言 |
| 自绘标题栏 | 无系统边框窗口，标题栏可拖动，含主题切换 / 最小化 / 最大化 / 关闭 |
| 壁纸与主题 | 四张内置壁纸 + 可调模糊，浅色 / 深色 / 跟随系统三态主题 |

---

## 下载

| 渠道 | 地址 |
|---|---|
| 源码仓库 | <https://gitcode.com/Lunath/Lunath_Download_Tool> |
| 发行版（安装程序 / 绿色版） | <https://gitcode.com/Lunath/Lunath_Download_Tool/releases> |
| 问题反馈 | <https://gitcode.com/Lunath/Lunath_Download_Tool/issues> |

发行版里的两个文件：

| 文件 | 说明 |
|---|---|
| `Lunath Download Tool v1.0.0 安装程序.exe` | 标准 Windows 安装向导（NSIS）。内置《最终用户使用协议》页与「关于 / 开源许可」页；可勾选桌面快捷方式（默认勾选）与开始菜单快捷方式（默认不勾选）；安装在「应用和功能」里可卸载 |
| `Lunath Download Tool v1.0.0 绿色版.zip` | 解压即用，不写注册表，随包附带浏览器扩展与全部许可文件 |

安装版默认装到 `%LOCALAPPDATA%\Programs\Lunath Download Tool`（用户目录，全程免 UAC）。
本程序不需要管理员权限，也不需要任何账号。

### 校验

| 文件 | SHA256 |
|---|---|
| `Lunath Download Tool v1.0.0 安装程序.exe` | `ce767d89f4519cfbc33be64a868697f6d52d6915277daba280bcf429c6524c90` |
| `Lunath Download Tool v1.0.0 绿色版/Lunath Download Tool.exe` | `2e1671555065875b64e1df5caf17a7fee34ac56c3540ad5eaac37ef34190b4e9` |

校验方法（Windows 自带）：

```powershell
certutil -hashfile "Lunath Download Tool v1.0.0 安装程序.exe" SHA256
```

### 从源码构建

见下方「构建」章节；一条命令出成品：`bun run release`。

---

## 快速开始

### 选择版本

| 版本 | 文件 | 特点 |
|---|---|---|
| 安装版 | `Lunath Download Tool v1.0.0 安装程序.exe` | 标准 Windows 安装向导（NSIS），含《最终用户使用协议》页与开源许可「关于」页，可勾选桌面 / 开始菜单快捷方式，在「应用和功能」里可卸载 |
| 绿色版 | `Lunath Download Tool v1.0.0 绿色版/`（或同名 .zip） | 解压即用，不写注册表，随包附带浏览器扩展与全部许可文件 |

安装版默认装到 `%LOCALAPPDATA%\Programs\Lunath Download Tool`（用户目录，全程免 UAC）。
安装程序本身即完整安装包，不需要在它旁边另放文件。

### 直接使用

1. 运行 `Lunath Download Tool.exe`
2. 在主窗口顶部的输入框粘贴下载链接，回车开始
3. 右侧「下载线程数」可选「自动」或锁定并发段数
4. 「设置 → 退出时」决定点关闭按钮后的行为：关闭程序 / 最小化到托盘 / 每次询问

### 浏览器接管（可选）

方式一（推荐）：打开程序 **设置 → 浏览器扩展 → 一键安装浏览器扩展**。
程序会把扩展文件释放到 `%APPDATA%\LunathDownloadTool\browser-extension`，
自动复制该路径并打开浏览器的扩展管理页，你只需：

1. 打开 `chrome://extensions`（Edge 为 `edge://extensions`）
2. 右上角开启「开发者模式」
3. 点「加载已解压的扩展程序」，粘贴刚复制的路径

方式二：手动在 `浏览器扩展/` 目录上重复上面第 1~3 步。

> 浏览器不允许外部程序静默安装扩展（除企业策略下发或商店签名包），
> 因此这一步需要你在浏览器里点一次「加载已解压的扩展程序」。

扩展接管失败时（桌面端没开）会自动回退浏览器原生下载，不会卡住下载。

---

## 构建

### 环境

- Rust 1.85+（`cargo`）
- Node.js 20+ / Bun（前端构建，本仓库开发时用 Bun）
- **NSIS 3.x**（打安装包；默认找 `C:\Program Files (x86)\NSIS\makensis.exe`，
  可用环境变量 `NSIS_MAKENSIS` 指定）
- Windows 10/11 + WebView2 运行时

### 一条命令出成品

```bash
cd 前端源码
bun install
bun run release            # 图标 → 前端 → 主程序 → NSIS 安装包 → 绿色版 + zip
bun run release -- --no-icon   # 跳过图标重绘
```

产物在 `发布版/`。

### 分步构建

```bash
cd 前端源码
bun run icon:build          # 重绘全部图标（同一母版）
bun run icon:check          # 图标覆盖自检：每个图标位是否存在、ICO 是否十档齐全
bun run build               # tsc + vite build → dist/

cd src-tauri
cargo build --release --features custom-protocol -j 8
```

⚠️ `--features custom-protocol` 不能省：Tauri v2 靠它决定前端资源是内嵌还是走开发服务器，
少了它 release 版会去找 `127.0.0.1:3000` 而白屏。

### 版本号

版本号只在 `前端源码/package.json` 里写一次，其余文件由脚本同步：

```bash
cd 前端源码
bun run version:set 1.0.1   # 写入并同步到 tauri.conf.json / Cargo.toml / Cargo.lock
bun run version:check       # 只校验，不一致就 exit 1
```

---

## 项目结构

```
Lunath_Download_Tool_v1.0/
├── 前端源码/
│   ├── src/                          前端界面（React + Chakra UI）
│   │   ├── pages/                    DownloadPage / SettingsPage / AboutPage / DlPopupPage
│   │   ├── lib/                      共享工具（错误明文转换、格式化、历史、线程配置）
│   │   ├── components/ui/            外壳、标题栏、壁纸层、卡片、退出询问对话框
│   │   └── locales/                  文案（界面只用 zh / en）
│   ├── src-tauri/                    Rust 后端
│   │   ├── src/
│   │   │   ├── download_accelerator.rs  下载任务宿主驱动层
│   │   │   ├── dl_popup.rs              任务弹窗
│   │   │   ├── bridge_server.rs         浏览器扩展桥接服务
│   │   │   ├── tray.rs                  系统托盘（最小化到托盘）
│   │   │   ├── extension_install.rs     一键安装浏览器扩展
│   │   │   ├── settings.rs              settings.json 读写 + 开机自启 + 退出行为
│   │   │   ├── main_window.rs           窗口位置/尺寸持久化 + 退出行为分发
│   │   │   ├── url_norm.rs              下载链接规范化
│   │   │   └── locale.rs                系统语言读取
│   │   └── nx-dl-engine/                下载引擎 crate（分段调度核心）
│   ├── installer-nsis/               安装程序脚本（installer.nsi + installer.ico）
│   └── scripts/                      构建、图标、版本同步、密钥扫描脚本
├── 浏览器扩展/                        MV3 扩展（只有一个总开关）
├── 文档/                             说明、使用协议与更新日志
├── LICENSE / LICENSES/ / NOTICE      开源协议全文与第三方组件清单
└── 版权与开源许可说明.md
```

---

## 数据存放位置

| 内容 | 路径 |
|---|---|
| 设置（settings.json） | `%APPDATA%\LunathDownloadTool\settings.json` |
| 下载历史 | `%LOCALAPPDATA%\LunathDownloadTool\download-history.json` |
| 引擎状态（站点学习缓存） | `%APPDATA%\LunathDownloadTool\accel-engine\` |
| 运行日志 | `%LOCALAPPDATA%\LunathDownloadTool\logs\` |
| 一键安装释放的扩展副本 | `%APPDATA%\LunathDownloadTool\browser-extension\` |

卸载时程序会询问是否一并删除这些数据，选「否」则保留（重装后设置仍在）。

---

## 桥接服务

浏览器扩展通过 `127.0.0.1:5212` 与桌面端通信（仅回环，外部网络不可达）。

| 路由 | 方法 | 用途 |
|---|---|---|
| `/download` | POST | 提交下载任务 |
| `/status` | GET | 桥接是否在线 + 实际端口 |
| `/version` | GET | 版本号 |
| `/extension/ping` | GET | 扩展心跳，报告自报端口 |

端口可在 `settings.json` 里改（重启生效）。

---

## 许可

本项目由 Lunath 个人开发与维护，以 **GPL-3.0-only** 发布，详见：

- [LICENSE](LICENSE)、[LICENSES/GPL-3.0.txt](LICENSES/GPL-3.0.txt) —— GNU GPL v3.0 全文（与 gnu.org 官方文本逐字一致）
- [NOTICE](NOTICE) —— 第三方组件逐项清单
- [版权与开源许可说明.md](版权与开源许可说明.md) —— 版权与许可总说明
- [文档/使用协议.md](文档/使用协议.md) —— 最终用户使用协议

下载引擎中的部分文件源自第三方开源项目 FluxDown（AGPL-3.0-only），
这些文件在源码头部保留原始许可声明并按其条款继续授权，AGPL-3.0 全文见
[LICENSES/AGPL-3.0.txt](LICENSES/AGPL-3.0.txt)。
