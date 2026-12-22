import { invoke } from "@tauri-apps/api/core";
import { useEffect, useState } from "react";

const FULL_MODE_EVENT = "ldt:full-mode-change";

/** 广播全量模式切换，让外壳徽标和当前页面立即同步，不必等待路由切换。 */
export function notifyFullMode(enabled: boolean) {
  if (typeof window !== "undefined") {
    window.dispatchEvent(new CustomEvent<boolean>(FULL_MODE_EVENT, { detail: enabled }));
  }
}

/** 读取后端状态并监听即时切换事件；后端不可用时保持默认极简模式。 */
export function useFullModeStatus(): boolean {
  const [enabled, setEnabled] = useState(false);

  useEffect(() => {
    let alive = true;
    const sync = () => {
      invoke<boolean>("get_full_mode")
        .then((value) => {
          if (alive) setEnabled(Boolean(value));
        })
        .catch(() => {
          if (alive) setEnabled(false);
        });
    };
    const onMode = (event: Event) => {
      setEnabled(Boolean((event as CustomEvent<boolean>).detail));
    };

    sync();
    window.addEventListener(FULL_MODE_EVENT, onMode);
    return () => {
      alive = false;
      window.removeEventListener(FULL_MODE_EVENT, onMode);
    };
  }, []);

  return enabled;
}
