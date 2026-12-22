/**
 * 每个任务的实时速度统计（峰值 / 最低 / 平均）。
 *
 * 为什么放在前端：速度只有在界面里滚动更新时才有意义，
 * 后端只上报瞬时速度，没必要为了两个展示字段去改任务结构。
 * 数据按任务 id 存 localStorage，条数有上限，不会无限增长。
 */

export interface SpeedStats {
  /** 峰值速度（B/s） */
  peak: number;
  /** 最低非零速度（B/s），用于回答"最慢掉到多少" */
  low: number;
  /** 采样次数 */
  samples: number;
  /** 速度累加（算平均用） */
  sum: number;
  /** 最后更新时间 */
  at: number;
}

const KEY = "ldt-speed-stats";
const MAX_ENTRIES = 300;
/** 低于此速度视为"停顿"，不计入最低速度（否则任何网络抖动都会把最低打到 0） */
const LOW_FLOOR = 64 * 1024;
/** 提速爬坡的前若干帧（200ms 一帧）不计入峰值/最低 */
const WARMUP_SAMPLES = 3;
/** 末尾这段进度里的读数不计入峰值/最低（分段先后收尾，读数天然下滑） */
const TAIL_PROGRESS = 0.92;

type Store = Record<string, SpeedStats>;

let cache: Store | null = null;

function load(): Store {
  if (cache) return cache;
  try {
    const raw = localStorage.getItem(KEY);
    cache = raw ? (JSON.parse(raw) as Store) : {};
  } catch {
    cache = {};
  }
  return cache;
}

function persist(store: Store) {
  try {
    const ids = Object.keys(store);
    if (ids.length > MAX_ENTRIES) {
      ids
        .sort((a, b) => (store[a].at ?? 0) - (store[b].at ?? 0))
        .slice(0, ids.length - MAX_ENTRIES)
        .forEach((id) => delete store[id]);
    }
    localStorage.setItem(KEY, JSON.stringify(store));
  } catch {
    // localStorage 满了就算了，统计不是主功能
  }
}

/** 记一次速度采样。速度 <= 0 的帧（准备中/暂停）不参与统计。
 *
 * peak / low 只在「稳定段」里统计：前 3 帧是提速爬坡（速度从 0 往上冲，
 * 采样窗还没填满），末尾 8% 是各分段先后收尾、读数天然往下掉。这两头都
 * 不是真实波动，算进去就会出现「最低 20.2 / 峰值 165」这种唬人的极值。
 * progress01 是任务进度（0..1），未知时传入 undefined 就只跳过爬坡段。
 */
export function recordSpeed(id: string, bps: number, progress01?: number) {
  if (!id || !Number.isFinite(bps) || bps <= 0) return;
  const store = load();
  const cur = store[id] ?? { peak: 0, low: 0, samples: 0, sum: 0, at: 0 };
  cur.samples += 1;
  cur.sum += bps;
  const warmedUp = cur.samples > WARMUP_SAMPLES;
  const inTail = progress01 !== undefined && progress01 >= TAIL_PROGRESS;
  if (warmedUp && !inTail) {
    cur.peak = Math.max(cur.peak, bps);
    if (bps >= LOW_FLOOR) cur.low = cur.low === 0 ? bps : Math.min(cur.low, bps);
  }
  cur.at = Date.now();
  store[id] = cur;
  // 每 10 帧落一次盘，避免每帧写 localStorage 造成卡顿
  if (cur.samples % 10 === 0) persist(store);
}

/** 取一个任务的统计；没有就返回 null。 */
export function getSpeedStats(id: string): SpeedStats | null {
  const s = load()[id];
  return s && s.samples > 0 ? s : null;
}

/** 平均速度（B/s）。 */
export function averageSpeed(s: SpeedStats | null): number {
  if (!s || s.samples === 0) return 0;
  return s.sum / s.samples;
}

/** 清掉一条统计（任务被移除时）。 */
export function dropSpeedStats(id: string) {
  const store = load();
  if (store[id]) {
    delete store[id];
    persist(store);
  }
}

/** 立即落盘（任务完成/取消时调一次）。 */
export function flushSpeedStats() {
  persist(load());
}

/** 清空历史时同时删除速度采样，避免遗留任务 id / URL 关联。 */
export function clearSpeedStats() {
  cache = {};
  try {
    localStorage.removeItem(KEY);
  } catch {
    // localStorage 不可用时内存缓存已清空。
  }
}
