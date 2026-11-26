import { invoke } from "@tauri-apps/api/core";
import React from "react";
import ReactDOM from "react-dom/client";
import { ChakraProvider, ColorModeScript, Spinner, Center } from "@chakra-ui/react";
import { CacheProvider } from "@emotion/react";
import createCache from "@emotion/cache";
import { BrowserRouter } from "react-router-dom";
import "./index.css";
import { I18nextProvider } from "react-i18next";
import i18n from "./lib/i18n";
import { ThemeColorProvider } from "./contexts/theme-color-context";
import { ThemeModeProvider } from "./contexts/theme-mode-context";
import { LiquidGlassSvgFilter } from "./components/special/liquid-glass-svg-filter";
import theme from "./lib/theme";
import { initAppearanceQuality } from "./lib/appearance-quality";
import { installImageRetry } from "./lib/img-retry";

import App from "./App";

// 动效/阴影档位在第一帧之前写到 <html> 上，避免"先按默认档画一帧再切档"的跳变
initAppearanceQuality();

// 图标加载失败后 <img> 自己不会再试，启动期偶发的资源失败就变成一片空白图标
installImageRetry();

const emotionCache = createCache({
  key: "css",
  prepend: true,
});

function Root() {
  return (
    <>
      <CacheProvider value={emotionCache}>
        <ColorModeScript initialColorMode={theme.config.initialColorMode} />
        <I18nextProvider i18n={i18n}>
          <ChakraProvider theme={theme}>
            <BrowserRouter>
              <ThemeColorProvider>
                <ThemeModeProvider>
                  <LiquidGlassSvgFilter />
                  <App />
                </ThemeModeProvider>
              </ThemeColorProvider>
            </BrowserRouter>
          </ChakraProvider>
        </I18nextProvider>
      </CacheProvider>
    </>
  );
}

ReactDOM.createRoot(document.getElementById("root")!).render(<Root />);

// v1.3.1：告诉内核「前端真的跑起来了」。WebView2 运行时损坏时这条 invoke 到不了，
// Rust 侧的主窗口看门狗会在 15 秒后说明原因退出，不再留一个点不动的托盘图标。
invoke("window_ready").catch(() => {});
