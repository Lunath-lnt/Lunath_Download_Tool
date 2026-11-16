# 发布版说明

本目录**不入库**（`.gitignore` 已排除 `*.exe` / `*.zip`），成品通过 GitCode 的
**发行版（Releases）** 页面分发：

<https://gitcode.com/Lunath/Lunath_Download_Tool/releases>

每个版本两个文件：

| 文件 | 说明 |
|---|---|
| `Lunath Download Tool v<版本> 安装程序.exe` | NSIS 标准安装向导，含《最终用户使用协议》与「关于 / 开源许可」页 |
| `Lunath Download Tool v<版本> 绿色版.zip` | 解压即用，含主程序、浏览器扩展与全部许可文件 |

构建方法见仓库根 `文档/README.md`；一条命令出成品：

```bash
cd 前端源码
bun install
bun run release
```

生成的安装包与绿色版会出现在本目录，同时打印 SHA256。
