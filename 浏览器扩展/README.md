# Lunath-Extension

同一个扩展，同时服务：

- **Lunath Download Tool v1.3**（优先）
- **Lunath Box**

## 行为

1. 单击工具栏图标打开面板：面板里一个「启用接管」开关 + 连接状态；关闭接管时徽标显示红色 OFF，悬停标题同步变为「下载接管：已关闭」。
2. 拦截浏览器下载，优先探测下载器桥接（`/version` 返回 `product: LunathDownloadTool`）；
   下载器不在时回退到 Box 的 5212。
3. 端口范围 5212–5232，发现后记住；桌面端换端口可自动跟随。
4. 桌面端「启用接管」通过 `/extension/config` 同步（Box 可后续实现，未实现则沿用本地开关）。
5. 桌面端离线/失败时回退浏览器原生下载。

## 设置

- `popup.html`：接管开关与连接状态（点图标即打开）。
- `options.html`：总开关、桥接端口、最大分段数（兼容 Box 旧设置）。

## 文件

| 文件 | 说明 |
|---|---|
| `manifest.json` | MV3 清单，名称 Lunath-Extension，版本 1.2.4 |
| `background.js` | 下载拦截、端口发现、配置同步 |
| `popup.html/js` | 工具栏面板（开关 + 连接状态） |
| `options.html/js` | 设置页（Box 原有） |
| `icons/` | 16/32/48/128 |

## 商店上传

用根目录打出的 `Lunath-Extension-1.2.4.zip`（manifest 在 zip 根）。上架物料见
`商店素材/`；`install.ps1`、`安装扩展.cmd` 是 Box 旧安装脚本，不放进商店包。
