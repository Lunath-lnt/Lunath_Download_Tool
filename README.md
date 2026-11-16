# Lunath Download Tool

**多线程动态分段下载工具** —— 独立的 Windows 桌面程序（Rust + Tauri 2）。

把浏览器与手动粘贴的下载任务交给同一套分段引擎处理：探测 → 动态分段 → 并发拉取 → 落盘改名。
下载期间可用 NDM 式任务弹窗查看进度，程序可常驻系统托盘。

Windows 10 / 11 · 免管理员权限 · 不需要账号 · 以 **GPL-3.0-only** 开源

---

## 下载

| 版本 | 文件 | 大小 | SHA256 |
|---|---|---|---|
| 安装版 | [Lunath Download Tool v1.0.0 安装程序.exe](https://gitcode.com/Lunath/Lunath_Download_Tool/releases/download/v1.0.0/Lunath%20Download%20Tool%20v1.0.0%20%E5%AE%89%E8%A3%85%E7%A8%8B%E5%BA%8F.exe) | 25.39 MB | `ce767d89f4519cfbc33be64a868697f6d52d6915277daba280bcf429c6524c90` |
| 绿色版 | [Lunath Download Tool v1.0.0 绿色版.zip](https://gitcode.com/Lunath/Lunath_Download_Tool/releases/download/v1.0.0/Lunath%20Download%20Tool%20v1.0.0%20%E7%BB%BF%E8%89%B2%E7%89%88.zip) | 27.14 MB | `9198312e66c12e6bcf1b4488323ef600916eb2ca7c650ec99f3d66199440b666` |

全部发行版：<https://gitcode.com/Lunath/Lunath_Download_Tool/releases>

校验（Windows 自带工具）：

```powershell
certutil -hashfile "Lunath Download Tool v1.0.0 安装程序.exe" SHA256
```

| | 安装版 | 绿色版 |
|---|---|---|
| 安装方式 | 标准 Windows 安装向导（NSIS） | 解压即用，不写注册表 |
| 使用协议页 | 有（不同意无法继续） | 随包 `使用协议.txt` |
| 快捷方式 | 可勾选桌面（默认勾选）/ 开始菜单（默认不勾选） | 手动创建 |
| 卸载 | 「应用和功能」里可卸载 | 删目录即可 |
| 附带 | 浏览器扩展、全部许可文件 | 浏览器扩展、全部许可文件 |

安装版默认装到 `%LOCALAPPDATA%\Programs\Lunath Download Tool`，**全程免 UAC**。

---

## 特色功能

| 功能 | 说明 |
|---|---|
| 动态分段 | 引擎按文件大小与服务器实际表现自适应分段数；自动档最多 32 条连接，手动档可锁到 64 |
| 磁盘写入优化 | 分段预分配 + 后台合并刷盘；实测 932 MB 文件 154.9 MB/s、7.0 秒完成，写相位占比 1%~3% |
| 站点学习 | 记住各域名最优并发连接数（正面 hint + 负面 cap），下次直接用；可在设置页一键重置 |
| 连接复用 | 长连接池保活（600s），大文件分段之间不重复握手 |
| 断点续传 | 任务可暂停 / 继续；暂停即刻生效，应用重启后能扫描未完成任务并重建 |
| 单流回退 | 服务器不支持 Range 时自动降级为单连接下载，不报错 |
| 代理支持 | 自动探测系统代理，含 WPAD 探测与失败重试 |
| 进度展示 | 任务弹窗（NDM 式，一任务一窗）／ 不展示 |
| 浏览器接管 | 扩展拦截下载交给桌面端引擎处理，桌面端不在时回退浏览器原生下载 |
| 一键装扩展 | 设置页一个按钮：释放扩展文件、打开浏览器扩展管理页、路径自动进剪贴板，并显示扩展是否已连上 |
| 下载历史 | 记录完成 / 取消 / 失败的任务，可展开查看平均 / 峰值 / 最低速度、大小、耗时、保存目录与来源链接 |
| 下载位置 | 应用内统一配置，扩展交来的任务也落到同一目录 |
| 限速 | 全局限速器（不限速 ~ 10 MB/s 多档），作用于所有任务 |
| 退出方式 | 关闭程序 / 最小化到托盘 / 每次询问（默认关闭程序） |
| 系统托盘 | 左键唤回主窗口；右键菜单：显示主窗口 / 设置 / 退出 |
| 明文报错 | 底层报错自动转成「是什么错 + 为什么 + 怎么办」，原始信息可展开查看 |
| 多语言 | 简体中文（默认）/ English |
| 自绘标题栏 | 无系统边框窗口，标题栏可拖动，含主题切换 / 最小化 / 最大化 / 关闭 |
| 壁纸与主题 | 四张内置壁纸 + 可调模糊，浅色 / 深色 / 跟随系统三态主题 |

---

## 快速开始

1. 运行 `Lunath Download Tool.exe`
2. 在主窗口顶部的输入框粘贴下载链接，回车开始
3. 右侧「下载线程数」可选「自动」或锁定并发段数
4. 「设置 → 退出与托盘」决定点关闭按钮后的行为
5. 「设置 → 全局限速」可随时限制总带宽

---

## 浏览器接管（可选）

**方式一（推荐）**：程序内 **设置 → 浏览器扩展 → 一键安装浏览器扩展**。
程序会把扩展释放到 `%APPDATA%\LunathDownloadTool\browser-extension`、把路径复制到剪贴板，
并打开已安装的 Chrome / Edge 的扩展管理页。你只需：

1. 打开 `chrome://extensions`（Edge 为 `edge://extensions`）
2. 右上角开启「开发者模式」
3. 点「加载已解压的扩展程序」，粘贴刚复制的路径

**方式二（手动）**：直接对仓库里的 `浏览器扩展/` 目录重复上面第 1~3 步。

> 浏览器不允许外部程序静默安装扩展（除企业策略下发或商店签名包），
> 所以这一步必须由你在浏览器里点一次「加载已解压的扩展程序」。

装好后，设置页的「扩展状态」会显示 **扩展连接：正常**；扩展弹窗只有一个「启用接管」总开关和一行连接状态。
桌面端没开时，扩展会自动回退浏览器原生下载，不会卡住下载。

---

## 数据存放位置

| 内容 | 路径 |
|---|---|
| 设置（settings.json） | `%APPDATA%\LunathDownloadTool\settings.json` |
| 下载历史 | `%LOCALAPPDATA%\LunathDownloadTool\download-history.json` |
| 引擎状态（站点学习缓存） | `%APPDATA%\LunathDownloadTool\accel-engine\` |
| 运行日志 | `%LOCALAPPDATA%\LunathDownloadTool\logs\` |
| 一键安装释放的扩展副本 | `%APPDATA%\LunathDownloadTool\browser-extension\` |

卸载时程序会询问是否一并删除这些数据；选「否」则保留（重装后设置仍在）。

---

## 桥接服务

浏览器扩展通过 `127.0.0.1:5212` 与桌面端通信。**只监听回环地址**，外部网络不可达，
程序不会连接任何自有服务器。

| 路由 | 方法 | 用途 |
|---|---|---|
| `/download` | POST | 提交下载任务 |
| `/status` | GET | 桥接是否在线 + 实际端口 |
| `/version` | GET | 版本号 |
| `/extension/ping` | GET | 扩展心跳（设置页据此显示"扩展连接"） |

保存目录**不接受扩展指定**，统一走应用内「下载位置」设置 —— 否则任何本地网页都能借扩展之手把文件写到任意路径。

---

## 从源码构建

环境：Rust 1.85+、Bun（或 Node 20+）、**NSIS 3.x**（打安装包，默认找
`C:\Program Files (x86)\NSIS\makensis.exe`，可用 `NSIS_MAKENSIS` 指定）、Windows 10/11 + WebView2。

一条命令出成品：

```bash
cd 前端源码
bun install
bun run release              # 图标 → 前端 → 主程序 → NSIS 安装包 → 绿色版 + zip
bun run release -- --no-icon # 只改过代码时跳过图标重绘
```

分步构建：

```bash
cd 前端源码
bun run icon:build   # 重绘全部图标（同一母版）
bun run icon:check   # 图标覆盖自检：每个图标位是否存在、ICO 是否十档齐全
bun run build        # tsc + vite build → dist/
cd src-tauri
cargo build --release --features custom-protocol -j 8
```

> `--features custom-protocol` 不能省：少了它 release 版会去找开发服务器而白屏。

版本号只在 `前端源码/package.json` 里写一次，其余文件由脚本同步：
`bun run version:set 1.0.1` / `bun run version:check`。

---

## 项目结构

```
├── 前端源码/
│   ├── src/                          前端（React 19 + Chakra UI 2 + i18next）
│   │   ├── pages/                    DownloadPage / SettingsPage / AboutPage / DlPopupPage
│   │   ├── lib/                      错误明文转换、速度统计、格式化、历史、线程配置
│   │   ├── components/ui/            外壳、标题栏、壁纸层、卡片、退出询问对话框
│   │   └── locales/                  文案（界面只用 zh / en）
│   ├── src-tauri/                    Rust 后端（Tauri 2）
│   │   ├── src/                      任务宿主、任务弹窗、桥接服务、托盘、一键装扩展、设置
│   │   └── nx-dl-engine/             下载引擎 crate（分段调度核心，独立）
│   ├── installer-nsis/               安装程序脚本（installer.nsi + installer.ico）
│   └── scripts/                      构建 / 图标 / 版本同步 / 密钥扫描
├── 浏览器扩展/                        MV3 扩展（只有一个总开关）
├── 文档/                             使用协议、更新日志、开发架构说明、交接文档
├── LICENSES/                         GPL-3.0 / AGPL-3.0 / OFL-1.1 全文
├── LICENSE · NOTICE · 版权与开源许可说明.md
└── 发布版/                           构建产物输出目录（不入库）
```

---

## 常见问题

**下载速度上不去？** 先看任务卡上的「峰值 / 最低」：如果最低远低于峰值，多半是链路抖动或目标服务器限速；
设置页的「全局限速」若不是「不限速」也会压住速度。引擎会自动探测服务器能承受的并发数。

**扩展显示「未连接」？** 确认桌面端在运行（托盘图标在）。设置页「扩展状态」会分别显示
本机桥接是否在跑、扩展是否上报过心跳、扩展文件是否已释放，卡在哪一步一目了然。

**关掉窗口程序还在？** 那是「退出时」设成了「最小化到托盘」。托盘图标左键唤回，右键可退出；
也可以把该项改回「关闭程序」。

**卸载后设置还在？** 卸载时会询问是否一并删除设置与历史，选「否」就会保留。

**杀软报毒？** 安装包未做代码签名，属于常见误报。可自行从源码构建比对，或核对上方 SHA256。

---

## 许可与第三方

- 主许可：**GNU General Public License v3.0**（SPDX：`GPL-3.0-only`）
- 许可全文：[LICENSE](LICENSE)、[LICENSES/GPL-3.0.txt](LICENSES/GPL-3.0.txt)
- 第三方组件逐项清单：[NOTICE](NOTICE)（含下载引擎中源自 FluxDown 的 AGPL-3.0 文件与随包字体）
- 版权与许可总说明：[版权与开源许可说明.md](版权与开源许可说明.md)
- 最终用户使用协议：[文档/使用协议.md](文档/使用协议.md)

再分发本程序或其修改版本时，请保留上述文件与源码中的版权、许可声明，
并按 GPL-3.0 第 6 条提供完整对应源代码。

---

## 反馈

问题与建议请提到 [Issues](https://gitcode.com/Lunath/Lunath_Download_Tool/issues)。
欢迎 Fork；提交改动前建议先跑一遍 `bun run icon:check`、
`前端源码/scripts/scan-secrets.ps1`（密钥门禁）与 `cargo test -p nx-dl-engine`。
