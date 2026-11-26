"use client";

/**
 * 报错明文转换。
 *
 * 引擎/网络栈抛出来的原始报错基本是英文 + OS 错误码（"os error 10061"、
 * "relative URL without a base"…），直接弹给用户等于没解释。
 * 这里用一张「从具体到笼统」的规则表把它翻成：
 *   是什么错（title）+ 为什么（reason）+ 怎么办（hint）
 *
 * 匹配规则：大小写不敏感、子串匹配（个别歧义大的用词/状态码用词边界正则，
 * 例如 "port" 不能命中 "support"，"404" 不能命中字节偏移里的 "14012"）。
 * 先命中先用，所以带 OS 错误码的具体规则必须排在笼统规则之前。
 *
 * 规则表按需扩展：新增一条 = 往 RULES 里加一项，别改调用方。
 */

export interface ExplainedError {
  code: string;
  title: string;
  reason: string;
  hint: string;
  raw: string;
}

type Matcher = string | RegExp;

interface ExplainRule {
  code: string;
  match: Matcher[];
  title: string;
  reason: string;
  hint: string;
}

/** 规则表：从具体到笼统 */
const RULES: ExplainRule[] = [
  {
    code: "invalid_url",
    match: ["invalid url", "relative url", "invalid uri", "parse"],
    title: "链接无法识别",
    reason: "链接格式不正确（缺少 http:// 或 https://，或含有非法字符）",
    hint: "复制完整链接后重试，形如 https://example.com/file.zip",
  },
  {
    code: "unsupported_scheme",
    match: ["unsupported scheme", "scheme", "unsupported protocol"],
    title: "链接类型不支持",
    reason: "不支持的链接类型",
    hint: "目前只支持 http / https 直链，请改用直链地址",
  },
  {
    code: "dns",
    match: [
      "dns",
      "failed to lookup",
      "getaddrinfo",
      "name or service not known",
      "no such host",
      "nodename nor servname",
    ],
    title: "无法连接服务器",
    reason: "域名解析失败（这个网址找不到对应的服务器）",
    hint: "检查网络或代理设置后重试，同时确认链接里的域名没有写错",
  },
  {
    code: "connection_refused",
    match: ["connection refused", "os error 10061", "econnrefused", "actively refused"],
    title: "无法连接服务器",
    reason: "目标服务器拒绝连接（服务器没在监听，或端口被防火墙挡住）",
    hint: "稍后重试；若始终失败，链接可能已失效或需要配置代理",
  },
  {
    code: "connection_reset",
    match: ["connection reset", "10054", "broken pipe", "econnreset", "connection abort"],
    title: "连接中断",
    reason: "连接被服务器中断",
    hint: "网络不稳定或服务器主动断开，重试一次或减少线程数后再试",
  },
  {
    code: "timeout",
    match: ["timed out", "timeout", "10060", "etimedout"],
    title: "连接超时",
    reason: "连接或读取超时",
    hint: "检查网络或代理设置后重试；服务器繁忙时可以稍后再试",
  },
  {
    code: "tls",
    match: ["certificate", "tls", "ssl"],
    title: "安全连接失败",
    reason: "证书校验失败",
    hint: "确认系统时间正确；若站点证书过期或为自签名证书，请更换下载源",
  },
  {
    code: "proxy",
    match: ["proxy", "407"],
    title: "代理不可用",
    reason: "代理不可用或需要认证",
    hint: "检查系统代理设置或代理账号密码后重试",
  },
  {
    code: "unauthorized",
    match: [/\b401\b/],
    title: "需要授权",
    reason: "需要登录或授权",
    hint: "先在浏览器登录该站点再重试，或换用带权限的直链地址",
  },
  {
    code: "forbidden",
    match: [/\b403\b/, "forbidden"],
    title: "服务器拒绝访问",
    reason: "服务器拒绝访问（常见于防盗链）",
    hint: "更换下载源，或带上浏览器 Cookie 后重试",
  },
  {
    code: "not_found",
    match: [/\b404\b/],
    title: "链接不存在",
    reason: "链接已失效",
    hint: "回原网页重新复制链接后再试",
  },
  {
    code: "method_not_allowed",
    match: [/\b405\b/],
    title: "请求被拒绝",
    reason: "服务器不允许该请求方式",
    hint: "换用直链地址，或稍后重试",
  },
  {
    code: "range_not_satisfiable",
    match: [/\b416\b/, "range not satisfiable"],
    title: "断点续传失败",
    reason: "服务器不接受断点续传范围",
    hint: "删除未完成的临时文件后重新下载（会自动改为单连接下载）",
  },
  {
    code: "rate_limited",
    match: [/\b429\b/],
    title: "请求过于频繁",
    reason: "请求过于频繁被限流",
    hint: "等几分钟再试，或降低线程数",
  },
  {
    code: "server_error",
    match: [/\b(500|502|503|504)\b/],
    title: "服务器端错误",
    reason: "服务器端错误（下载源暂时不可用）",
    hint: "稍后重试；若持续出现说明下载源本身有故障",
  },
  {
    code: "no_space",
    match: ["no space", "os error 112", "disk full"],
    title: "磁盘空间不足",
    reason: "磁盘空间不足",
    hint: "清理磁盘空间或更换下载位置后重试",
  },
  {
    code: "write_denied",
    match: ["denied", "permission", "os error 5", "os error 13"],
    title: "写入被拒绝",
    reason: "磁盘写入被拒绝（没有权限，或文件被系统保护）",
    hint: "更换下载目录（如下载文件夹或桌面），或以管理员身份运行本程序",
  },
  {
    code: "path_too_long",
    match: ["too long", "os error 206", "filename too long"],
    title: "路径过长",
    reason: "路径过长，系统无法创建该文件",
    hint: "把下载位置改到更短的目录（例如 D:\\Downloads）后重试",
  },
  {
    code: "already_exists",
    match: ["already exists", "os error 183", "file exists"],
    title: "文件已存在",
    reason: "同名文件已存在",
    hint: "直接打开已有文件，或更换下载目录后再试",
  },
  {
    code: "file_busy",
    match: ["busy", "os error 32", "sharing violation"],
    title: "文件被占用",
    reason: "文件被其它程序占用",
    hint: "关闭正在使用该文件的程序（播放器、杀毒软件）后重试",
  },
  {
    code: "checksum",
    match: ["checksum", "sha256", "mismatch", "校验"],
    title: "数据校验失败",
    reason: "下载数据校验不一致（文件可能已损坏）",
    hint: "删除已下载的临时文件后重新下载",
  },
  {
    code: "bridge_unavailable",
    match: ["bridge", "桥接", /\bport\b/],
    title: "桌面端桥接服务不可用",
    reason: "桌面端桥接服务不可用（浏览器扩展连不上本程序）",
    hint: "确认本程序正在运行，然后重启程序或重新点击「一键安装浏览器扩展」",
  },
  {
    code: "cancelled",
    match: ["cancel", "aborted"],
    title: "任务已取消",
    reason: "任务被取消",
    hint: "需要继续时把链接重新添加一次即可",
  },
];

/** 兜底：原文第一行，最长 200 字 */
const FALLBACK_TITLE = "下载失败";
const MAX_REASON = 200;

function matches(lower: string, m: Matcher): boolean {
  if (typeof m === "string") return lower.includes(m);
  return m.test(lower);
}

/** 把任意抛出物转成可读原文（Tauri 命令一般拒绝为字符串；也兼容 Error / 对象） */
function asRawText(raw: unknown): string {
  if (raw === null || raw === undefined) return "";
  if (typeof raw === "string") return raw;
  if (typeof raw === "number" || typeof raw === "boolean") return String(raw);
  if (raw instanceof Error) return raw.message || raw.name || String(raw);
  try {
    const json = JSON.stringify(raw);
    if (json && json !== "{}") return json;
  } catch {
    // 循环引用等：退回 String()
  }
  return String(raw);
}

export function explainError(raw: unknown): ExplainedError {
  const rawText = asRawText(raw);
  const lower = rawText.toLowerCase();

  for (const rule of RULES) {
    if (rule.match.some((m) => matches(lower, m))) {
      return {
        code: rule.code,
        title: rule.title,
        reason: rule.reason,
        hint: rule.hint,
        raw: rawText,
      };
    }
  }

  const firstLine =
    rawText
      .split(/\r?\n/)
      .map((line) => line.trim())
      .find((line) => line.length > 0) ?? "";
  const reason = firstLine.length > MAX_REASON ? `${firstLine.slice(0, MAX_REASON)}…` : firstLine;

  return {
    code: "unknown",
    title: FALLBACK_TITLE,
    reason: reason || "后端没有返回具体原因",
    hint: "把详情复制给开发者，便于定位问题",
    raw: rawText,
  };
}

/** 单行明文：`无法连接服务器：域名解析失败。建议：检查网络或代理设置后重试` */
export function formatExplainedError(e: ExplainedError): string {
  const head = `${e.title}：${e.reason}`;
  return e.hint ? `${head}。建议：${e.hint}` : `${head}。`;
}

export function explainErrorText(raw: unknown): string {
  return formatExplainedError(explainError(raw));
}
