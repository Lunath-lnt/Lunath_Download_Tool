# Lunath Download Tool

多线程动态分段下载工具 —— 独立 Windows 桌面程序。

把浏览器与手动粘贴的下载任务交给同一套分段引擎处理：探测 → 动态分段 → 并发拉取 → 落盘改名，
下载期间可用 NDM 式任务弹窗或鼠标穿透悬浮窗查看进度。

---

## 特色功能

| 功能 | 说明 |
|---|---|
| 动态分段 | 引擎按文件大小与服务器实际表现自适应分段数，不是固定线程数硬拉 |
| 站点学习 | 记住各域名最优并发连接数（正面 hint + 负面 cap），下次直���用；服务器行为变化后可一键重置 |
| 连接复用 | 长连接池保活（600s），大文件分段之间不重复握手 |
| 断点续传 | 任务可暂停 / 继续；应用重启后能扫描未完成任务并重建 |
| 单流回退 | 服务器不支持 Range 时自动降级为单连接下载，不报错 |
| 代理支持 | 自动探测系统代理，含 WPAD 探测与失败重试 |
| 进度展示三态 | 任务弹窗（NDM 式）／ 悬浮窗（鼠标穿透）／ 不展示 |
| 浏览器接管 | 浏览器扩展拦截下载交给桌面端引擎处理，桌面端不在时回退浏览器原生下载 |
| 下载历史 | 记录完成 / 取消 / 失败的任务，含大小、耗时、保存目录，可重新打开 |
| 下载位置 | 应用内统一配置，扩展交来的任务也落到同一目录 |
| 限速 | 全局限速器，作用于所有任务 |
| 多语言 | 简体中文（默认）/ English 两档切换，不跟随系统语言 |
| 自绘标题栏 | 无系统边框窗口，标题栏可拖动，含主题切换 / 最小化 / 最大化 / 关闭 |
| 壁纸与主题 | 四张内置壁纸 + 可调模糊，浅色 / 深色 / 跟随系统三态主题 |

---

## 快速开始

### 选择版本

发布目录里有两种形态，按需取用：

| 版本 | 文件 | 特点 |
|---|---|---|
| 安装版 | `Lunath Download Tool 安装程序.exe` | 双击安装，可自选目录，自动建桌面与开始菜单快捷方式，在「应用和功能」里可卸载 |
| 绿色版 | `Lunath Download Tool 绿色版/` | 解压即用，不写注册表，随包附带浏览器扩展 |

安装版默认装到 `%LOCALAPPDATA%\Programs\Lunath Download Tool`（用户目录，免 UAC）。
主程序 `Lunath Download Tool.exe` 与安装程序放在同一目录即可完成安装。

### 直接使用

1. 运行 `Lunath Download Tool.exe`
2. 在主窗口顶部的输入框粘贴下载链接，回车开始
3. 右侧「下载线程数」可选「自动」或锁定并发段数

### 浏览器接管（可选）

1. 打开 `浏览器扩展/` 目录
2. Chrome / Edge 打开 `chrome://extensions`，右上角开启「开发者模式」
3. 点「加载已解压的扩展程序」，选择该目录
4. 扩展弹窗里点「刷新」，状态显示「已连接桌面端」即可

扩展接管失败时（桌面端没开）会自动回退浏览器原生下载，不会卡住下载。

---

## 构建

### 环境

- Rust 1.85+（`cargo`）
- Node.js 20+ / Bun（前端构建）
- Windows 10/11 + WebView2 运行时

### 前端

```bash
cd 前端源码
npm install          # 或 bun install
npm run build        # 产物在 dist/
```

### 桌面程序

```bash
cd 前端源码
npm run tauri:build  # 或 bun run tauri:build
```

产物在 `前端源码/src-tauri/target/release/`。

### 版本号

版本号只在 `前端源码/package.json` 里写一次，其余文件由脚本同步：

```bash
cd 前端源码
npm run version:set 1.0.1     # 写入并同步到 tauri.conf.json / Cargo.toml / Cargo.lock
npm run version:check         # 只校验，不一致就 exit 1
```

---

## 项目结构

```
Lunath_Download_Tool_v1.0/
├── 前端源码/
│   ├── src/                      前端界面（React + Chakra UI）
│   │   ├── pages/
│   │   │   ├── DownloadAcceleratorPage.tsx   主窗口
│   │   │   ├── DlPopupPage.tsx               任务弹窗
│   │   │   └── AccelFloatPage.tsx            悬浮窗
│   │   ├── lib/                  共享工具（格式化、历史、线程配置）
│   │   ├── components/special/   卡片与下拉组件
│   │   ├── contexts/             主题色 / 主题模式
│   │   └── locales/              六语文案
│   └── src-tauri/                Rust 后端
│       ├── src/
│       │   ├── download_accelerator.rs  下载任务宿主驱动层
│       │   ├── dl_popup.rs               任务弹窗 / 悬浮窗
│       │   ├── bridge_server.rs          浏览器扩展桥接服务
│       │   ├── settings.rs               settings.json 读写
│       │   ├── main_window.rs            主窗口位置/尺寸持久化
│       │   ├── url_norm.rs               下载链接规范化
│       │   └── locale.rs                 系统语言读取
│       └── nx-dl-engine/          下载引擎 crate（分段调度核心）
├── 浏览器扩展/                     MV3 扩展源码
└── 文档/                           说明与更新日志
```

---

## 数据存放位置

| 内容 | 路径 |
|---|---|
| 设置（settings.json） | `%APPDATA%\LunathDownloadTool\settings.json` |
| 下载历史 | `%LOCALAPPDATA%\LunathDownloadTool\download-history.json` |
| 引擎状态（站点学习缓存） | `%APPDATA%\LunathDownloadTool\accel-engine\` |
| 运行日志 | `%LOCALAPPDATA%\LunathDownloadTool\logs\` |

---

## 桥接服务

浏览器扩展通过 `127.0.0.1:5212` 与桌面端通信（仅回环，外部网络不可达）。

| 路由 | 方法 | 用途 |
|---|---|---|
| `/download` | POST | 提交下载任务 |
| `/status` | GET | 桥接是否在线 + 实际端口 |
| `/version` | GET | 版本号 |
| `/extension/ping` | GET | 扩展心跳，报告自报端口 |

端口可在设置里改（写 settings.json，重启生效），扩展的「自动同步端口」按钮能探测并回填。

---

## 许可

本项目由 Lunath 个人开发与维护，以 **GPL-3.0** 发布。详见仓库根目录 `LICENSE`
与 `版权与开源许可说明.md`。

下载引擎中的部分文件源自第三方开源项目 FluxDown（AGPL-3.0），这些文件在源码头部保留
原始许可声明并按其条款继续授权，完整清单见 `版权与开源许可说明.md`。
