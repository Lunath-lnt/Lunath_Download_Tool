"use client";

import { Box, HStack, Text, VStack, useColorModeValue } from "@chakra-ui/react";
import { useEffect, useState } from "react";
import { getVersion } from "@tauri-apps/api/app";
import { Panel } from "@/components/ui/panel";

export default function AboutPage() {
  const textColor = useColorModeValue("gray.800", "#f2f4f8");
  const subTextColor = useColorModeValue("gray.500", "gray.400");
  const divider = useColorModeValue("gray.200", "rgba(255,255,255,0.10)");
  // 版本号从应用元数据读取，不再手写（历史版本出现过关于页写死 1.0.0）
  const [version, setVersion] = useState("");
  useEffect(() => {
    getVersion()
      .then((v) => setVersion(v))
      .catch(() => setVersion(""));
  }, []);

  const features = [
    ["动态分段", "按文件大小与站点实际表现自适应分段数，不是固定线程数硬拉"],
    ["站点学习", "记住各域名最优并发连接数，下次直接用；服务器变化后可一键重置"],
    ["连接复用", "长连接池保活 600s，大文件分段之间不重复握手"],
    ["断点续传", "任务可暂停 / 继续；重启后可扫描未完成任务并重建"],
    ["单流回退", "服务器不支持 Range 时自动降级为单连接下载，不报错"],
    ["代理支持", "自动探测系统代理，含 WPAD 探测与失败重试"],
    ["任务弹窗", "每个下载任务一个独立窗口，主窗口不受打扰"],
    ["全局限速", "Token bucket 对所有并发任务统一限速，随时可调"],
    ["剪贴板识别", "复制下载链接后自动识别并一键填入"],
    ["浏览器接管", "扩展拦截下载交给桌面端引擎处理，桌面端不在时回退原生下载"],
    ["下载历史", "记录完成 / 取消 / 失败的任务，含大小、耗时与保存目录"],
  ];

  return (
    <VStack align="stretch" spacing={5} maxW="820px" mx="auto">
      <HStack spacing={4} align="center">
        <Box
          w="52px"
          h="52px"
          borderRadius="12px"
          display="flex"
          alignItems="center"
          justifyContent="center"
          overflow="hidden"
          flexShrink={0}
        >
          <Box as="img" src="/icon.png" alt="" w="52px" h="52px" display="block" />
        </Box>
        <Box>
          <Text fontSize="20px" fontWeight="600" color={textColor} letterSpacing="-0.01em">
            Lunath Download Tool
          </Text>
          <Text fontSize="12px" color={subTextColor}>
            多线程动态分段下载工具{version ? ` · v${version}` : ""}
          </Text>
        </Box>
      </HStack>

      <Panel px={5} py={4}>
        <Text fontSize="11px" letterSpacing="0.14em" fontWeight="600" color={subTextColor} mb={3}>
          FEATURES
        </Text>
        <VStack align="stretch" spacing={0}>
          {features.map(([name, desc], i) => (
            <Box
              key={name}
              py={2.5}
              borderTop={i === 0 ? "none" : "1px solid"}
              borderColor={divider}
            >
              <HStack align="baseline" spacing={3}>
                <Text fontSize="13px" fontWeight="500" color={textColor} w="110px" flexShrink={0}>
                  {name}
                </Text>
                <Text fontSize="12px" color={subTextColor} lineHeight="1.6">
                  {desc}
                </Text>
              </HStack>
            </Box>
          ))}
        </VStack>
      </Panel>

      <Panel px={5} py={4}>
        <Text fontSize="11px" letterSpacing="0.14em" fontWeight="600" color={subTextColor} mb={2}>
          LICENSE
        </Text>
        <Text fontSize="12px" color={subTextColor} lineHeight="1.7">
          本项目由 Lunath 个人开发与维护，以 GNU General Public License v3.0 (GPL-3.0) 发布。
          分发本项目或其修改版本时，请保留 LICENSE 文件与本说明。
        </Text>
        <Text fontSize="12px" color={subTextColor} lineHeight="1.7" mt={2}>
          SPDX 标识：<b>GPL-3.0-only</b>。许可全文在安装目录的 LICENSE 与
          LICENSES/GPL-3.0.txt（与 gnu.org 官方文本逐字一致）。
        </Text>
        <Text fontSize="12px" color={subTextColor} lineHeight="1.7" mt={2}>
          下载引擎中的部分文件源自第三方开源项目 FluxDown（AGPL-3.0-only），
          这些文件在源码头部保留原始许可声明，并按其许可条款继续授权；
          AGPL-3.0 全文见 LICENSES/AGPL-3.0.txt，逐项清单见 NOTICE。
        </Text>
        <Box borderTop="1px solid" borderColor={divider} mt={3} pt={3}>
          <Text fontSize="12px" color={subTextColor} lineHeight="1.7">
            <b>最终用户使用协议</b>：安装目录 文档/使用协议.txt（十五条，含许可授予、
            合法使用限制、免责声明与责任限制）。协议与 GPL-3.0 全文冲突时，以许可全文为准。
          </Text>
          <Text fontSize="12px" color={subTextColor} lineHeight="1.7" mt={2}>
            本软件按「按原样」提供，不附带任何明示或默示担保；
            请仅用于合法用途，下载你有权获取的内容。
          </Text>
        </Box>
      </Panel>
    </VStack>
  );
}
