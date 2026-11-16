import { Box, HStack, Text, Badge, useColorModeValue } from "@chakra-ui/react";
import { LuChevronDown, LuCheck } from "react-icons/lu";
import { useState, useRef, useEffect, useCallback } from "react";
import { createPortal } from "react-dom";
import { LiquidGlassCard } from "./liquid-glass-card";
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
  placeholder?: string;
  direction?: "up" | "down";
}

export function CustomSelect({ 
  value, 
  onChange, 
  options, 
  width = "140px",
  placeholder,
  direction = "down"
}: CustomSelectProps) {
  const [isOpen, setIsOpen] = useState(false);
  const [dropdownPos, setDropdownPos] = useState<{ top?: number; bottom?: number; left: number; width: number } | null>(null);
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
    if (isOpen && selectRef.current) {
      const rect = selectRef.current.getBoundingClientRect();
      if (direction === "up") {
        setDropdownPos({
          bottom: window.innerHeight - rect.top + 4,
          left: rect.left,
          width: rect.width,
        });
      } else {
        setDropdownPos({
          top: rect.bottom + 4,
          left: rect.left,
          width: rect.width,
        });
      }
    } else {
      setDropdownPos(null);
    }
  }, [isOpen, direction]);

  // 浮层是 createPortal 出来的，跟着页面滚会看起来"钉在屏幕中间不走"。
  // 打开状态下只要发生任何滚动（含任意内层滚动容器）或窗口尺寸变化，
  // 立刻收起 —— 点空白处由上面的 mousedown 处理。
  useEffect(() => {
    if (!isOpen) return;
    const close = () => setIsOpen(false);
    // 捕获阶段能收到所有滚动容器的事件（scroll 不冒泡，但会经过捕获阶段）
    window.addEventListener("scroll", close, true);
    window.addEventListener("resize", close);
    return () => {
      window.removeEventListener("scroll", close, true);
      window.removeEventListener("resize", close);
    };
  }, [isOpen]);

  const toggleSelect = useCallback(() => {
    setIsOpen((prev) => !prev);
  }, []);

  const selectedOption = options.find((opt) => opt.value === value);
  const displayLabel = selectedOption?.label || placeholder || value;

  return (
    <>
      <Box ref={selectRef} w={width} className="lunathbox-select">
        <LiquidGlassCard
          px={3}
          py={1.5}
          cursor="pointer"
          onClick={toggleSelect}
        >
          <HStack justify="space-between">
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
        </LiquidGlassCard>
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
            maxH="280px"
            overflowY="auto"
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
