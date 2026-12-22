import { Box, HStack, Text, Badge, useColorModeValue } from "@chakra-ui/react";
import { LuChevronDown, LuCheck } from "react-icons/lu";
import { useState, useRef, useEffect, useCallback } from "react";
import { createPortal } from "react-dom";
import { useThemeColor } from "@/contexts/theme-color-context";

interface SelectOption {
  value: string;
  label: string;
  badge?: string;
}

interface CustomSelectProps {
  value: string;
  onChange: (value: string) => void;
  options: SelectOption[];
  width?: string;
  /** 触发区高度（如 "36px"），用于与同一行的输入框严格共线。 */
  height?: string;
  placeholder?: string;
  direction?: "up" | "down";
}

export function CustomSelect({ 
  value, 
  onChange, 
  options, 
  width = "140px",
  height = "auto",
  placeholder,
  direction = "down"
}: CustomSelectProps) {
  const [isOpen, setIsOpen] = useState(false);
  const [dropdownPos, setDropdownPos] = useState<{
    top?: number;
    bottom?: number;
    left: number;
    width: number;
    maxH: number;
  } | null>(null);
  const selectRef = useRef<HTMLDivElement>(null);
  const dropdownRef = useRef<HTMLDivElement>(null);

  const textColor = useColorModeValue("gray.700", "#ffffff");
  const iconColor = useColorModeValue("gray.500", "#999999");
  const dropdownBg = useColorModeValue("white", "#111111");
  const itemBg = useColorModeValue("white", "#111111");
  // 主题色适配：选中项高亮使用主题色
  const { getActiveColor, getHoverColor, getBorderColor } = useThemeColor();
  const itemBgActive = getHoverColor();
  const itemText = useColorModeValue("gray.600", "#cccccc");
  const itemTextActive = useColorModeValue("gray.900", getActiveColor());

  // 视口边距与下拉最大高度（与下方 maxH 样式保持一致）。
  const VIEWPORT_MARGIN = 8;
  const DROPDOWN_MAX_H = 280;

  /**
   * 依据触发区在视口中的实时位置决定展开方向：
   * - 默认向下（direction="down"），仅当下方空间放不下【且】上方空间更大时
   *   才自动翻转为向上，避免浮层被视口底部裁掉且页面无法再滚动看到；
   * - 显式 direction="up" 始终向上；
   * - 同时按所选方向的可用空间收紧 maxH，极端情况下也不会超出视口。
   */
  const measureDropdown = useCallback(() => {
    const el = selectRef.current;
    if (!el) return null;
    const rect = el.getBoundingClientRect();
    const viewportW = window.innerWidth;
    const viewportH = window.innerHeight;
    // 估算选项总高度：单行选项约 40px（py-2 + 文本行高），长文本会换行，
    // 由 maxH 截断并内部滚动兜底。
    const desiredH = Math.min(DROPDOWN_MAX_H, Math.max(44, options.length * 40 + 8));
    const spaceBelow = Math.max(0, viewportH - rect.bottom - 4 - VIEWPORT_MARGIN);
    const spaceAbove = Math.max(0, rect.top - 4 - VIEWPORT_MARGIN);

    let placement: "up" | "down" = "down";
    if (direction === "up") {
      placement = "up";
    } else if (spaceBelow < desiredH && spaceAbove > spaceBelow) {
      placement = "up";
    }
    const available = placement === "up" ? spaceAbove : spaceBelow;
    const maxH = Math.max(96, Math.min(DROPDOWN_MAX_H, Math.floor(available)));
    const width = rect.width;
    const left = Math.max(VIEWPORT_MARGIN, Math.min(rect.left, viewportW - width - VIEWPORT_MARGIN));

    if (placement === "up") {
      return {
        bottom: viewportH - rect.top + 4,
        left,
        width,
        maxH,
      };
    }
    return {
      top: rect.bottom + 4,
      left,
      width,
      maxH,
    };
  }, [direction, options.length]);

  useEffect(() => {
    const handleClickOutside = (event: MouseEvent) => {
      const target = event.target as Node;
      const isClickInsideSelect = selectRef.current?.contains(target);
      const isClickInsideDropdown = dropdownRef.current?.contains(target);

      if (!isClickInsideSelect && !isClickInsideDropdown) {
        setIsOpen(false);
      }
    };

    document.addEventListener("mousedown", handleClickOutside);
    return () => document.removeEventListener("mousedown", handleClickOutside);
  }, []);

  // Set initial position when opening
  useEffect(() => {
    if (isOpen) {
      const layout = measureDropdown();
      setDropdownPos(layout);
      // 打开后字体/布局落定再量一次，避免首帧 rect 尚未稳定导致方向误判。
      const raf = requestAnimationFrame(() => {
        const again = measureDropdown();
        if (again) setDropdownPos(again);
      });
      return () => cancelAnimationFrame(raf);
    }
    setDropdownPos(null);
  }, [isOpen, measureDropdown]);

  // 浮层是 createPortal 出来的，跟着页面滚会看起来"钉在屏幕中间不走"，
  // 所以页面滚动时要收起。但浮层自己在列表里滚动（线程档位列表超过 280px 高）
  // 不能被当成页面滚动 —— 否则滚轮一滚浮层就关，用户永远滚不到下面的档位。
  // 判据：scroll 事件的 target 在浮层内部就放行（scroll 不冒泡，但会经过捕获阶段）。
  useEffect(() => {
    if (!isOpen) return;
    const onScroll = (event: Event) => {
      const target = event.target;
      if (target instanceof Node && dropdownRef.current?.contains(target)) {
        return;
      }
      setIsOpen(false);
    };
    const onResize = () => setIsOpen(false);
    window.addEventListener("scroll", onScroll, true);
    window.addEventListener("resize", onResize);
    return () => {
      window.removeEventListener("scroll", onScroll, true);
      window.removeEventListener("resize", onResize);
    };
  }, [isOpen]);

  // 列表滚到尽头后不再把滚轮事件交给页面（滚动链），否则列表边界一到
  // 整页跟着动、浮层被上面的 scroll 收起，用户感知就是"展开后滚不动"。
  useEffect(() => {
    if (!isOpen) return;
    const el = dropdownRef.current;
    if (!el) return;
    const onWheel = (event: WheelEvent) => {
      if (el.scrollHeight <= el.clientHeight) return;
      const atTop = el.scrollTop <= 0 && event.deltaY < 0;
      const atBottom =
        el.scrollTop + el.clientHeight >= el.scrollHeight - 1 && event.deltaY > 0;
      if (atTop || atBottom) event.preventDefault();
      event.stopPropagation();
    };
    el.addEventListener("wheel", onWheel, { passive: false });
    return () => el.removeEventListener("wheel", onWheel);
  }, [isOpen]);

  const toggleSelect = useCallback(() => {
    setIsOpen((prev) => !prev);
  }, []);

  const selectedOption = options.find((opt) => opt.value === value);
  const displayLabel = selectedOption?.label || placeholder || value;

  return (
    <>
      <Box ref={selectRef} w={width} className="lunathbox-select">
        {/* 与输入框同一套视觉：实底、1px 边框、同样高度/圆角，不再用玻璃卡片。
            用户反馈下拉触发区与旁边的 URL 输入框/按钮高度、材质不一致。 */}
        <Box
          px={3}
          h={height === "auto" ? "36px" : height}
          display="flex"
          alignItems="center"
          border="1px solid"
          borderColor={useColorModeValue("rgba(15,23,42,0.18)", "rgba(255,255,255,0.25)")}
          borderRadius="8px"
          bg={useColorModeValue("white", "#15161a")}
          cursor="pointer"
          onClick={toggleSelect}
          transition="border-color 150ms ease-out, box-shadow 150ms ease-out"
          _focusWithin={{ borderColor: getActiveColor(), boxShadow: `0 0 0 1px ${getActiveColor()}` }}
        >
          <HStack justify="space-between" w="100%">
            <Text fontSize="sm" color={textColor} noOfLines={1} minW={0}>
              {displayLabel}
            </Text>
            <LuChevronDown
              size={14}
              color={iconColor}
              style={{
                transform: isOpen ? "rotate(180deg)" : "rotate(0deg)",
                transition: "transform 0.2s",
                flexShrink: 0,
              }}
            />
          </HStack>
        </Box>
      </Box>

      {isOpen && dropdownPos && createPortal(
          <Box
            ref={dropdownRef}
            // 全站浮层统一进入动效（index.css 的 lunathbox-pop-in，0.16s）。
            // 这个下拉是自己 createPortal 出来的，不是 Chakra Menu/Popover，
            // 所以以前它是"啪"地整块出现 —— 需求「所有切换都要有过渡」在这里是缺的。
            className="ldt-pop"
            position="fixed"
            top={dropdownPos.top}
            bottom={dropdownPos.bottom}
            left={dropdownPos.left}
            width={`${dropdownPos.width}px`}
            bg={dropdownBg}
            border="1px solid"
            borderColor={getBorderColor()}
            borderRadius="lg"
            boxShadow="2xl"
            zIndex={99999}
            maxH={`${dropdownPos.maxH}px`}
            overflowY="auto"
            data-placement={dropdownPos.top !== undefined ? "down" : "up"}
            sx={{
              "&::-webkit-scrollbar": {
                width: "6px",
              },
              "&::-webkit-scrollbar-track": {
                background: "transparent",
              },
              "&::-webkit-scrollbar-thumb": {
                background: getActiveColor(),
                borderRadius: "3px",
              },
              "&::-webkit-scrollbar-thumb:hover": {
                background: getHoverColor(),
              },
            }}
          >
            {options.map((option) => (
              <Box
                key={option.value}
                px={3}
                py={2}
                cursor="pointer"
                bg={itemBg}
                color={option.value === value ? itemTextActive : itemText}
                _hover={{ bg: itemBgActive }}
                onClick={() => {
                  onChange(option.value);
                  setIsOpen(false);
                }}
                transition="all 0.15s"
              >
                <HStack justify="space-between">
                  <HStack spacing={2} align="start" minW={0}>
                    <Text
                      fontSize="sm"
                      minW={0}
                      whiteSpace="normal"
                      wordBreak="break-word"
                      lineHeight="1.4"
                    >
                      {option.label}
                    </Text>
                    {option.badge && (
                      <Badge
                        fontSize="0.55rem"
                        colorScheme="purple"
                        variant="subtle"
                        px={1.5}
                        py={0.5}
                        borderRadius="full"
                      >
                        {option.badge}
                      </Badge>
                    )}
                  </HStack>
                  {option.value === value && <LuCheck size={14} color={getActiveColor()} />}
                </HStack>
              </Box>
            ))}
          </Box>,
          document.body
        )}
    </>
  );
}
