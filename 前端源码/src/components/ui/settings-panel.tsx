"use client";

import {
  Box,
  Button,
  Drawer,
  DrawerBody,
  DrawerContent,
  DrawerHeader,
  DrawerOverlay,
  HStack,
  IconButton,
  Slider,
  SliderFilledTrack,
  SliderThumb,
  SliderTrack,
  Text,
  VStack,
  useColorModeValue,
} from "@chakra-ui/react";
import { Image as ImageIcon, Monitor, Moon, Sun, X as CloseIcon } from "lucide-react";
import { useEffect, useState } from "react";
import { useThemeMode } from "@/contexts/theme-mode-context";
import {
  PRESET_BACKGROUNDS,
  saveWallpaperIndex,
} from "@/components/ui/wallpaper-layer";
import { store } from "@/lib/store";

/**
 * 设置抽屉：壁纸、壁纸模糊、主题模式。
 *
 * 从标题栏的齿轮按钮打开（见 AppShell 里的浮动按钮）。
 */
export function SettingsPanel({ open, onOpenChange }: { open: boolean; onOpenChange: (v: boolean) => void }) {
  const [bgIndex, setBgIndex] = useState(0);
  const [blur, setBlur] = useState(0);
  const { themeMode, setThemeMode } = useThemeMode();

  const textColor = useColorModeValue("gray.800", "#f2f4f8");
  const subTextColor = useColorModeValue("gray.500", "gray.400");
  const trackBg = useColorModeValue("gray.100", "#2a2d36");
  const chipBg = useColorModeValue("gray.100", "#2a2d36");
  const chipActive = useColorModeValue("white", "#111111");

  useEffect(() => {
    (async () => {
      try {
        const idx = await store.get<number>("accel_bg_index");
        if (typeof idx === "number" && idx >= 0 && idx < PRESET_BACKGROUNDS.length) setBgIndex(idx);
        const bl = await store.get<number>("accel_bg_blur");
        if (typeof bl === "number" && bl >= 0) setBlur(bl);
      } catch {
        // store 不可用时用默认值
      }
    })();
  }, []);

  const pickWallpaper = async (index: number) => {
    setBgIndex(index);
    await saveWallpaperIndex(index);
    // 壁纸层自己读 store 恢复，这里直接改 DOM 属性触发重渲染不现实，
    // 改成派发自定义事件让壁纸层响应
    window.dispatchEvent(new CustomEvent("wallpaper-changed", { detail: index }));
  };

  const changeBlur = async (value: number) => {
    setBlur(value);
    await store.set("accel_bg_blur", value);
    await store.save();
    window.dispatchEvent(new CustomEvent("wallpaper-blur-changed", { detail: value }));
  };

  const themeOptions = [
    { id: "light" as const, label: "浅色", icon: Sun },
    { id: "dark" as const, label: "深色", icon: Moon },
    { id: "system" as const, label: "跟随系统", icon: Monitor },
  ];

  return (
    <>
      <Drawer isOpen={open} placement="right" onClose={() => onOpenChange(false)} size="xs">
        <DrawerOverlay backdropFilter="blur(4px)" />
        <DrawerContent bg={useColorModeValue("white", "#17181c")}>
          <DrawerHeader
            color={textColor}
            fontSize="md"
            fontWeight="semibold"
            display="flex"
            alignItems="center"
            justifyContent="space-between"
          >
            设置
            {/* 抽屉必须有关闭按钮：Chakra 的 Drawer 默认只响应 ESC 和遮罩点击，
                遮罩被内容区盖住时用户会卡在抽屉里出不来 */}
            <IconButton
              aria-label="关闭设置"
              icon={<CloseIcon size={16} />}
              size="sm"
              variant="ghost"
              onClick={() => onOpenChange(false)}
            />
          </DrawerHeader>
          <DrawerHeader
            color={textColor}
            fontSize="md"
            fontWeight="semibold"
            display="flex"
            alignItems="center"
            justifyContent="space-between"
          >
            设置
            {/* 抽屉必须有关闭按钮：Chakra 的 Drawer 默认只响应 ESC 和遮罩点击，
                遮罩被内容区盖住时用户会卡在抽屉里出不来 */}
            <IconButton
              aria-label="关闭设置"
              icon={<CloseIcon size={16} />}
              size="sm"
              variant="ghost"
              onClick={() => onOpenChange(false)}
            />
          </DrawerHeader>
          <DrawerHeader
            color={textColor}
            fontSize="md"
            fontWeight="semibold"
            display="flex"
            alignItems="center"
            justifyContent="space-between"
          >
            设置
            {/* 抽屉必须有关闭按钮：Chakra 的 Drawer 默认只响应 ESC 和遮罩点击，
                遮罩被内容区盖住时用户会卡在抽屉里出不来 */}
            <IconButton
              aria-label="关闭设置"
              icon={<CloseIcon size={16} />}
              size="sm"
              variant="ghost"
              onClick={() => onOpenChange(false)}
            />
          </DrawerHeader>
          <DrawerBody>
            <VStack align="stretch" spacing={6}>
              {/* 主题模式 */}
              <Box>
                <Text fontSize="sm" fontWeight="semibold" color={textColor} mb={2}>
                  主题模式
                </Text>
                <HStack spacing={2}>
                  {themeOptions.map((opt) => {
                    const selected = themeMode === opt.id;
                    const Icon = opt.icon;
                    return (
                      <Button
                        key={opt.id}
                        size="sm"
                        flex={1}
                        variant="ghost"
                        borderRadius="8px"
                        leftIcon={<Icon size={14} />}
                        bg={selected ? chipActive : chipBg}
                        color={selected ? "blue.500" : subTextColor}
                        fontWeight={selected ? "medium" : "normal"}
                        _hover={{ bg: chipBg }}
                        onClick={() => setThemeMode(opt.id)}
                      >
                        {opt.label}
                      </Button>
                    );
                  })}
                </HStack>
              </Box>

              {/* 壁纸 */}
              <Box>
                <HStack mb={2}>
                  <ImageIcon size={14} color={subTextColor} />
                  <Text fontSize="sm" fontWeight="semibold" color={textColor}>
                    壁纸
                  </Text>
                </HStack>
                <HStack spacing={2} flexWrap="wrap">
                  {PRESET_BACKGROUNDS.map((preset, i) => {
                    const selected = bgIndex === i;
                    return (
                      <Box
                        key={preset.id}
                        as="button"
                        w="72px"
                        h="46px"
                        borderRadius="8px"
                        overflow="hidden"
                        position="relative"
                        border="2px solid"
                        borderColor={selected ? "blue.400" : "transparent"}
                        onClick={() => void pickWallpaper(i)}
                        transition="border-color 0.15s"
                        _hover={{ borderColor: selected ? "blue.400" : "gray.300" }}
                      >
                        <Box
                          as="img"
                          src={preset.path}
                          alt={preset.name}
                          w="100%"
                          h="100%"
                          objectFit="cover"
                          display="block"
                        />
                      </Box>
                    );
                  })}
                </HStack>
              </Box>

              {/* 壁纸模糊 */}
              <Box>
                <Text fontSize="sm" fontWeight="semibold" color={textColor} mb={2}>
                  壁纸模糊
                </Text>
                <Slider
                  value={blur}
                  min={0}
                  max={20}
                  step={1}
                  onChange={changeBlur}
                >
                  <SliderTrack bg={trackBg}>
                    <SliderFilledTrack bg="blue.400" />
                  </SliderTrack>
                  <SliderThumb />
                </Slider>
                <Text fontSize="xs" color={subTextColor} mt={1}>
                  {blur === 0 ? "不模糊" : `${blur}px`}
                </Text>
              </Box>
            </VStack>
          </DrawerBody>
        </DrawerContent>
      </Drawer>
    </>
  );
}
