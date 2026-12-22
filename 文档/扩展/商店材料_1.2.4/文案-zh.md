# Lunath-Extension · 商店文案（简体中文）

## 名称（取自 manifest.name，上传后如需更改须重打 ZIP）
Lunath-Extension

## 短描述（取自 manifest.description，改动需重打 ZIP）
把浏览器下载交给 Lunath Download Tool 桌面端的多线程加速引擎处理。

## 完整描述（商店 Description 字段，250–10000 字符）
Lunath-Extension 是 Lunath Download Tool 桌面端的浏览器伴侣扩展。安装后，浏览器里的下载任务会自动交给桌面端的多线程加速引擎接管：分段并发、断点续传、统一任务管理，下载完成直接进入 Lunath Download Tool。

主要功能
· 自动接管下载：在浏览器中点击下载链接，任务自动转入 Lunath Download Tool 桌面端执行
· 多线程加速：由桌面端引擎按网络情况自动分段并发，也可在设置里固定分段数
· 一键开关：点击工具栏图标直接启用或停用接管，不再展开弹窗；停用后图标显示红色 OFF，浏览器恢复原生下载
· 状态清晰：扩展启动时自动自检桌面端，连接状态自动刷新；桌面端设置页每 5 秒更新安装与连接状态

使用前提
· 需要安装 Lunath Download Tool 桌面端（1.4.0 或更高版本）
· 扩展与桌面端仅通过带本机随机令牌认证的 127.0.0.1 桥接通信，不经过任何外部服务器
· 自动安装会写入本机令牌；手动 ZIP 安装可在扩展设置页粘贴桌面端复制的令牌
· 支持 Edge、Chrome 与 Firefox（Firefox 通过临时载入或 Mozilla 签名包安装）

隐私
· 不向开发者上传数据；接管下载时会读取目标 URL 的 Cookie/Referer/UA 并仅发送给本机桌面端，详见隐私政策

支持
· 官网：https://lunath.top

## 搜索词（Search terms，最多 7 个词组 / 21 个单词）
下载 加速器 多线程下载 下载管理 下载工具 Lunath Download Tool

## 分类建议
Productivity（生产力）；以 Partner Center / Chrome 开发者后台实际可选分类为准。

## 页面填写对照
- Extension name / 名称：Lunath-Extension
- Short description / 短描述：见上（来自 manifest）
- Description / 描述：见"完整描述"
- Extension logo / 图标：store-icon-300.png
- Screenshots / 截图：截图/edge-1280x800-1.png、截图/edge-640x480-1.png（Edge）；截图/chromium-640x400-1.png（Chrome 640×400）。展示真实扩展状态页，以及单击图标开关、红色 OFF、默认开启自检。
- Support / 支持链接：https://lunath.top
