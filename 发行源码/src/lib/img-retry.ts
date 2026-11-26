/**
 * 图标与图片的启动期重试。
 *
 * 界面图标有两种来源：打进包的静态资源和服务器上的图片。启动头几秒里 WebView2
 * 的资源请求偶发失败（冷缓存、网络与 DNS 还没就绪、被安全软件拦一下），而 <img>
 * 一旦失败就永远不会自己再试一次 —— 用户看到的是一片空白图标，关掉重开又好了。
 *
 * 所以在 document 上挂一个捕获阶段的 error 监听（img 的 error 不冒泡，但捕获阶段
 * 能收到），对失败的图片做有上限的重试，间隔递增。元素地址被换掉时（例如 Chakra
 * 的 fallbackSrc 接管）就不再插手，避免和框架的兜底逻辑互相抢。
 */
const MAX_RETRY = 3;
const BACKOFF_BASE_MS = 350;
const RETRY_ATTR = "imgRetry";
const ORIG_ATTR = "imgRetrySrc";

function handleImageError(e: Event) {
  const el = e.target as HTMLImageElement | null;
  if (!el || el.tagName !== "IMG") return;

  const want = el.getAttribute(ORIG_ATTR) || el.getAttribute("src");
  if (!want) return;
  if (!el.getAttribute(ORIG_ATTR)) el.setAttribute(ORIG_ATTR, want);

  // 兜底图已经接管，说明这张就是加载不上，不再抢它的显示
  if (el.getAttribute("src") !== want) return;

  const attempt = Number(el.getAttribute(RETRY_ATTR) || "0");
  if (attempt >= MAX_RETRY) return;
  el.setAttribute(RETRY_ATTR, String(attempt + 1));

  window.setTimeout(() => {
    if (el.getAttribute("src") !== want) return;
    el.removeAttribute("src");
    el.setAttribute("src", want);
  }, BACKOFF_BASE_MS * 2 ** attempt);
}

let installed = false;

/** 在应用入口调用一次；重复调用不会挂第二层监听 */
export function installImageRetry() {
  if (installed || typeof document === "undefined") return;
  installed = true;
  document.addEventListener("error", handleImageError, true);
}
