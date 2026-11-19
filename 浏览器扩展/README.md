# Lunath_Download_Expand

同一个扩展，同时服务：

- **Lunath Download Tool v1.1**（优先）
- **Lunath Box v13.0.1**

## 行为

1. 拦截浏览器下载，优先探测下载器桥接（`/version` 返回 `product: LunathDownloadTool`）；
   下载器不在时回退到 Box 的 5212。
2. 端口范围 5212–5232，发现后记住；桌面端换端口可自动跟随。
3. 桌面端「启用接管」通过 `/extension/config` 同步（Box 可后续实现，未实现则沿用本地开关）。
4. 桌面端离线/失败时回退浏览器原生下载。

## 设置

- `options.html`：总开关、桥接端口、最大分段数（兼容 Box 旧设置）。
- 图标单击直接开/关接管（无需展开弹窗）；弹窗显示连接状态与设置入口。

## 文件

| 文件 | 说明 |
|---|---|
| `manifest.json` | MV3 清单，版本 1.2.3 |
| `background.js` | 下载拦截、端口发现、配置同步 |
| `popup.html/js` | 工具栏弹窗 |
| `options.html/js` | 设置页（Box 原有） |
| `icons/` | 16/32/48/128 |

## 商店上传

用根目录的 `Lunath_Download_Expand.zip`（manifest 在 zip 根）。`install.ps1`、
`安装扩展.cmd` 是 Box 旧安装脚本，不放进商店包。
