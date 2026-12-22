"use client";

import { Box, Text, VStack, useColorModeValue } from "@chakra-ui/react";
import { useEffect, useState } from "react";
import { getVersion } from "@tauri-apps/api/app";
import {
  Activity,
  Cable,
  Cpu,
  Gauge,
  GitBranch,
  Globe2,
  History,
  Layers,
  ListOrdered,
  Magnet,
  MonitorDown,
  PanelTop,
  ShieldCheck,
  Zap,
} from "lucide-react";
import { Panel } from "@/components/ui/panel";

const FEATURES = [
  {
    name: "动态分段",
    desc: "按文件大小与站点实际表现自适应分段，不靠固定线程硬拉。",
    tag: "RANGE ENGINE",
    icon: Layers,
  },
  {
    name: "站点学习",
    desc: "记住域名的最优并发策略；站点行为变化后可随时重置。",
    tag: "ADAPTIVE",
    icon: Cpu,
  },
  {
    name: "连接复用",
    desc: "长连接池持续保活，跨分段与文件减少重复握手。",
    tag: "POOL 600S",
    icon: Cable,
  },
  {
    name: "断点续传",
    desc: "暂停、继续与重启恢复保留完整请求规格和 Range 状态。",
    tag: "RESUME",
    icon: History,
  },
  {
    name: "单流回退",
    desc: "服务器不支持 Range 时自动降级，不把一次正常下载报成失败。",
    tag: "FALLBACK",
    icon: Activity,
  },
  {
    name: "代理矩阵",
    desc: "全局线路、地址规则与强制直连，支持 HTTP、HTTPS 和 SOCKS。",
    tag: "5 PROTOCOLS",
    icon: Globe2,
  },
  {
    name: "队列与排序",
    desc: "默认同时下载 5 个，可调 1–30 个，并支持多种等待队列策略。",
    tag: "1–30 SLOTS",
    icon: ListOrdered,
  },
  {
    name: "MCP 与磁链",
    desc: "全量模式启用本机 MCP 工具端点、magnet 解析与 BT 任务管理。",
    tag: "FULL STACK",
    icon: Magnet,
  },
  {
    name: "Firefox 扩展",
    desc: "Chromium 自动托管之外，可生成带本机令牌的 Firefox 扩展目录。",
    tag: "CROSS BROWSER",
    icon: MonitorDown,
  },
  {
    name: "任务弹窗",
    desc: "每个下载任务拥有独立实时窗口，主窗口保持清晰不被占用。",
    tag: "POPUP",
    icon: PanelTop,
  },
  {
    name: "全局限速",
    desc: "Token bucket 为全部并发任务统一限速，运行中可即时调整。",
    tag: "TOKEN BUCKET",
    icon: Gauge,
  },
  {
    name: "剪贴板识别",
    desc: "复制下载链接后自动识别，并提供一键填入当前输入区的入口。",
    tag: "CLIPBOARD",
    icon: Zap,
  },
  {
    name: "浏览器接管",
    desc: "扩展把浏览器下载交给桌面引擎；桌面端离线时回退原生下载。",
    tag: "LOCAL BRIDGE",
    icon: GitBranch,
  },
  {
    name: "安全历史",
    desc: "记录大小、耗时、协议、线路、排队与恢复次数，清空时同步清干净。",
    tag: "AUDIT",
    icon: ShieldCheck,
  },
];

export default function AboutPage() {
  const textColor = useColorModeValue("gray.800", "#f2f8f5");
  const subTextColor = useColorModeValue("gray.600", "#9aa8a2");
  const [version, setVersion] = useState("");

  useEffect(() => {
    getVersion()
      .then((value) => setVersion(value))
      .catch(() => setVersion(""));
  }, []);

  return (
    <div className="ldt-view ldt-about-page">
      <section className="ldt-about-hero">
        <div className="ldt-about-identity">
          <span className="ldt-about-mark">
            <img src="/icon.png" alt="" />
          </span>
          <div>
            <span className="ldt-eyebrow">SYSTEM PROFILE / ABOUT</span>
            <Text as="h1" className="ldt-about-title" color={textColor}>
              Lunath Download Tool
            </Text>
            <Text fontSize="13px" color={subTextColor} mt={1}>
              多线程动态分段下载工具{version ? ` · v${version}` : ""}
            </Text>
          </div>
        </div>
        <div className="ldt-about-metrics">
          <div><strong>30</strong><span>MAX SLOTS</span></div>
          <div><strong>5</strong><span>PROXY TYPES</span></div>
          <div><strong>2</strong><span>BROWSERS</span></div>
          <div><strong>1.4</strong><span>RELEASE</span></div>
        </div>
      </section>

      <div className="ldt-section-bar">
        <div>
          <span>CAPABILITY MAP</span>
          <h2>核心能力</h2>
        </div>
        <span className="ldt-count-badge ldt-count-badge--wide">{FEATURES.length} MODULES</span>
      </div>

      <div className="ldt-feature-grid">
        {FEATURES.map((feature, index) => {
          const Icon = feature.icon;
          return (
            <article className="ldt-feature-tile" key={feature.name}>
              <div className="ldt-feature-head">
                <span className="ldt-feature-icon"><Icon size={17} /></span>
                <span className="ldt-feature-index">{String(index + 1).padStart(2, "0")}</span>
              </div>
              <span className="ldt-feature-tag">{feature.tag}</span>
              <Text fontWeight="700" fontSize="14px" color={textColor}>{feature.name}</Text>
              <Text fontSize="12px" color={subTextColor} lineHeight="1.65">{feature.desc}</Text>
            </article>
          );
        })}
      </div>

      <Panel className="ldt-license-panel">
        <div className="ldt-license-grid">
          <div>
            <span className="ldt-eyebrow">LICENSE / GPL-3.0-ONLY</span>
            <Text fontSize="19px" fontWeight="700" color={textColor} mt={2}>
              自由软件许可
            </Text>
            <Text fontSize="12px" color={subTextColor} lineHeight="1.75" mt={2}>
              本项目由 Lunath 个人开发与维护，以 GNU General Public License v3.0
              (GPL-3.0) 发布。分发本项目或其修改版本时，请保留 LICENSE 文件与许可声明。
            </Text>
            <Text fontSize="12px" color={subTextColor} lineHeight="1.75" mt={2}>
              SPDX 标识：<b>GPL-3.0-only</b>。许可全文在安装目录的 文档/LICENSE.md 与
              文档/LICENSES/GPL-3.0.txt（与 gnu.org 官方文本逐字一致）。
            </Text>
          </div>
          <VStack align="stretch" spacing={3}>
            <Box borderLeft="3px solid" borderColor="orange.400" pl={3}>
              <Text fontSize="12px" color={subTextColor} lineHeight="1.7">
                下载引擎中的部分文件源自第三方开源项目 FluxDown（AGPL-3.0-only），
                这些文件保留原始许可声明，并按其许可条款继续授权。
              </Text>
            </Box>
            <Box borderLeft="3px solid" borderColor="green.400" pl={3}>
              <Text fontSize="12px" color={subTextColor} lineHeight="1.7">
                <b>最终用户使用协议</b>：安装目录 文档/使用协议.md。协议与 GPL-3.0
                全文冲突时，以许可全文为准。
              </Text>
            </Box>
            <Text fontSize="11.5px" color={subTextColor} lineHeight="1.65">
              本软件按「按原样」提供，不附带任何明示或默示担保；请仅用于合法用途，
              下载你有权获取的内容。
            </Text>
          </VStack>
        </div>
      </Panel>
    </div>
  );
}
