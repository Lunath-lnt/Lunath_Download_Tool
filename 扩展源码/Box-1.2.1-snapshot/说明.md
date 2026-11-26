# 浏览器扩展 · Lunath Box 下载加速器（1.2.1）

把浏览器下载交给 Lunath Box 桌面端的多线程加速引擎处理；扩展源码开源，安装链路随客户端自动完成。

## 文件清单

| 文件 | 用途 |
| --- | --- |
| `manifest.json` | MV3 清单，内嵌 `key`（ID 稳定性见下） |
| `background.js` | 下载嗅探、接管与客户端桥接（service worker） |
| `popup.html` / `popup.js` | 工具条弹窗：启用开关、连接状态、最近一次下载、快捷链接 |
| `options.html` / `options.js` | 设置页：客户端桥接端口（可编辑 + 自动同步） |
| `LunathBox-Extension-1.2.1.crx` | CRX3 打包产物（与线上自托管包同哈希） |
| `安装扩展.cmd` / `一键安装浏览器扩展.bat` | 备用手动安装（解包 CRX 到 `%LOCALAPPDATA%\LunathBox\extension` 并打开浏览器扩展页） |

## 安装方式（根因修复）

扩展分发走企业策略 **ExtensionInstallForcelist**（客户端安装器与应用内安装自动写入）：

- 策略项：`ExtensionInstallForcelist` = `edmkffcbijnhfjanpnnpifdgfkfgbini;https://lunath.top/extension.xml`
- 自托管更新源：官网 `/extension.xml`（GUpdate 格式）+ CRX3 包，扩展更新与客户端云更新同源。
- 这样安装的扩展由浏览器强制安装且不可被误禁用，不再出现「无法安装 / 报不安全 / 无法接管下载 / 无法云更新」四个问题。
- 客户端侧实现在 `src-tauri/src/extension_policy.rs`（含策略写入与回读校验单测）。

## ID 稳定性

- 扩展 ID 固定为 `edmkffcbijnhfjanpnnpifdgfkfgbini`，由 `manifest.json` 内嵌的 `key`（公钥）决定。
- 重打包必须用与该 `key` 对应的同一私钥签名，否则 ID 变化、Forcelist 失效。私钥不入库、不随包分发。

## 权限（最小化）

| 权限 | 用途 |
| --- | --- |
| `downloads` | 感知浏览器下载事件并转交加速引擎 |
| `storage` | 保存端口配置与最近一次下载状态 |
| `host_permissions: http://127.0.0.1/*, http://localhost/*` | 仅与本机客户端桥接通信，不访问任何远程站点 |

## 客户端桥接

- 默认端口 5217，可在扩展设置页修改（1024–65535），客户端设置页可自定义并回显。
- 「自动同步」扫描 5212–5220 与 5217，探测到客户端桥接端口即回填保存；`/status` 等接口回显实际端口。

## 重新打包

```
# 以同一私钥签 CRX3（示例：chromium crx 工具）
# 产出 LunathBox-Extension-<version>.crx 后同步官网自托管包与 extension.xml
```

版本号与 `manifest.json` 的 `version` 一致；升版本时三处同步：manifest、CRX 文件名、官网 `extension.xml`。
