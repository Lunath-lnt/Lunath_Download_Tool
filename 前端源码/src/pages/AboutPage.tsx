"use client";

import { Box, HStack, Text, VStack, useColorModeValue } from "@chakra-ui/react";
import { Panel } from "@/components/ui/panel";

export default function AboutPage() {
  const textColor = useColorModeValue("gray.800", "#f2f4f8");
  const subTextColor = useColorModeValue("gray.500", "gray.400");
  const divider = useColorModeValue("gray.200", "rgba(255,255,255,0.10)");

  const features = [
    ["动态分段", "按文件大小与站点实际表现自适应分段数，不是固定线程数硬拉"],
    ["站点学习", "记住各域名最优并发连接数，下次直接用；服务器变化后可一键重置"],
    ["连接复用", "长连接池保活 600s，大文件分段之间不重复握手"],
    ["断点续传", "任务可暂停 / 继续；重启后可扫描未完成任务并重建"],
    ["单流回退", "服务器不支持 Range 时自动降级为单连接下载，不报错"],
    ["代理支持", "自动探测系统代理，含 WPAD 探测与失败重试"],
    ["任务弹窗", "每个下载任务一个独立窗口，主窗口不受打扰"],
    ["浏览器接管", "扩展拦截下载交给桌面端引擎处理，桌面端不在时回退原生下载"],
    ["下载历史", "记录完成 / 取消 / 失败的任务，含大小、耗时与保存目录"],
    ["限速", "全局限速器，作用于所有下载任务"],
  ];

  return (
    <VStack align="stretch" spacing={5} maxW="820px" mx="auto">
      <HStack spacing={4} align="center">
        <Box
          w="52px"
          h="52px"
          borderRadius="12px"
          bg="linear-gradient(135deg, #2b5cff, #7b3ff2)"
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
            多线程动态分段下载工具 · v1.0.0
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
          GPL-3.0。分发本项目或其修改版本时，请保留 LICENSE 文件与第三方许可证声明。
          下载引擎中含来自 FluxDown（AGPL-3.0）的代码，相关文件头保留原声明。
        </Text>
      </Panel>
    </VStack>
  );
}
