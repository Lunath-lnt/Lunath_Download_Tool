"use client";

/**
 * 界面质感：动效等级 + 阴影强度。
 *
 * 为什么做成设置项而不是写死：这两样是最"各花入各眼"的东西 ——
 * 有人嫌果冻弹跳晃眼，有人嫌卡片没影子像没贴牢。与其替所有人定一个值，
 * 不如把档位交出去，默认保持现在的观感（standard），一档都不动就是原来的样子。
 *
 * 这里只管"把档位写到 <html> 的属性上"，长什么样全在 index.css，
 * 组件不掺和样式；启动时读一次存档，避免进设置页之前属性是空的。
 */

export type MotionLevel = "off" | "standard" | "rich";
export type ShadowLevel = "soft" | "standard" | "bold";

export const MOTION_LEVELS: MotionLevel[] = ["off", "standard", "rich"];
export const SHADOW_LEVELS: ShadowLevel[] = ["soft", "standard", "bold"];

export const MOTION_KEY = "lunathbox_motion_level";
export const SHADOW_KEY = "lunathbox_shadow_level";

const isMotion = (v: unknown): v is MotionLevel => MOTION_LEVELS.includes(v as MotionLevel);
const isShadow = (v: unknown): v is ShadowLevel => SHADOW_LEVELS.includes(v as ShadowLevel);

/** 系统级"减少动态效果"：没存过档位时跟着它走，尊重无障碍设置是底线 */
function prefersReducedMotion(): boolean {
  try {
    return window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  } catch {
    return false;
  }
}

function readStored(raw: string | null): string | null {
  return raw && raw !== "null" && raw !== "undefined" ? raw.replace(/^"|"$/g, "") : null;
}

export function defaultMotionLevel(): MotionLevel {
  return prefersReducedMotion() ? "off" : "standard";
}

export function readMotionLevel(): MotionLevel {
  const v = readStored(localStorage.getItem(MOTION_KEY));
  return isMotion(v) ? v : defaultMotionLevel();
}

export function readShadowLevel(): ShadowLevel {
  const v = readStored(localStorage.getItem(SHADOW_KEY));
  return isShadow(v) ? v : "standard";
}

export function applyMotionLevel(level: MotionLevel) {
  document.documentElement.dataset.motion = level;
}

export function applyShadowLevel(level: ShadowLevel) {
  document.documentElement.dataset.shadow = level;
}

/** 首帧前调用：属性先写上，页面才不会先按默认档闪一下再切档 */
export function initAppearanceQuality() {
  applyMotionLevel(readMotionLevel());
  applyShadowLevel(readShadowLevel());
  // 界面风格固定用「次元玻璃」：index.css 里 45 条规则挂在
  // :root[data-ui-style="glass"] 下，不写这个属性它们一条都不生效
  // （表现为标题栏、窗口按钮、卡片全部没有样式）。
  // 本项目只有一套视觉，不做多风格切换，所以直接写死。
  document.documentElement.setAttribute("data-ui-style", "glass");
}

/** 供设置页在 store 与 localStorage 之间回退读取（与其余设置项同一套兼容逻辑） */
export function pickSaved<T extends string>(stored: unknown, lsKey: string, valid: T[], fallback: T): T {
  const cand = (stored ?? readStored(localStorage.getItem(lsKey))) as T | null;
  return valid.includes(cand as T) ? (cand as T) : fallback;
}
