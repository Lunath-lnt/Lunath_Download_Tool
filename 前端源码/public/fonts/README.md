# 随包字体与许可

本目录的 4 个字体文件随程序一起分发。下面的版权与许可信息**取自字体文件自身的 name 表**，
不是转述——你可以用任意字体工具打开对应文件核对。

| 文件 | 家族名 | 版权（name 表原文） | 许可 |
|---|---|---|---|
| `Sinter-Regular.otf` | Sinter Regular | © 2014-2021 Adobe (http://www.adobe.com/), with Reserved Font Name 'Source'. © 2020 The Inter Project Authors | **SIL Open Font License 1.1**（字体内嵌声明），全文见仓库根 `LICENSES/OFL-1.1.txt` |
| `MiSansVF.ttf` | MiSans VF | Copyright © 2020-2025 Beijing Xiaomi Mobile Software Co.,Ltd. All Rights Reserved. | 小米 MiSans 字体（小米官方免费商用字体），使用须遵守小米的字体知识产权声明；本仓库按原样随包分发，未做修改 |
| `Cubic.ttf` | 俐方體11號 (Cubic 11) | [Cubic 11] These fonts are free software. Unlimited permission is granted to use, copy, and distribute them, with or without modification, either commercially or noncommercially. | 字体内嵌声明为自由软件、允许任意用途（含商用）分发与修改 |
| `AiDianFengYaHei.ttf` | Aidian FengYaHei | Typeface © (ideavi.cn). 2024. All Rights Reserved | 字体未内嵌许可条款，来源 <https://www.ideavi.cn>；**再分发前请向权利人确认授权范围** |

## 说明

- 这 4 个字体只用于界面排版，未做任何字形修改。
- 采用 SIL OFL 1.1 的字体（Sinter）保留了原始版权声明与保留字体名；本仓库未使用保留字体名
  发布任何修改版本。
- 如果你的分发场景不能接受上表第 4 项（许可未随字体附带），把 `AiDianFengYaHei.ttf`
  从本目录删除并同步删除 `src/index.css` 中对应的 `@font-face` 即可，界面会自动回退到系统字体。
