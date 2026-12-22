// ===========================================================================
// AGPL-3.0 SOURCE PORT NOTICE
// 本文件源自 FluxDown 项目: https://github.com/zerx-lab/FluxDown
// 原始路径: native/engine/src/segment_coordinator.rs
// 许可证: GNU Affero General Public License v3.0 (AGPL-3.0)
// 依据 GPL-3.0 第 13 条并入 LunathBox(GPL-3.0);对本文件的修改须继续以
// AGPL-3.0 授权并保留本声明。上游提交哈希以 FluxDown-main 快照为准。
// ===========================================================================
//! IDM-style dynamic segment coordinator.
//!
//! Instead of spawning a fixed set of segment tasks and waiting for them all to
//! finish, the coordinator manages a pool of **workers** that are assigned
//! segments on demand.  When a worker finishes its segment, it asks the
//! coordinator for more work — which may be an existing pending segment or a
//! **newly created** segment obtained by splitting the largest in-progress
//! segment in half (the *in-half division rule*).
//!
//! This achieves two key IDM-style behaviours:
//! 1. **Connection reuse** — TCP/TLS connections stay alive across segments.
//! 2. **Dynamic segmentation** — slow segments are split at runtime so idle
//!    workers can help.
//!
//! ## Invariants
//!
//! After every mutation of the segment map, these invariants hold:
//! - The union of all `[start_byte, end_byte]` ranges covers `[0, total_bytes-1]`
//!   exactly, with no gaps and no overlaps.
//! - `next_index` is strictly greater than any existing segment index.
//! - Every segment's `downloaded_bytes <= end_byte - start_byte + 1`.
//!
//! ## Crash safety
//!
//! On resume, the segment map is rebuilt from DB rows.  A split that was
//! persisted to DB but whose worker never started is restored as `Pending`.
//! A split whose parent's `end_byte` was updated but the new child row wasn't
//! written yet results in a gap — the integrity check at the end of download
//! catches this and the task retries from scratch.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use reqwest::Client;
use tokio::fs::OpenOptions;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::{Notify, mpsc};
use tokio_util::sync::CancellationToken;

use crate::cdn::NodePool;
use crate::db::Db;
use crate::downloader::{DownloadError, ProgressUpdate, SegmentProgressInfo, is_server_rejection};
use crate::events::{EngineEvent, EventSink};
use crate::logger::log_info;
use crate::speed_limiter::SpeedLimiter;

// ---------------------------------------------------------------------------
// 就地扩容（BUG-HTTP-HINT-UNDERSIZED）
// ---------------------------------------------------------------------------

/// 多段下载途中，服务器在 206 `Content-Range` 分母里自报的真实总大小大于当前
/// 规划时（[`DownloadError::TrueSizeLarger`]），coordinator【就地扩容】：延长
/// 预分配、追加尾段 Pending、更新共享 planned_total——已下数据零丢弃。本常量是
/// 单次下载内接受的最大扩容次数：防御【仍在渐进上传】的文件持续增长（或病态
/// 服务器无限膨胀分母）导致永不收敛。超限则任务以 TrueSizeLarger 显式失败
/// （status=4）——DB 段行与临时文件【保留】，用户重试时 resume 会重新 probe
/// 真实大小接着下，进度不丢。3 次足以覆盖"上传恰好在下载期间收尾"的常见情形。
const MAX_SIZE_EXPANSIONS: u32 = 3;

// ---------------------------------------------------------------------------
// 域名连接策略缓存（负面上限 + 正面起步提示）
// ---------------------------------------------------------------------------
// 负面面（cap）：当 coordinator 检测到某域名的服务器拒绝多连接（403/429、
// 惩罚性崩塌回滚），把【削减后的连接上限】记入进程级缓存（1 = 单连接）。
// 后续对同域名的下载任务以该值裁剪 worker 上限，避免重蹈覆辙；重复记录取
// 更低值（更保守的观察优先）。
// 正面面（hint）：任务【无任何拒绝信号】成功完成时，把实际维持过的连接
// 规模记入缓存；同域名后续任务以 min(hint, worker_cap) 作为 ramp 起步额度，
// 消除对已证明主机的重复爬坡（8→16→32→…，每次翻倍一个评估窗）。hint 只是
// 起点：ramp 评估/冻结/崩塌回滚照常生效，读取时被未过期 cap 钳制（负面
// 观察恒压制正面提示）。
// 两面各自持时间戳，独立走 24h TTL——服务器策略可能变化，过期后重新学习。
//
// 持久化：缓存经 config 表（key = `domain_conn_caps`）跨重启保留——
// Engine 启动时 [`load_domain_conn_caps`] 读回，记录点经
// [`record_domain_conn_cap_persist`] / [`record_domain_conn_hint_persist`]
// 异步落盘。时间戳用 Unix 秒（墙钟），使 TTL 判定跨进程生命周期依然成立。

/// TTL: 24 小时后允许重新尝试多连接。
const CONN_CAP_TTL: Duration = Duration::from_secs(24 * 3600);

/// 持久化缓存的 config 表 key。
const CONN_CAP_CONFIG_KEY: &str = "domain_conn_caps";

/// 域名连接策略缓存条目——两个正交观察面，各自持时间戳独立走 TTL：
/// - `cap`（负面）：拒绝多连接后学到的连接上限。合并取更低，硬约束。
/// - `hint`（正面）：无拒绝完成任务实际维持过的规模。合并取更高，仅作
///   ramp 起步额度——读取时被未过期 cap 钳制，不构成天花板。
///
/// 0 = 该观察面无记录。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct ConnPolicyEntry {
    cap: i32,
    cap_ts: u64,
    hint: i32,
    hint_ts: u64,
}

/// 进程级的域名 → 连接策略（负面上限 + 正面起步提示）缓存。
static DOMAIN_CONN_CAPS: OnceLock<StdMutex<HashMap<String, ConnPolicyEntry>>> = OnceLock::new();

/// 站点学习总开关（v1.3.1）。关闭时既不学习新策略，也不使用已学策略——
/// 已持久化的数据保留，重新打开后继续生效。
static SITE_LEARNING: AtomicBool = AtomicBool::new(true);

/// 设置站点学习开关；返回设置后的值。
pub fn set_site_learning(enabled: bool) -> bool {
    SITE_LEARNING.store(enabled, Ordering::Relaxed);
    log_info!(
        "[conn-policy] 站点学习已{}，已有学习数据{}生效",
        if enabled { "开启" } else { "关闭" },
        if enabled { "恢复" } else { "不再" }
    );
    enabled
}

/// 站点学习是否开启。
pub fn site_learning_enabled() -> bool {
    SITE_LEARNING.load(Ordering::Relaxed)
}

fn conn_cap_cache() -> &'static StdMutex<HashMap<String, ConnPolicyEntry>> {
    DOMAIN_CONN_CAPS.get_or_init(|| StdMutex::new(HashMap::new()))
}

/// 当前 Unix 秒（墙钟早于 epoch 的病态时钟回退为 0，仅影响 TTL 判定的保守性）。
fn now_unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 时间戳是否仍在 TTL 内。
fn conn_cap_fresh(recorded_secs: u64, now_secs: u64) -> bool {
    now_secs.saturating_sub(recorded_secs) < CONN_CAP_TTL.as_secs()
}

/// 就地清除条目中已过期的观察面；返回条目是否两面皆空（可整体移除）。
fn prune_stale_faces(entry: &mut ConnPolicyEntry, now: u64) -> bool {
    if entry.cap > 0 && !conn_cap_fresh(entry.cap_ts, now) {
        entry.cap = 0;
        entry.cap_ts = 0;
    }
    if entry.hint > 0 && !conn_cap_fresh(entry.hint_ts, now) {
        entry.hint = 0;
        entry.hint_ts = 0;
    }
    entry.cap == 0 && entry.hint == 0
}

/// 提取 URL 的 host 部分（含端口），用于域名级缓存的 key。
pub(crate) fn extract_host(url: &str) -> Option<String> {
    url::Url::parse(url).ok().and_then(|u| {
        u.host_str().map(|h| {
            if let Some(port) = u.port() {
                format!("{}:{}", h, port)
            } else {
                h.to_string()
            }
        })
    })
}

/// 记录某域名学习到的连接上限（1 = 单连接）。与【未过期】的既有记录取更低值
/// 并刷新 TTL；已过期的旧值不参与合并（读取侧视其为不存在，写入侧同样以本次
/// 新鲜观察直接覆盖，两侧语义一致）。仅更新内存；持久化用
/// [`record_domain_conn_cap_persist`]。
pub(crate) fn record_domain_conn_cap(url: &str, cap: i32) {
    if !site_learning_enabled() {
        return;
    }
    let cap = cap.max(1);
    if let Some(host) = extract_host(url)
        && let Ok(mut cache) = conn_cap_cache().lock()
    {
        let now = now_unix_secs();
        let entry = cache.entry(host.clone()).or_default();
        let effective = if entry.cap > 0 && conn_cap_fresh(entry.cap_ts, now) {
            entry.cap.min(cap)
        } else {
            cap
        };
        entry.cap = effective;
        entry.cap_ts = now;
        log_info!(
            "[conn-policy] 记录域名 {} 连接上限 {}，24h 内新任务按此上限调度",
            host,
            effective
        );
    }
}

/// 记录连接上限并异步落盘（记录点常规入口——拒绝事件本就低频，逐次落盘）。
pub(crate) fn record_domain_conn_cap_persist(url: &str, cap: i32, db: &Db) {
    if !site_learning_enabled() {
        return;
    }
    record_domain_conn_cap(url, cap);
    persist_domain_conn_caps(db);
}

/// 记录单连接限制并异步落盘。
pub(crate) fn record_single_conn_domain_persist(url: &str, db: &Db) {
    record_domain_conn_cap_persist(url, 1, db);
}

/// 记录某域名的正面起步提示：一次【无拒绝】完成的任务实际维持过的连接
/// 规模。与【未过期】的既有 hint 取更高值（更大的已证明容量优先）并刷新
/// TTL；已过期的旧值以本次新鲜观察直接覆盖。仅更新内存；持久化用
/// [`record_domain_conn_hint_persist`]。
pub(crate) fn record_domain_conn_hint(url: &str, scale: i32) {
    if !site_learning_enabled() {
        return;
    }
    let scale = scale.max(1);
    if let Some(host) = extract_host(url)
        && let Ok(mut cache) = conn_cap_cache().lock()
    {
        let now = now_unix_secs();
        let entry = cache.entry(host.clone()).or_default();
        let effective = if entry.hint > 0 && conn_cap_fresh(entry.hint_ts, now) {
            entry.hint.max(scale)
        } else {
            scale
        };
        entry.hint = effective;
        entry.hint_ts = now;
        log_info!(
            "[conn-policy] 记录域名 {} 起步提示 {}（无拒绝完成的实测规模），24h 内同域名任务按此起步",
            host,
            effective
        );
    }
}

/// 记录正面起步提示并异步落盘（每任务成功完成至多一次，低频）。
pub(crate) fn record_domain_conn_hint_persist(url: &str, scale: i32, db: &Db) {
    if !site_learning_enabled() {
        return;
    }
    record_domain_conn_hint(url, scale);
    persist_domain_conn_caps(db);
}

/// 查询某域名学习到的连接上限（未记录或已过期 → None）。
pub(crate) fn domain_conn_cap(url: &str) -> Option<i32> {
    if !site_learning_enabled() {
        return None;
    }
    read_conn_policy(url).and_then(|e| (e.cap > 0).then_some(e.cap))
}

/// 查询某域名的 ramp 起步提示（正面学习）。未记录/已过期 → None；存在
/// 未过期负面 cap 时钳制到 cap（负面观察恒压制正面提示）。
pub(crate) fn domain_conn_hint(url: &str) -> Option<i32> {
    if !site_learning_enabled() {
        return None;
    }
    read_conn_policy(url)
        .and_then(|e| (e.hint > 0).then_some(if e.cap > 0 { e.hint.min(e.cap) } else { e.hint }))
}

/// 读取某域名的策略条目快照：顺带就地清除过期观察面，两面皆空时移除整条。
fn read_conn_policy(url: &str) -> Option<ConnPolicyEntry> {
    let host = extract_host(url)?;
    let mut cache = conn_cap_cache().lock().ok()?;
    let now = now_unix_secs();
    let entry = cache.get_mut(&host)?;
    if prune_stale_faces(entry, now) {
        cache.remove(&host);
        return None;
    }
    Some(*entry)
}

/// 检查某域名是否被限制为单连接（且未过期）。
/// 仅测试使用：生产代码直接读取 [`domain_conn_cap`] 原值做并发上限决策。
#[cfg(test)]
pub(crate) fn is_single_conn_domain(url: &str) -> bool {
    domain_conn_cap(url) == Some(1)
}

/// 持久化格式版本。语义规则变化（字段含义、TTL 判定、合并策略）时递增——
/// 旧版本数据在加载时整体丢弃并重新学习，绝不跨版本猜测字段含义。
/// 与 aria2 `server-stat-timeout` 的思路一致：学习数据是可再生的性能缓存，
/// 失效的正确处置是丢弃重学，而非迁移。
const CONN_CAP_FORMAT_VERSION: &str = "v3";

/// 序列化缓存为 config 存储格式：首行版本标记，之后每行
/// `host<TAB>cap<TAB>cap_ts<TAB>hint<TAB>hint_ts`（0 = 该观察面无记录）。
/// host 不可能含 TAB/换行（URL host 语法排除空白），无需转义。
fn serialize_conn_caps(map: &HashMap<String, ConnPolicyEntry>) -> String {
    let mut lines: Vec<String> = map
        .iter()
        .map(|(host, e)| format!("{host}\t{}\t{}\t{}\t{}", e.cap, e.cap_ts, e.hint, e.hint_ts))
        .collect();
    lines.sort(); // 确定性输出，便于测试与 diff
    let mut out = String::from(CONN_CAP_FORMAT_VERSION);
    for line in lines {
        out.push('\n');
        out.push_str(&line);
    }
    out
}

/// 解析 config 存储格式。版本标记不匹配（含旧版 v1）→ 返回空表（整体
/// 重学）；版本内的畸形行静默跳过（防御手改/半写入）。
fn parse_conn_caps(raw: &str) -> HashMap<String, ConnPolicyEntry> {
    let mut map = HashMap::new();
    let mut lines = raw.lines();
    if lines.next().map(str::trim) != Some(CONN_CAP_FORMAT_VERSION) {
        return map;
    }
    for line in lines {
        let mut parts = line.split('\t');
        let (Some(host), Some(cap), Some(cap_ts), Some(hint), Some(hint_ts)) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            continue;
        };
        let (Ok(cap), Ok(cap_ts), Ok(hint), Ok(hint_ts)) = (
            cap.parse::<i32>(),
            cap_ts.parse::<u64>(),
            hint.parse::<i32>(),
            hint_ts.parse::<u64>(),
        ) else {
            continue;
        };
        // 每面 0 = 无记录；负值或两面皆空为非法行
        if host.is_empty() || cap < 0 || hint < 0 || (cap == 0 && hint == 0) {
            continue;
        }
        map.insert(
            host.to_string(),
            ConnPolicyEntry {
                cap,
                cap_ts,
                hint,
                hint_ts,
            },
        );
    }
    map
}

/// Engine 启动时从 config 表读回持久化的域名连接策略（过期观察面丢弃；
/// 与内存中已有条目按面合并：cap 取更低、hint 取更高，语义分别与
/// [`record_domain_conn_cap`] / [`record_domain_conn_hint`] 一致）。
pub async fn load_domain_conn_caps(db: &Db) {
    if !site_learning_enabled() {
        return;
    }
    let raw = match db.get_config(CONN_CAP_CONFIG_KEY).await {
        Ok(Some(v)) => v,
        Ok(None) => return,
        Err(e) => {
            log_info!("[conn-policy] 读取持久化域名连接策略失败（忽略）: {}", e);
            return;
        }
    };
    let now = now_unix_secs();
    let loaded = parse_conn_caps(&raw);
    if let Ok(mut cache) = conn_cap_cache().lock() {
        let mut restored = 0usize;
        for (host, mut e) in loaded {
            if prune_stale_faces(&mut e, now) {
                continue;
            }
            let entry = cache.entry(host).or_default();
            // cap 面取更低（保守优先）；内存侧无记录/已过期时直接采纳。
            if e.cap > 0
                && (entry.cap == 0 || !conn_cap_fresh(entry.cap_ts, now) || e.cap < entry.cap)
            {
                entry.cap = e.cap;
                entry.cap_ts = e.cap_ts;
            }
            // hint 面取更高（已证明容量优先）；同上直接采纳规则。
            if e.hint > 0
                && (entry.hint == 0 || !conn_cap_fresh(entry.hint_ts, now) || e.hint > entry.hint)
            {
                entry.hint = e.hint;
                entry.hint_ts = e.hint_ts;
            }
            restored += 1;
        }
        if restored > 0 {
            log_info!("[conn-policy] 已恢复 {} 条持久化域名连接策略", restored);
        }
    }
}

/// 把当前缓存快照异步写回 config 表（fire-and-forget；过期条目顺带清理）。
fn persist_domain_conn_caps(db: &Db) {
    let snapshot = {
        let Ok(mut cache) = conn_cap_cache().lock() else {
            return;
        };
        let now = now_unix_secs();
        cache.retain(|_, e| !prune_stale_faces(e, now));
        serialize_conn_caps(&cache)
    };
    // 同步调用方（如 set_proxy_config）可能不在 runtime 内（纯单元测试），
    // 此时静默跳过——持久化是尽力而为的缓存，丢一次写不影响正确性。
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let db = db.clone();
    handle.spawn(async move {
        if let Err(e) = db.set_config(CONN_CAP_CONFIG_KEY, &snapshot).await {
            log_info!("[conn-policy] 持久化域名连接上限失败（忽略）: {}", e);
        }
    });
}

/// 清空域名连接上限缓存（内存 + 持久化）。
///
/// 网络环境变化时调用（代理配置切换）：连接上限是服务器**对某个客户端出口**
/// 的策略观察——换代理/出口 IP 后旧观察不再可信，既可能过严（新出口本可
/// 多连接）也可能过宽（新出口更受限），丢弃重学是唯一无偏的处置。
pub fn clear_domain_conn_caps(db: &Db) {
    if let Ok(mut cache) = conn_cap_cache().lock() {
        if cache.is_empty() {
            return;
        }
        log_info!(
            "[conn-policy] 网络环境变化，清空 {} 条域名连接上限观察",
            cache.len()
        );
        cache.clear();
    }
    persist_domain_conn_caps(db);
}

// ---------------------------------------------------------------------------
// Tuning constants
// ---------------------------------------------------------------------------

/// 最小拆分阈值的默认/上限值（高速连接时使用）。
/// 低速连接通过 [`dynamic_min_split_bytes`] 自适应降低此阈值。
///
/// v1.3.0 实测修正：上游 2 MB → 1 MB 的激进拆分在千兆/2.5G 链路上是**负收益**。
/// 实测 932 MB 文件 24 连接：v1.2.0 的收尾阶段把剩余段一路拆到 64 KB，产生
/// 60+ 个一次性 Range 请求，每个都要重新 TCP+TLS 握手；最后 1.6 s 只下了
/// 23 MB（平均 14 MB/s），把整体均速从 ~152 MB/s 拖到 ~110 MB/s。
/// 新策略按「一条连接 0.5 秒能下多少」定阈值（见 dynamic_min_split_bytes），
/// 高速链路约 3–8 MB，慢速链路自动降到 512 KB，兼顾两类网络。
const MIN_SPLIT_BYTES: i64 = 4 * 1024 * 1024; // 4 MB（高速链路单连接 ~0.5 s）

/// 尾部相对阈值分母：`remaining < total / 该值` 视为“接近末尾”。50 = 末尾 2%。
/// 与绝对阈值 `worker_cap × MIN_SPLIT_BYTES` 以 AND 组合构成 [`is_tail`] 判据。
/// 初值待真实大文件下载校验：偏早（过度冻结）调大，偏晚（仍见骤降）调小。
const TAIL_FRACTION_DENOM: i64 = 50;

/// 根据当前实时吞吐量与存活连接数动态计算最小拆分阈值。
///
/// 判据从「固定字节数」改为「一条连接 0.5 秒的下载量」：
/// - 高速链路（160 MB/s ÷ 24 连接 ≈ 6.7 MB/s）：约 3.3 MB；
/// - 中速链路（10 MB/s ÷ 8 连接 ≈ 1.25 MB/s）：约 640 KB；
/// - 慢速链路（1 MB/s ÷ 4 连接）：512 KB 下限。
///
/// 拆出来的段至少值 0.5 秒，新建连接（TCP + TLS + 首字节 ≈ 50–120 ms）才
/// 摊销得掉；低于 0.5 秒的段拆了反而净亏——这是 v1.2.0 收尾塌速的直接原因。
fn dynamic_min_split_bytes(throughput_bps: f64, conns: usize) -> i64 {
    let per_conn = throughput_bps / conns.max(1) as f64;
    if !(per_conn.is_finite()) || per_conn <= 0.0 {
        return MIN_SPLIT_BYTES;
    }
    let target = (per_conn * 0.5) as i64;
    target.clamp(512 * 1024, MIN_SPLIT_BYTES)
}

/// Maximum total number of segments (including dynamically created ones).
const MAX_SEGMENTS: i32 = 64;

/// 手选 24 档及以上时的“稳定并发上限”。
///
/// 站点/宽带侧对超过约 26 条并发连接会在下载中途降速（实测 26→153、
/// 29→10、32→61 MB/s）；验收口径是“实际并发绝不超过设定 + 5”，
/// 24 档实际跑到 26 仍在允许范围内，同时比 24 条多约 8% 的并行度。
/// 界面上的「线程」始终显示用户设定值（24），不会再出现“显示 64”。
const FIXED_STABLE_CONNS: i32 = 26;

/// 稳定并发上限（可用 LUNATH_DL_STABLE_CONNS 覆盖，仅用于真机 A/B）。
fn fixed_stable_conns() -> i32 {
    std::env::var("LUNATH_DL_STABLE_CONNS")
        .ok()
        .and_then(|v| v.trim().parse::<i32>().ok())
        .filter(|v| (1..=64).contains(v))
        .unwrap_or(FIXED_STABLE_CONNS)
}

/// 手选档位的实际并发：
/// - 1..16 小档严格按用户值；
/// - 24 档及以上用稳定上限，但永远不超过“设定 + 5”（硬验收线）。
/// 界面显示线程数用的是 entry.max_segments（用户设定），与本函数无关。
fn effective_fixed_workers(configured: i32) -> i32 {
    let configured = configured.clamp(1, 64);
    if configured >= 24 {
        fixed_stable_conns().min(configured + 5).clamp(1, 64)
    } else {
        configured
    }
}

// ---------------------------------------------------------------------------
// 渐进启动 / 自适应连接调度
// ---------------------------------------------------------------------------
// `initial_segment_count` 的语义是【最大连接数上限】而非启动并发：coordinator
// 从 RAMP_INITIAL_WORKERS 条连接起步，每个评估窗口测一次总吞吐，健康（稳定
// 206、无 403/429、吞吐仍有增益）则倍增额度直至上限；扩容后吞吐无增益则冻结
// 在当前规模（找到服务器/链路的实际并发甜点）。分段规划不变——连接数 =
// 存活 worker 数，与预切分段数解耦（段只是 worker 的工作队列）。

// ── v1.2.0 第三次降速修复：稳定并发起点与噪声免疫 ──────────────────────
// 现象：同一链接 50% 概率满速、50% 降到约 40 MB/s。根因是 ramp 评估窗对
// 瞬时抖动（页缓存突发、其它任务争抢、IO 写回停顿）过敏：一次噪声谷就把
// 连接数 shrink/collapse 到半档，域名 hint/cap 记忆又把半档带进后续任务。
// 修复：(1) 16 连接起步、逐级扩容，先摸清服务器甜点再加码；
//       (2) 扩容判据曾收紧到 1.12——2026-11-19 复又放宽回 1.05：1.12 会把
//           32→64 连接的真实 +6% 增益（149→158 满速）挡在门外，宁少勿罚
//           罚到了用户头上；防噪声靠 (3)(4) 与双窗证据，不靠门限；
//       (3) 收缩需连续 3 窗（原 2 窗），峰值衰减放慢，避免瞬谷误判；
//       (4) 域名持久化 cap 仅接受拒绝类证据，纯速率波动不写缓存（原有逻辑保留）。
/// 启动时的初始并发连接数（ramp-up 起点）。
/// LunathBox 偏差（上游 2）：对齐 IDM 的体验——容忍型服务器不必从零爬坡，
/// 首个评估窗即可观察 16 连接的真实基线；惩罚型服务器由 collapse 回滚
/// （0.75 判据）+ 域名 cap 记忆兜底，16 起步的额外风险有限。
const RAMP_INITIAL_WORKERS: usize = 16;

/// ramp 评估窗口间隔（秒）：每窗口测一次总吞吐，决定扩容/冻结。
const RAMP_TICK_SECS: u64 = 1;

/// open-ended 首响应即时放队后的最短完整评估窗（毫秒）。
/// 短于此时长的 tick 只做槽位对账 + 按额度补队，跳过吞吐采样/评估/shrink/
/// 扩容，且不推进 `ramp_last_*` 窗口边界——保证下个整窗测速干净。
const RAMP_MIN_EVAL_WINDOW_MS: u128 = 500;

/// 软冻结冷却：Freeze 后等待此数量的完整 ramp tick（× [`RAMP_TICK_SECS`]）
/// 再发起 +1 试探。6 × 1s ≈ 6s，足以让瞬时噪声谷过去，又不会把一次
/// 误冻结钉死到任务结束。
const RAMP_SOFT_PROBE_COOLDOWN_TICKS: u32 = 6;

/// 单次 Soft 生命周期内最多 +1 试探次数。两次失败即升 Hard——持续无增益
/// 说明当前规模已是甜点，再探只会空烧连接建立开销。
const RAMP_SOFT_PROBE_MAX_ATTEMPTS: u32 = 2;

/// 整任务累计软试探次数上限（跨多次进 Soft）。6 次 × 平均冷却覆盖约数分钟
/// 量级的再探预算；超额后 Freeze 直接进 Hard，防止长任务反复软解冻抖动。
const RAMP_SOFT_PROBE_TASK_BUDGET: u32 = 3;

/// hint 解封天花板：在无负面域名 cap、且存在正面 hint 时，允许把 `worker_cap`
/// 抬到 `hint × 2`（下一档探索空间），但仍受此上限与 [`MAX_SEGMENTS`] 钳制。
/// hint 解封只在自动档（用户未显式设分段数）生效。
/// 2026-11-19：随自动档上限 32→64 一并抬到 64——用户链路满速 158 MB/s，
/// 32 档冻结在 149；风控型服务器仍由 collapse 回滚 + 域名 cap 记忆兜底，
/// 解封只是放宽探索天花板，不跳过任何评估。
/// 证据门槛：仅当调用方显式允许（用户 Auto 默认档）且无
/// 未过期负面 cap 时生效；ramp 的 IMPROVE/Collapse/reject 反馈闭环全额保留。
const HINT_UNCAP_MAX: usize = 64;

/// Range 能力裁决（`range_verdict: AtomicU8` 的取值）。
/// hint 模式（probe 被跳过、Range 从未验证）从 UNKNOWN 起步：首连接发不带
/// Range 的 plain GET，从首响应（206 或 `Accept-Ranges: bytes`）学习；裁决前
/// 绝不发出任何带 Range 的请求——配额型端点（fnOS multiple-download）对
/// bounded Range 一律 400 且【作废 token】（实测），一次 Range 风暴 = 任务判死。
/// probe/resume 路径直接以 SUPPORTED 起步（行为与既往完全一致）。
const RANGE_VERDICT_UNKNOWN: u8 = 0;
const RANGE_VERDICT_SUPPORTED: u8 = 1;
const RANGE_VERDICT_UNSUPPORTED: u8 = 2;

/// 「全员被拒 + 瞬时 200 家族」归一为 RangeNotSupported（触发清盘单流回退）
/// 时允许丢弃的已下字节上限。低于此值：一次性下完的收益 > 重下代价；高于
/// 此值：保留 fail-loud + 数据，用户 resume 重新 probe 后仍可多段续传。
const RANGE_FAMILY_DISCARD_MAX: i64 = 8 * 1024 * 1024;

/// 扩容有效判据：扩容后窗口吞吐 >= 扩容前吞吐 × 此系数才继续扩容，
/// 否则冻结（新增连接没有带来净收益，继续加只会触发服务器风控）。
/// LunathBox 偏差（上游 1.05）：曾一度收紧到 1.12 以求"宁少勿罚"，实测
/// 代价太大——链路满速 158 MB/s 时 32 连接已到 149，再翻倍仅 +6% 增益，
/// 过不了 1.12 的门，永远冻在 94% 满速（用户投诉"达不到我这个满速"）。
/// 恢复 1.05：个位数百分点的真实增益继续爬；突发噪声骗门的兜底不靠
/// 提高门限，而靠 RAMP_COLLAPSE_FACTOR(0.75)+双窗证据窗+域名 cap 记忆
/// ——真进了惩罚区会被回滚并写入域名上限，代价只是头几秒。
const RAMP_IMPROVE_FACTOR: f64 = 1.05;

/// 扩容崩塌判据：扩容后窗口吞吐 < 扩容前吞吐 × 此系数，说明服务器对新增
/// 连接施加了惩罚性限速（按连接均分带宽并压低单连接速率）。此时仅冻结是
/// 不够的——被惩罚的规模会一直跑到任务结束。处置：回滚到扩容前规模（多余
/// worker 完成当前段后自然退休，进行中的连接绝不取消），并把回滚后的规模
/// 记入域名连接上限缓存，同域名后续任务直接以该值起步。
/// 上游 0.5 面向"数量级"级惩罚（实测 59 MB/s -> 2 MB/s）；LunathBox 偏差
/// （0.75）：国内服务器更常见的是温和的比例掐流（-30%~-50%），0.5 永远
/// 触不到回滚，只能 Freeze 在被惩罚规模。0.75 可捕获这类温和惩罚并回滚
/// + 记忆，误触发风险由 IMPROVE_FACTOR 同步收紧兜底。
const RAMP_COLLAPSE_FACTOR: f64 = 0.75;

/// 冻结/到顶后的持续劣化收缩：以任务内观察到的峰值窗口吞吐为参照，连续
/// 此数量的评估窗口吞吐 < 峰值 × [`RAMP_COLLAPSE_FACTOR`] 时，把连接额度
/// 乘性减半（下限 1）。覆盖「起步规模就已触发服务器惩罚」的场景——此时
/// 从未发生过扩容评估，崩塌回滚判据不可达。收缩只在额度被用满
/// （alive >= allowed）时计数，下载尾声 worker 自然退休导致的吞吐下降
/// 不会误触发。
const RAMP_SHRINK_STRIKES: u32 = 3;

/// 崩塌回滚所需的连续证据窗数：单窗跌破崩塌线**不足以**判定服务器惩罚——
/// 同链路其它下载器争抢、本地磁盘写回饱和、系统备份/杀毒扫描都会让窗口吞吐
/// 腰斩（用户实测：链路满速 156MB/s 的下载在收尾被本地整盘 fsync 风暴拖到
/// 16.8MB/s，旧逻辑据此把 32 连接回滚到 16，越滚越慢）。回滚必须基于可靠
/// 证据：连续此数量个【无本地写盘停顿】的窗口都跌破崩塌线，或出现 403/429
/// 等拒绝类证据。
const RAMP_COLLAPSE_STRIKES: u32 = 2;

/// 峰值吞吐参照的每窗口衰减系数：约 70 个窗口（2 分钟出头）半衰。
/// 让持续劣化收缩的参照系跟随近期真实速度，而非被启动瞬间的突发窗口
/// （页缓存命中、链路 burst）永久钉死；对 2 窗口（4s）内完成的惩罚检测
/// 影响 < 2%。
const RAMP_PEAK_DECAY: f64 = 0.997;

/// 扩容评估结论：扩容后的窗口吞吐相对扩容前的三档判定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RampVerdict {
    /// 有净增益（> 扩容前 × [`RAMP_IMPROVE_FACTOR`]），可继续扩容。
    Improved,
    /// 无净增益，冻结在当前规模。
    Freeze,
    /// 崩塌（< 扩容前 × [`RAMP_COLLAPSE_FACTOR`]），回滚到扩容前规模。
    Collapse,
}

/// ramp 冻结状态：Active 允许正常倍增扩容；Soft 冷却后可 +1 试探；Hard 永久停扩。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FreezeState {
    /// 未冻结，可走正常倍增扩容路径。
    Active,
    /// 扩容无增益后的软冻结：冷却 `cooldown` 个完整 tick 后可发起有限次 +1 试探。
    Soft {
        ticks_waited: u32,
        cooldown: u32,
        attempts: u32,
    },
    /// 硬冻结：reject / conn_sensitive / Collapse / 试探预算耗尽——本任务不再扩容。
    Hard,
}

/// 三档判定本体。边界语义：吞吐前后同为 0（服务器停滞）落入 Freeze——
/// 绝不因"没有变差"而对停滞服务器继续打满并发；恰在崩塌线上（等于
/// 扩容前 × 崩塌系数）判 Freeze 而非 Collapse，回滚只留给明确的惩罚信号。
fn ramp_verdict(pre_grow_bps: f64, current_bps: f64) -> RampVerdict {
    if current_bps > pre_grow_bps * RAMP_IMPROVE_FACTOR {
        RampVerdict::Improved
    } else if current_bps < pre_grow_bps * RAMP_COLLAPSE_FACTOR {
        RampVerdict::Collapse
    } else {
        RampVerdict::Freeze
    }
}

/// 尾部判据：剩余量既不足以给每个目标连接一个整段（工作饥饿），又已接近文件
/// 末尾。两条件 **AND** 缺一不可：
/// - 仅绝对项会让小/中文件（total < `worker_cap` × [`MIN_SPLIT_BYTES`]）从第 0
///   字节起恒判尾部，使其真实惩罚检测整体失效；相对项排除此误判。
/// - 仅相对项在巨型文件上会远未工作饥饿就判尾部，过早冻结；绝对项收窄之。
///
/// 进入尾部后 coordinator 冻结连接额度、短路自适应收缩/学习（见 ramp tick），
/// 保持当前连接数持续下载剩余字节，消除下载尾段的速度骤降。
fn is_tail(remaining: i64, worker_cap: usize, total: i64) -> bool {
    remaining < worker_cap as i64 * MIN_SPLIT_BYTES && remaining < total / TAIL_FRACTION_DENOM
}

/// 峰值型持续劣化收缩判据：本窗口是否应计一次收缩 strike。
///
/// 仅在【非扩容评估期】（`!awaiting_eval`）、已冻结或额度到顶、额度 >1、存活数
/// 恰等于额度、且吞吐跌破峰值 × [`RAMP_COLLAPSE_FACTOR`] 时成立。尾部由调用点的
/// `!tail` 短路，不在此函数内判定。
fn should_shrink(
    throughput: f64,
    peak: f64,
    allowed: usize,
    cap: usize,
    alive: usize,
    frozen: bool,
    awaiting_eval: bool,
) -> bool {
    !awaiting_eval
        && (frozen || allowed >= cap)
        && allowed > 1
        && alive == allowed
        && peak > 0.0
        && throughput < peak * RAMP_COLLAPSE_FACTOR
}

/// 扩容门：未冻结、无连接敏感信号、额度已用满、未达上限，且【本窗口未发生收缩】。
/// `shrunk_this_tick` 根治同窗口 shrink→re-expand 震荡。
fn should_expand(
    frozen: bool,
    conn_sensitive: bool,
    alive: usize,
    allowed: usize,
    cap: usize,
    shrunk_this_tick: bool,
) -> bool {
    !frozen && !conn_sensitive && alive >= allowed && allowed < cap && !shrunk_this_tick
}

/// ramp 起步额度：无正面提示 → 保守的 [`RAMP_INITIAL_WORKERS`]；命中同域名
/// 正面提示（此前任务无拒绝维持过的规模）→ 直接以该规模起步（仍受
/// `worker_cap` 约束）。提示只抬起点，不改变 ramp 的评估/扩容/回滚语义。
fn initial_allowed_workers(worker_cap: usize, hint: Option<i32>) -> usize {
    let base = match hint {
        Some(h) if h as usize >= RAMP_INITIAL_WORKERS => h as usize,
        _ => RAMP_INITIAL_WORKERS,
    };
    worker_cap.min(base).max(1)
}

/// hint 解封天花板：在允许解封、无未过期负面 cap、且存在正面 hint 时，
/// 把 `base_cap` 抬到 `hint × 2`（已证实规模的下一档探索空间），并钳在
/// [`HINT_UNCAP_MAX`] 与 [`MAX_SEGMENTS`] 内。
///
/// - `allow == false`（用户显式段数 / 非默认 auto_max）→ 原样返回 `base_cap`。
/// - 负面记录存在时绝不放宽（含 `cap == Some(1)` 的单连接域名）。
/// - ramp 的 IMPROVE / Collapse / reject 反馈闭环全额保留；本函数只抬天花板。
fn hint_uncap_ceiling(
    allow: bool,
    negative_cap: Option<i32>,
    hint: Option<i32>,
    base_cap: usize,
) -> usize {
    if !allow || negative_cap.is_some() {
        return base_cap;
    }
    let Some(h) = hint else {
        return base_cap;
    };
    if h <= 0 {
        return base_cap;
    }
    let target = (h as usize)
        .saturating_mul(2)
        .min(HINT_UNCAP_MAX)
        .min(MAX_SEGMENTS as usize);
    if target > base_cap { target } else { base_cap }
}

/// 软冻结 +1 试探是否就绪（完整 tick 守卫，不含 awaiting 消费）。
/// 尾部 / 串行 / 连接敏感 / 拒绝 / 额度未用满 / 已到顶 / 任务试探预算耗尽
/// 任一成立即否——结构上保证 tail 短路试探。
#[allow(clippy::too_many_arguments)]
fn soft_probe_ready(
    freeze: FreezeState,
    tail: bool,
    range_ok: bool,
    serial_mode: bool,
    conn_sensitive: bool,
    reject_strikes: u32,
    alive: usize,
    allowed: usize,
    worker_cap: usize,
    task_probes_used: u32,
) -> bool {
    let FreezeState::Soft {
        ticks_waited,
        cooldown,
        attempts,
    } = freeze
    else {
        return false;
    };
    ticks_waited >= cooldown
        && attempts < RAMP_SOFT_PROBE_MAX_ATTEMPTS
        && !tail
        && range_ok
        && !serial_mode
        && !conn_sensitive
        && reject_strikes == 0
        && alive >= allowed
        && allowed < worker_cap
        && task_probes_used < RAMP_SOFT_PROBE_TASK_BUDGET
}

/// 试探窗评估转移：返回 `(下一冻结态, 是否回滚到 pre_grow)`。
///
/// **红线**：本函数不含任何域名缓存写入分支——试探窗的 Freeze/Collapse
/// 均不记 `record_domain_conn_cap`；写缓存只存在于非试探 Collapse 臂。
fn soft_probe_eval_transition(
    verdict: RampVerdict,
    attempts: u32,
    cooldown: u32,
) -> (FreezeState, bool) {
    match verdict {
        RampVerdict::Improved => (FreezeState::Active, false),
        RampVerdict::Freeze => {
            let next_attempts = attempts.saturating_add(1);
            if next_attempts >= RAMP_SOFT_PROBE_MAX_ATTEMPTS {
                (FreezeState::Hard, true)
            } else {
                (
                    FreezeState::Soft {
                        ticks_waited: 0,
                        cooldown: cooldown.saturating_mul(2),
                        attempts: next_attempts,
                    },
                    true,
                )
            }
        }
        // 试探窗崩塌 ≠ 真 Collapse：回滚 + Hard，绝不写域名缓存。
        RampVerdict::Collapse => (FreezeState::Hard, true),
    }
}

/// 正常扩容路径收到 Freeze 裁决后的下一状态。
/// 任务软试探预算已耗尽时直接 Hard，否则进入初始 Soft 冷却。
fn freeze_verdict_next_state(task_probes_used: u32) -> FreezeState {
    if task_probes_used >= RAMP_SOFT_PROBE_TASK_BUDGET {
        FreezeState::Hard
    } else {
        FreezeState::Soft {
            ticks_waited: 0,
            cooldown: RAMP_SOFT_PROBE_COOLDOWN_TICKS,
            attempts: 0,
        }
    }
}
/// 持续劣化收缩后的冻结状态。Active 至少进入 Soft 冷却，阻止下一完整 tick
/// 立即倍增回原额度；已经处于 Soft/Hard 时说明冷却或试探期间仍在劣化，升级 Hard。
fn sustained_shrink_next_state(current: FreezeState, task_probes_used: u32) -> FreezeState {
    if matches!(current, FreezeState::Active) {
        freeze_verdict_next_state(task_probes_used)
    } else {
        FreezeState::Hard
    }
}

/// 任务尾正面学习规模：取「被接受过的规模」与「受益过的规模」之较小者，
/// 防止 Freeze 不回滚场景下跨任务棘轮抬升 hint。
fn beneficial_hint_scale(proven_scale: usize, beneficial_scale: usize) -> usize {
    proven_scale.min(beneficial_scale)
}

/// 尾部微拆分阈值：当正常拆分（`dynamic_min_split_bytes` 计算的阈值）失败时，
/// 用此极低阈值重试，避免下载尾部空闲 worker 干等最后一个慢段。
///
/// 64 KB 的段在 1 MB/s 连接上只需 64ms，TLS 1.3 握手开销（1 RTT ≈ 30ms）
/// 占比约 32%，仍有净收益。低于此值则 HTTP 请求开销反超下载本身。
///
/// 此设计是 fast-down 投机执行（Speculative Execution）的实用替代方案。
/// fast-down 用 AtomicU128 CAS 让多个 worker 竞争同一段的字节范围（零额外
/// HTTP 请求），但需要重构整个写入路径为 CAS-guarded（放弃 BufWriter、修改
/// 进度报告/DB 持久化）。尾部微拆分在 FluxDown 架构下以极小改动覆盖了 90%+
/// 的尾延迟场景：段 remaining ≥ 128KB 时拆成两半各 ≥64KB，两个 worker 各发
/// 独立 Range 请求并行完成。
///
/// **瀑布防护**：尾部微拆分仅在最大剩余分段 ≥ 2 × TAIL_MIN_SPLIT_BYTES 时才
/// 激活，确保只救援真正的"落后分段"而非均等小分段。
///
/// v1.3.0：64 KB → 512 KB。高速链路上 64 KB 只值约 10 ms，为它新开一条连接
/// （TCP+TLS+首字节 50–120 ms）是净亏；实测收尾阶段正是靠 64 KB 一路裂到
/// 60+ 段，反而把最后 23 MB 拖成 1.6 s。512 KB 在 6.7 MB/s 的单连接上约值
/// 76 ms，救援仍有正收益，又不会无限裂解。
const TAIL_MIN_SPLIT_BYTES: i64 = 512 * 1024; // 512 KB

/// 固定线程尾段慢段救援阈值：只拆明显掉队的大段，不拆均等小段。
const TAIL_RESCUE_MIN_SPLIT_BYTES: i64 = 2 * 1024 * 1024;
const TAIL_RESCUE_FRACTION_DENOM: i64 = 5;
const TAIL_RESCUE_OUTLIER_FACTOR: i64 = 4;

fn fixed_tail_rescue_min_split(
    segments: &BTreeMap<i32, LiveSegment>,
    remaining_total: i64,
    total: i64,
    normal_min_split: i64,
) -> i64 {
    if remaining_total <= 0
        || remaining_total > total / TAIL_RESCUE_FRACTION_DENOM
        || normal_min_split <= TAIL_RESCUE_MIN_SPLIT_BYTES
    {
        return normal_min_split;
    }
    let mut remaining: Vec<i64> = segments
        .values()
        .filter(|s| s.state == SegState::Active)
        .map(|s| s.remaining())
        .filter(|n| *n > 0)
        .collect();
    remaining.sort_unstable_by(|a, b| b.cmp(a));
    let Some((largest, rest)) = remaining.split_first() else {
        return normal_min_split;
    };
    let second = rest.first().copied().unwrap_or(0);
    if *largest >= TAIL_RESCUE_MIN_SPLIT_BYTES
        && *largest >= second.saturating_mul(TAIL_RESCUE_OUTLIER_FACTOR)
    {
        TAIL_RESCUE_MIN_SPLIT_BYTES
    } else {
        normal_min_split
    }
}

/// Proactive split 定时器间隔（秒）。
///
/// 定时预拆分最大 Active 段为 Pending，使下一个完成的 worker 无需在 Done
/// 处理的关键路径上计算拆分 + DB 持久化，直接从 Pending 队列取任务。
const PROACTIVE_SPLIT_INTERVAL_SECS: u64 = 1;

/// 默认 BufWriter 容量（低速/小段场景）。
const BUF_WRITER_CAPACITY_SMALL: usize = 512 * 1024; // 512 KB
/// 中等段使用 1 MB 缓冲区，减少系统调用频率。
const BUF_WRITER_CAPACITY_MEDIUM: usize = 1024 * 1024; // 1 MB
/// 大段使用 4 MB 缓冲区：NVMe 上 1 MB 一次 write 仍有可观测的系统调用占比，
/// 4 MB 把它压到噪声级；内存代价按并发段数线性增长（32 段 ≈ 128 MB，可接受）。
const BUF_WRITER_CAPACITY_LARGE: usize = 4 * 1024 * 1024; // 4 MB

/// 根据段剩余字节数动态选择 BufWriter 容量。
/// 大段使用更大的缓冲区以减少 write 系统调用频率；
/// 小段使用较小缓冲区避免内存浪费。
fn buf_writer_capacity_for_segment(remaining_bytes: i64) -> usize {
    const THRESHOLD_LARGE: i64 = 16 * 1024 * 1024; // 16 MB
    const THRESHOLD_MEDIUM: i64 = 2 * 1024 * 1024; //  2 MB
    if remaining_bytes >= THRESHOLD_LARGE {
        BUF_WRITER_CAPACITY_LARGE
    } else if remaining_bytes >= THRESHOLD_MEDIUM {
        BUF_WRITER_CAPACITY_MEDIUM
    } else {
        BUF_WRITER_CAPACITY_SMALL
    }
}

/// Return type for `build_fresh_segments`: (in-memory map, DB tuples).
type FreshSegments = (BTreeMap<i32, LiveSegment>, Vec<(i32, i64, i64)>);

/// DB save interval — matches downloader.rs.
const DB_SAVE_INTERVAL_SECS: u64 = 120;

/// Progress report interval to Dart UI.
const UI_REPORT_INTERVAL_MS: u128 = 200;

/// Retry constants for segment downloads.
///
/// 大文件下载（>1GB）最多 32 个分段并发，每个分段独立受 stall 检测。
/// 网络抖动时任何一个分段重试耗尽都会导致整个任务失败。
/// 5 次重试（含指数退避：2s/4s/8s/16s）给予充足的恢复窗口，
/// 总容忍时间从 ~36s 提升到 ~80s，大幅降低大文件下载因瞬时网络问题而中断的概率。
const MAX_RETRIES: u32 = 5;
const RETRY_BASE_DELAY: Duration = Duration::from_secs(2);

/// 多 CDN 钉定节点租约的段内重试预算（收紧版 MAX_RETRIES）。
///
/// SYS 单节点时段内重试是唯一自愈手段，值得 5 次 × 指数退避（~80s）的耐心；
/// 钉定节点死亡时同样耐心意味着 ~30s×3 次才被踢——架空快速故障切换
///（#127 主诉求之一）。钉定租约上抛廉价：coordinator 立即回收段重派，
/// 下一次租借自然落到健康节点，故只留一次带短退避的就地重试（吸收单次
/// 网络抖动），失败即上抛交给节点池切换。
const PINNED_NODE_MAX_RETRIES: u32 = 2;

/// 单个 chunk 的读取超时（stall detection）。如果超过此时间没有收到任何数据，
/// 视为连接停滞，返回错误触发 retry 机制（断开旧连接，用 Range 请求从断点续传）。
/// 5 秒足够容忍正常的 CDN 抖动，又能快速从真正卡死的连接中恢复。
/// 这解决了大文件下载到 98%+ 时 TCP 连接卡死、速度趋近 0 的问题。
const CHUNK_STALL_TIMEOUT: Duration = Duration::from_secs(5);
/// 钉定 CDN 节点单流停滞阈值：多节点池可在秒级切换，不能像单流那样等 5 秒。
const PINNED_CHUNK_STALL_TIMEOUT: Duration = Duration::from_secs(2);
/// 钉定节点从发请求到收到响应头的上限；无此上限时 CDN 对二轮连接限流会
/// 让 worker 在 `req.send()` 里卡十几秒，低速检测根本没有机会启动。
const PINNED_RESPONSE_HEADER_TIMEOUT: Duration = Duration::from_millis(2500);
/// 钉定节点的低速回收窗与下限。实测快节点每流约 9~11 MB/s；若某钉定连接
/// 在窗口内长期只有探测基线的零头（下限由 [`crate::cdn::NodeLease::slow_floor_bps`]
/// 按节点探测单流速率导出，健康节点约 1.5~2 MB/s），应让协调器立即换节点，
/// 而不是把它拖到文件尾部。窗口 1.2s 让同网段成对退化在 2~3s 内被识别并切走。
const PINNED_SLOW_WINDOW: Duration = Duration::from_millis(1200);
/// 租约没有给出有效下限时的兜底值（0.8 MB/s，旧行为）。
const PINNED_SLOW_FLOOR_FALLBACK_BPS: f64 = 800_000.0;

/// 配额型端点（发生过开放式首段吸收合并 → 新连接必被拒，重连 = 判死任务）的
/// 停滞容忍。对这类唯一存活流，掐流的代价是无限大，宁可多等也不轻易断开。
/// 取值对齐 aria2 的读超时默认值（`--timeout`，OptionHandlerFactory.cc 定义
/// 60s；aria2 甚至默认禁用低速断开 `--lowest-speed-limit=0`）。普通服务器仍用
/// 上方 5s 快速回收死连接——重连廉价，且我们的尾段抢救依赖快速回收。
const CHUNK_STALL_TIMEOUT_HOSTILE: Duration = Duration::from_secs(60);

/// fdatasync 合并闸的最小间隔：全局每 2s 至多触发一次整盘 fdatasync。
///
/// 取值略小于 [`DB_SAVE_INTERVAL_SECS`]（3s），确保每个落库周期内仍有一次新鲜
/// fsync 覆盖，同时把 64 段各自每 3s 的冗余整盘 fsync 合并为全局约每 2–3s 一次。
///
/// 【PERF-FIX-1】此常量现在只用于**覆盖式** fsync（段完成路径，罕见）；
/// 周期落库路径的 fsync 已改为后台任务驱动（见 [`FileSyncGate`] 文档）。
const MIN_SYNC_GAP: Duration = Duration::from_secs(2);

/// 后台刷盘周期（秒）：后台 fdatasync 任务的执行间隔。
///
/// 取值略小于落库周期，保证每个落库周期内至少有一次后台 fsync 可供 worker
/// 认领（否则 durable 水位长期推不动，DB 偏移滞后于真实进度）。
const BACKGROUND_SYNC_INTERVAL_SECS: u64 = 2;

/// 覆盖式 fdatasync 的最小间隔（毫秒）——段完成路径的合并刷写窗。
///
/// 段完成路径必须拿到一次【起始时刻 >= 自身快照时刻】的 fdatasync，才能把
/// 段完成态写进 DB（BUG-COORD-FSYNC 不变式）。旧实现让每个完成者亲自 fsync：
/// 收尾阶段 N 个段几乎同时完成时，N 次整盘 FlushFileBuffers 首尾相接——Windows
/// 上每次都要把该文件的全部脏页推出，并与其它 worker 的 WriteFile 争用同一文件
/// 的缓存锁。实测（932MB / 32 段 / 链路满速约 156MB/s 的真实 CDN）：
///   旧路径：16 连接 146MB/s 起步，扩到 32 连接后窗口跌到 16.8MB/s
///           （write 相位占 46%），ramp 误判为服务器惩罚并回滚 32 -> 16；
///   诊断开关 LUNATH_DL_NO_FSYNC=1：同一链路全程 156~159MB/s、write 相位 2%、
///           再无中途停顿与误回滚。
/// 现在完成者只把快照登记给后台刷盘器并等待其覆盖，两次整盘刷写之间至少间隔
/// 本值，同一合并窗内的 N 个并发完成被折叠为 1 次刷写。
const SYNC_COALESCE_GAP_MS: u64 = 800;

/// 段完成（紧急）票据的最小合并窗（毫秒）。
///
/// 完成者必须等这次覆盖式 fsync 才能落库并去接下一段，等待时间直接变成
/// worker 空闲。尾部剩余字节被拆成许多小段、32 个 worker 分两三波吃完，
/// 常规 800ms 窗会让每波都白等近一个窗（实测尾部 55MB 花了约 2s）。
/// 紧急窗缩短到 250ms：同一波内几乎同时完成的段仍会被合并成 1 次刷写，
/// 而等待上限降到 1/3。
const SYNC_URGENT_GAP_MS: u64 = 80;

/// 覆盖式刷盘等待上限：超过则退回调用方亲自 fsync——绝不无限等待后台任务
/// （后台任务被取消、句柄失效或磁盘卡死时仍要保持正确性与前进性）。
const SYNC_COVER_WAIT: Duration = Duration::from_secs(6);

/// 本地写盘停顿事件的判定阈值（毫秒）。
///
/// 单次 write/flush 超过该时长即记一次全局停顿事件；ramp tick 若发现本窗口
/// 有停顿事件，就拒绝把吞吐下降归因于服务器（不回滚、不收缩）——本地磁盘
/// 写回/杀毒/备份造成的 IO 阻塞与「服务器按连接掐流」在窗口吞吐上无法区分，
/// 但前者绝不能触发降并发（越降越慢，正是用户实测到的退化路径）。
const IO_STALL_THRESHOLD_MS: u128 = 150;

/// 本进程内「单次磁盘写/刷超过 IO_STALL_THRESHOLD_MS」的累计次数。
///
/// 由 worker 的写路径在发现慢 IO 时自增，coordinator 的 ramp tick 逐窗读取
/// 增量，作为「本窗口吞吐下降是否可归因于本地 IO」的确凿证据。
static IO_STALL_EVENTS: AtomicU64 = AtomicU64::new(0);

/// 记录一次本地写盘停顿事件（worker 写路径调用）。
fn record_io_stall_event() {
    IO_STALL_EVENTS.fetch_add(1, Ordering::Relaxed);
}

/// 读取累计停顿事件数（coordinator 逐窗取增量）。
fn io_stall_events() -> u64 {
    IO_STALL_EVENTS.load(Ordering::Relaxed)
}

/// 全局（单文件级）fdatasync 合并闸。
///
/// `fdatasync(fd)` 刷的是【整个文件 inode】的脏页，与调用它的具体 fd 无关。多段
/// 下载中每个 worker 各持一个指向同一文件的 fd，若各自周期性 fsync，则文件会被
/// 重复整盘刷写（N 段 → 每周期 N 次）。本闸把并发的 fsync 请求合并为全局每
/// [`MIN_SYNC_GAP`] 至多一次。
///
/// # 正确性契约
///
/// [`FileSyncGate::sync_if_stale`] 返回一次【已完成】fdatasync 的**起始时刻** `S`。
/// fdatasync 保证刷入所有在其【起始】前发起的写入，故凡在 `S` 之前完成的写入
/// （其字节此刻已在 OS 页缓存）此刻均已持久化到磁盘。调用方须先 `file.flush()`
/// 把自己的 BufWriter 落入页缓存、记下快照时刻 `snap_t`，**仅当** `S >= snap_t`
/// 时才把该快照偏移写入 DB，从而维持 "DB 偏移 <= 已持久化字节" 不变式
/// （BUG-COORD-FSYNC）。因判据用 fsync 的【起始】而非完成时刻，即便复用他段触发
/// 的 fsync，也绝不会信任一次早于自身 flush 的 fsync（Windows 共享文件缓存同理）。
#[derive(Clone)]
struct FileSyncGate {
    inner: Arc<StdMutex<GateState>>,
    notify: Arc<Notify>,
    /// 后台刷盘器的待刷队列与已发布水位（PERF-FIX-1）。
    flusher: Arc<FlusherState>,
}

struct GateState {
    /// 是否有一次 fdatasync 正在进行（串行化并发请求，避免重复整盘刷）。
    syncing: bool,
    /// 最近一次【已完成】fdatasync 的起始时刻；None 表示尚无任何 fsync。
    last_completed_start: Option<Instant>,
}

/// 后台刷盘器的共享状态（PERF-FIX-1）。
///
/// 周期 fsync 不再发生在 worker 的写循环里——它把【整个文件 inode】的脏页
/// 落盘（fdatasync 与调用它的 fd 无关），期间 worker 既不读 socket（TCP 接收
/// 窗口耗尽 → 服务器停发），其写入又被磁盘带宽挤住 → 全部 worker 一起变慢。
/// 实测（16 段、峰值 150MB/s 的链路）：worker 内 fsync 时引擎 3 秒后塌到
/// 0.1MB/s；改成后台刷盘后全程稳定在 144MB/s。
///
/// 现在：worker 只把自己的快照登记进来（非阻塞），后台任务按周期统一 fsync，
/// 并把「已被覆盖的水位」发布回来供 worker 写 DB 时认领。
struct FlusherState {
    /// 待刷盘快照队列：(句柄, 快照时刻, 快照偏移)。
    queue: StdMutex<Vec<SyncTicket>>,
    /// 已发布的已持久化水位：文件标识 → 该文件已落盘的偏移。
    published: StdMutex<HashMap<u64, i64>>,
    /// 通知后台任务有新快照。
    wake: Notify,
}

/// 目标文件的稳定标识（用于后台刷盘器区分不同任务的水位）。
///
/// 用路径的稳定哈希而非 inode 编号：Windows 上 inode 语义与 Unix 不同，
/// 且同一任务在 resume 时会重新打开文件——路径才是跨生命周期稳定的标识。
fn file_identity(path: &Path) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    path.to_string_lossy().to_lowercase().hash(&mut h);
    h.finish()
}

/// 一张待刷盘票据。
struct SyncTicket {
    /// 文件标识（区分不同任务的目标文件）。
    file_id: u64,
    /// 快照时刻（该次 flush 完成、字节已进入页缓存的时刻）。
    snap_t: Instant,
    /// 该时刻前已写入的偏移。
    offset: i64,
    /// 目标文件路径——后台任务自行打开句柄做 fdatasync。
    ///
    /// fdatasync 刷的是【整个 inode】的脏页，与调用它的 fd 无关，因此
    /// 后台任务用一个**独立打开**的句柄即可把 worker 写入页缓存的字节刷盘，
    /// 无需共享 worker 的 BufWriter（tokio 的 File 不实现 Clone）。
    path: PathBuf,
    /// 紧急票据：段完成者在等这次覆盖才能落库继续接活，用更短的合并窗
    /// （[`SYNC_URGENT_GAP_MS`]）；周期落库水位用常规合并窗
    /// （[`SYNC_COALESCE_GAP_MS`]）。
    urgent: bool,
}

impl FileSyncGate {
    fn new() -> Self {
        let gate = Self {
            inner: Arc::new(StdMutex::new(GateState {
                syncing: false,
                last_completed_start: None,
            })),
            notify: Arc::new(Notify::new()),
            flusher: Arc::new(FlusherState {
                queue: StdMutex::new(Vec::new()),
                published: StdMutex::new(HashMap::new()),
                wake: Notify::new(),
            }),
        };
        gate.spawn_background_flusher();
        gate
    }

    /// 启动后台 fdatasync 任务（PERF-FIX-1）。
    ///
    /// 任务生命周期跟随 `FlusherState`：所有 worker 退出后队列不再有新增票据，
    /// 任务在下一轮醒来时发现无活跃票据即退出（不留常驻线程）。
    fn spawn_background_flusher(&self) {
        let flusher = Arc::clone(&self.flusher);
        // 合并闸共享状态：后台刷盘成功后把本次刷写的【起始时刻】登记进去，
        // 等待覆盖式 fsync 的段完成者据此复用（见 SYNC_COALESCE_GAP_MS）。
        let gate_state = Arc::clone(&self.inner);
        let notify = Arc::clone(&self.notify);
        tokio::spawn(async move {
            let mut ticker =
                tokio::time::interval(Duration::from_secs(BACKGROUND_SYNC_INTERVAL_SECS));
            ticker.tick().await; // 消费立即触发的第一次 tick
            // 上一次后台整盘 fdatasync 的起始时刻：两次之间强制间隔
            // SYNC_COALESCE_GAP_MS，把「段完成风暴」（N 个完成者首尾相接要求
            // 覆盖式 fsync）折叠为每个合并窗至多一次刷写。
            let mut last_start: Option<Instant> = None;
            loop {
                // 有票据立刻醒来（段完成者正在等待覆盖），否则按周期兜底刷写。
                tokio::select! {
                    biased;
                    () = flusher.wake.notified() => {}
                    _ = ticker.tick() => {}
                }
                // 合并窗：期间到达的票据由本轮刷写统一覆盖（fsync 覆盖其起始
                // 时刻之前的全部写入），故完成者只需等待、无需各自触发整盘刷写。
                // 有段完成票据在等时用更短的紧急窗（见 SYNC_URGENT_GAP_MS）。
                if let Some(prev) = last_start {
                    let urgent_pending = {
                        let q = flusher.queue.lock().unwrap_or_else(|e| e.into_inner());
                        q.iter().any(|t| t.urgent)
                    };
                    let gap_ms = if urgent_pending {
                        SYNC_URGENT_GAP_MS
                    } else {
                        SYNC_COALESCE_GAP_MS
                    };
                    let gap = Duration::from_millis(gap_ms);
                    let elapsed = prev.elapsed();
                    if elapsed < gap {
                        tokio::time::sleep(gap - elapsed).await;
                    }
                }
                // 取出本轮的全部票据（同文件只保留最新的一张）。
                let tickets = {
                    let mut q = flusher.queue.lock().unwrap_or_else(|e| e.into_inner());
                    std::mem::take(&mut *q)
                };
                if tickets.is_empty() {
                    continue;
                }
                // 同文件只刷最新的那张：较早的快照必然也被覆盖（fsync 覆盖
                // 起始时刻之前的全部写入）。
                let mut latest: HashMap<u64, SyncTicket> = HashMap::new();
                for t in tickets {
                    let replace = match latest.get(&t.file_id) {
                        Some(prev) => t.snap_t >= prev.snap_t,
                        None => true,
                    };
                    if replace {
                        latest.insert(t.file_id, t);
                    }
                }
                for (file_id, ticket) in latest {
                    // 后台任务自行打开句柄（fdatasync 刷整个 inode，与 fd 无关）。
                    // 用 spawn_blocking 包裹同步的 File::sync_data，避免占用异步
                    // 运行时线程——后台刷盘不该拖慢同进程的其它 IO。
                    let path = ticket.path.clone();
                    // my_start 取在 fdatasync 之前：它是覆盖判据的时刻锚点，
                    // 契约要求它对等待者返回的 S 满足 S >= 等待者的 snap_t。
                    let my_start = Instant::now();
                    let res = tokio::task::spawn_blocking(move || -> std::io::Result<()> {
                        let f = std::fs::OpenOptions::new().write(true).open(&path)?;
                        f.sync_data()
                    })
                    .await;
                    match res {
                        Ok(Ok(())) => {
                            // 关键：把本次刷写的起始时刻登记进合并闸并唤醒等待者。
                            // 等待覆盖式 fsync 的段完成者据此复用——它们等待的是
                            // 「某次起始时刻晚于自身快照的 fsync」，本轮刷写恰好满足。
                            {
                                let mut st = gate_state.lock().unwrap_or_else(|e| e.into_inner());
                                st.last_completed_start = Some(my_start);
                            }
                            notify.notify_waiters();
                            let mut p = flusher.published.lock().unwrap_or_else(|e| e.into_inner());
                            let e = p.entry(file_id).or_insert(0);
                            // 水位只增不减：只认领已被覆盖的偏移。
                            if ticket.offset > *e {
                                *e = ticket.offset;
                            }
                        }
                        Ok(Err(e)) => {
                            log_info!("[sync-bg] 后台 fdatasync 失败: {e}");
                        }
                        Err(e) => {
                            log_info!("[sync-bg] 后台 fdatasync 任务异常: {e}");
                        }
                    }
                    last_start = Some(my_start);
                }
            }
        });
    }

    /// 登记一次待刷盘快照（非阻塞）并返回当前【已发布】的持久化水位。
    ///
    /// worker 在周期落库路径上调用：把自己的快照交给后台刷盘器，然后读取
    /// 「已被某次 fsync 覆盖」的偏移——**不在 fsync 上等待**。
    ///
    /// 【正确性】返回的水位只包含【确实被 fsync 覆盖】的偏移：
    /// 后台任务登记水位的前提是那次 fsync 成功，且快照时刻早于 fsync 起始时刻。
    /// 因此用它写 DB 依然满足「DB 偏移 <= 已持久化字节」。
    fn register_snapshot(&self, file_id: u64, path: &Path, snap_t: Instant, offset: i64) -> i64 {
        {
            let mut q = self.flusher.queue.lock().unwrap_or_else(|e| e.into_inner());
            // 队列只保留每文件最新的一张，避免无界增长。
            q.retain(|t| t.file_id != file_id);
            q.push(SyncTicket {
                file_id,
                snap_t,
                offset,
                path: path.to_path_buf(),
                urgent: false,
            });
        }
        self.flusher.wake.notify_one();
        self.published_offset(file_id)
    }

    /// 读取某文件当前【已发布】的持久化水位（已被 fsync 覆盖的最大偏移）。
    fn published_offset(&self, file_id: u64) -> i64 {
        self.flusher
            .published
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&file_id)
            .copied()
            .unwrap_or(0)
    }

    /// 合并式 fdatasync：若距上次【已完成】fsync 起始不足 [`MIN_SYNC_GAP`] 则跳过、
    /// 复用其结果；否则（且无并发 fsync 在跑时）由本调用执行一次整盘 fdatasync。
    /// 返回一次已完成 fsync 的**起始时刻**（见类型级正确性契约）。
    async fn sync_if_stale(&self, file: &tokio::fs::File) -> std::io::Result<Instant> {
        // 诊断开关：LUNATH_DL_NO_FSYNC=1 时完全跳过周期 fdatasync（仅用于定位
        // 「整盘 fdatasync 是否是吞吐瓶颈」，生产路径永不开启）。
        if std::env::var("LUNATH_DL_NO_FSYNC").is_ok() {
            return Ok(Instant::now());
        }
        loop {
            // 决策阶段：持锁判断，绝不跨 .await 持锁。
            let do_sync = {
                let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                match st.last_completed_start {
                    // 距最近一次已完成 fsync 起始不足 MIN_SYNC_GAP → 复用，跳过本次。
                    Some(s) if s.elapsed() < MIN_SYNC_GAP => return Ok(s),
                    // 无新鲜 fsync，但已有一次在进行 → 等待其完成后重判。
                    _ if st.syncing => false,
                    // 无新鲜 fsync 且无在途 → 由本调用执行。
                    _ => {
                        st.syncing = true;
                        true
                    }
                }
            };

            if do_sync {
                // my_start 记于 fdatasync 之前：它是"覆盖判据"的时刻锚点。
                let my_start = Instant::now();
                let res = file.sync_data().await;
                {
                    let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    st.syncing = false;
                    if res.is_ok() {
                        st.last_completed_start = Some(my_start);
                    }
                }
                self.notify.notify_waiters();
                res?;
                return Ok(my_start);
            }

            // 等待在途 fsync 完成后重判。带 50ms 兜底以规避 notify TOCTOU（与
            // speed_limiter 相同处理）：notify_waiters 只唤醒已注册者，若通知在
            // 注册前触发会丢失，超时确保下一轮必然重判，绝不永久阻塞。
            tokio::select! {
                biased;
                () = self.notify.notified() => {}
                () = tokio::time::sleep(Duration::from_millis(50)) => {}
            }
        }
    }

    /// 若已有一次【起始时刻 >= snap_t】的已完成 fdatasync，返回其起始时刻。
    ///
    /// 这是合并闸的正确性核心：fdatasync 保证刷入其【起始】之前发起的全部写入，
    /// 故 S >= snap_t 即已覆盖调用方在 snap_t 之前 flush 进页缓存的全部字节。
    fn completed_start_covering(&self, snap_t: Instant) -> Option<Instant> {
        let st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match st.last_completed_start {
            Some(s) if s >= snap_t => Some(s),
            _ => None,
        }
    }

    /// 段完成路径的覆盖式 fdatasync（合并版）。
    ///
    /// 契约与 [`Self::sync_covering`] 完全一致（返回的已完成 fsync 起始时刻
    /// 恒 >= snap_t），但**不亲自发起整盘刷写**：把快照登记给后台合并刷盘器后
    /// 等待其覆盖。N 个段在同一合并窗内完成时只产生 1 次整盘 fdatasync，而旧
    /// 路径是 N 次首尾相接的整盘刷写（见 [`SYNC_COALESCE_GAP_MS`] 的实测数据）。
    ///
    /// 后台超过 [`SYNC_COVER_WAIT`] 仍未覆盖（任务被取消 / 句柄失效 / 磁盘卡死）
    /// 时回退为亲自 fsync，保证永不无限等待、持久化语义不降级。
    #[allow(dead_code)]
    async fn sync_covering_coalesced(
        &self,
        file: &tokio::fs::File,
        file_id: u64,
        path: &Path,
        snap_t: Instant,
        offset: i64,
    ) -> std::io::Result<Instant> {
        // 诊断开关：见 sync_if_stale 的说明。
        if std::env::var("LUNATH_DL_NO_FSYNC").is_ok() {
            return Ok(Instant::now());
        }
        // 1) 已有覆盖 snap_t 的完成 fsync → 直接复用（与 sync_covering 同判据）。
        if let Some(s) = self.completed_start_covering(snap_t) {
            return Ok(s);
        }
        // 2) 登记合并票据（同文件只保留最新一张）并等待后台覆盖。
        {
            let mut q = self.flusher.queue.lock().unwrap_or_else(|e| e.into_inner());
            q.retain(|t| t.file_id != file_id);
            q.push(SyncTicket {
                file_id,
                snap_t,
                offset,
                path: path.to_path_buf(),
                // 段完成：worker 正在等这次覆盖，走紧急合并窗。
                urgent: true,
            });
        }
        self.flusher.wake.notify_one();
        let deadline = Instant::now() + SYNC_COVER_WAIT;
        loop {
            if let Some(s) = self.completed_start_covering(snap_t) {
                return Ok(s);
            }
            if Instant::now() >= deadline {
                break;
            }
            // 50ms 兜底以规避 notify TOCTOU（与 sync_if_stale 相同处理）。
            tokio::select! {
                biased;
                () = self.notify.notified() => {}
                () = tokio::time::sleep(Duration::from_millis(50)) => {}
            }
        }
        // 3) 兜底：后台未能及时覆盖 → 亲自执行一次覆盖式 fsync（语义与旧路径相同）。
        self.sync_covering(file, snap_t).await
    }
    /// 覆盖式 fdatasync：返回的已完成 fdatasync 起始时刻 `S` **必须 ≥ `snap_t`**，
    /// 从而覆盖 `snap_t` 前完成的全部写入（其字节在调用前已落入 OS 页缓存）。
    ///
    /// # 正确性契约
    ///
    /// 调用方须先 `file.flush()` 把自己的 BufWriter 落入页缓存，再记下快照时刻
    /// `snap_t`，然后调用本方法。返回的 `S` 满足 `S >= snap_t`，故凡在 `snap_t`
    /// 之前完成的写入均已被该次（或之后的）fdatasync 持久化——调用方据此才可把
    /// 对应偏移写入 DB，维持 "DB 偏移 <= 已持久化字节" 不变式（BUG-COORD-FSYNC）。
    ///
    /// # 与 [`Self::sync_if_stale`] 的差异
    ///
    /// 本方法**无视** [`MIN_SYNC_GAP`]：只要 `last_completed_start` 尚不存在或
    /// `< snap_t`，就必须亲自执行一次新的 fdatasync（或等待在途完成后重判）。
    /// 周期落库路径继续用 `sync_if_stale` 合并刷写；段完成等需要强一致覆盖的
    /// 路径用本方法。
    ///
    /// 并发完成者天然合并到同一次覆盖 fsync：若已有在途 sync，等待其结束后
    /// 重判；若其 `last_completed_start >= snap_t` 则直接复用，无需再刷。
    async fn sync_covering(
        &self,
        file: &tokio::fs::File,
        snap_t: Instant,
    ) -> std::io::Result<Instant> {
        // 诊断开关：见 sync_if_stale 的说明。
        if std::env::var("LUNATH_DL_NO_FSYNC").is_ok() {
            return Ok(Instant::now());
        }
        loop {
            // 决策阶段：持锁判断，绝不跨 .await 持锁。
            let do_sync = {
                let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                match st.last_completed_start {
                    // 已有覆盖 snap_t 的完成 fsync → 直接复用。
                    Some(s) if s >= snap_t => return Ok(s),
                    // 尚未覆盖，但已有一次在进行 → 等待其完成后重判。
                    _ if st.syncing => false,
                    // 尚未覆盖且无在途 → 无视 MIN_SYNC_GAP，由本调用执行。
                    _ => {
                        st.syncing = true;
                        true
                    }
                }
            };

            if do_sync {
                // my_start 记于 fdatasync 之前：它是"覆盖判据"的时刻锚点。
                // 调用契约保证 snap_t 取于本方法之前，故 my_start >= snap_t。
                let my_start = Instant::now();
                let res = file.sync_data().await;
                {
                    let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                    st.syncing = false;
                    if res.is_ok() {
                        st.last_completed_start = Some(my_start);
                    }
                }
                self.notify.notify_waiters();
                res?;
                return Ok(my_start);
            }

            // 等待在途 fsync 完成后重判。带 50ms 兜底以规避 notify TOCTOU
            // （与 sync_if_stale / speed_limiter 相同处理）。
            tokio::select! {
                biased;
                () = self.notify.notified() => {}
                () = tokio::time::sleep(Duration::from_millis(50)) => {}
            }
        }
    }
}

/// 抽干 worker 侧 durable 进度表，对照 coordinator 权威 `segments` 过滤后供批量落库。
///
/// - 未知 `seg_index` 或已 `Completed` 的条目丢弃（完成写由 worker 覆盖 fsync 后立即落库，
///   不走批量通道；Completed 后 dual-write 无意义且可能用旧水位回退）。
/// - 值钳制到 `seg.size()`，防止拆分收窄后的越界水位。
fn take_durable_progress_rows(
    durable_progress: &StdMutex<HashMap<i32, i64>>,
    segments: &BTreeMap<i32, LiveSegment>,
) -> Vec<(i32, i64, i64)> {
    let pending = {
        let mut guard = durable_progress.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *guard)
    };
    let mut rows = Vec::with_capacity(pending.len());
    for (idx, bytes) in pending {
        let Some(seg) = segments.get(&idx) else {
            continue;
        };
        if seg.state == SegState::Completed {
            continue;
        }
        // (segment_index, downloaded_bytes, start_byte)——start_byte 供批量 WHERE 守卫。
        rows.push((idx, bytes.min(seg.size()).max(0), seg.start_byte));
    }
    rows
}

// ---------------------------------------------------------------------------
// Segment state
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SegState {
    /// Segment exists but no worker is downloading it yet.
    Pending,
    /// A worker is actively downloading this segment.
    Active,
    /// Segment has been fully downloaded.
    Completed,
}

#[derive(Debug, Clone)]
struct LiveSegment {
    index: i32,
    start_byte: i64,
    end_byte: i64,
    /// Bytes downloaded within this segment (relative to start_byte).
    downloaded_bytes: i64,
    state: SegState,
}

impl LiveSegment {
    /// Total size of this segment in bytes.
    fn size(&self) -> i64 {
        (self.end_byte - self.start_byte + 1).max(0)
    }

    /// Remaining bytes to download in this segment.
    fn remaining(&self) -> i64 {
        (self.size() - self.downloaded_bytes).max(0)
    }

    /// Whether this segment has been fully downloaded.
    #[cfg(test)]
    fn is_complete(&self) -> bool {
        self.downloaded_bytes >= self.size()
    }
}

// ---------------------------------------------------------------------------
// Worker ↔ Coordinator messages
// ---------------------------------------------------------------------------

/// Sent by a worker to the coordinator when its segment finishes or fails.
enum WorkerEvent {
    /// Segment completed successfully.
    Done {
        worker_id: usize,
        seg_index: i32,
        downloaded_bytes: i64,
    },
    /// Segment failed after all retries.
    Failed {
        #[allow(dead_code)]
        worker_id: usize,
        seg_index: i32,
        error: DownloadError,
    },
    /// hint 模式首连接的 Range 能力裁决（每任务恰好一次，见
    /// [`RANGE_VERDICT_UNKNOWN`]）。`supports_range == false` 时 coordinator
    /// 必须立即把 Pending 段吸收进开放式首段（不能等 ramp tick——LAN 上首段
    /// 预算可能在 2s 内跑完，Done 后就没有活流可吸收了）。
    RangeVerdict { supports_range: bool },
    /// open-ended 首段首响应通过校验，机队可立即释放，不必等下一个 ramp tick。
    /// 仅在 `assignment.open_ended` 且本 worker 尚未发过时发送一次。
    OpenEndedEstablished,
}

/// Sent by the coordinator to a worker to assign work.
struct WorkerAssignment {
    seg_index: i32,
    seg_start: i64,
    actual_start: i64,
    seg_end: i64,
    /// 开放式首段：Range 头用 `bytes={actual_start}-`（不带终点），服务器把
    /// 响应流一直送到文件末尾，worker 按共享 seg_states 的 end_byte 预算截断。
    /// 仅从字节 0 起始的初始派工置 true——配额型端点（fnOS multiple-download
    /// 的 token 请求次数配额）拒绝其余连接时，coordinator 可把右侧 Pending 段
    /// 并入本段，复用这条已建立的流下完整个文件，无需任何新请求。
    open_ended: bool,
    /// hint 模式（Range 未经验证）的首连接：完全不带 Range/If-Range 头的
    /// plain GET。仅与 `open_ended` 同真（从字节 0 起的初始派工）；响应 200
    /// 走与开放式 200 相同的"直接采用 + 预算截断"路径。
    no_range: bool,
}

/// Result of `find_next_work`: an assignment plus optionally the index of the
/// parent segment that was shrunk by a split (for targeted DB persistence).
struct NextWork {
    assignment: WorkerAssignment,
    /// If this work came from an in-half split, this is the index of the
    /// segment that was shrunk.  `None` when reusing an existing Pending segment.
    split_parent: Option<i32>,
}

/// 子范围下载的任务级上报映射（轨对等「一任务多资源」场景）。
///
/// coordinator 内部【始终】以本资源相对坐标工作——段行、Range 头、扩容、
/// 完整性校验全部不变；仅在两个发射边界（`ProgressUpdate`、`SegmentSplit`）
/// 把坐标平移进任务空间，并按 `owns_task_total` 抑制任务级 `tasks.total_bytes`
/// 写入（子范围时由宿主统一校准）。HTTP 整任务路径用
/// [`ReportScope::whole_task`]，行为逐字节不变。
#[derive(Clone, Copy)]
pub struct ReportScope {
    /// 任务坐标偏移（= 前序资源已占字节）。ProgressUpdate.downloaded_bytes
    /// 与快照/拆分事件的字节区间都加上它。
    pub base: i64,
    /// ProgressUpdate.total_bytes 的覆盖值（>0 生效；0 = 报 planned_total）。
    pub total_override: i64,
    /// 是否允许写 tasks.total_bytes（整任务 true；子范围 false，防止单资源
    /// 长度覆盖任务级总量）。
    pub owns_task_total: bool,
    /// 本资源 `total_bytes` 为权威值（来自 206 Content-Range 分母等强证据）：
    /// resume 漂移吸附与 Content-Range 扩容检查采【零容差】。防止段行被
    /// 「另一轨/另一画质」的近长残留在 1%/1MiB 容差窗口内错认——那会静默
    /// 截断尾部或错拼两种版本的字节。整任务 probe 路径保持既有容差。
    pub strict_total: bool,
}

impl ReportScope {
    /// 整任务下载（HTTP 单资源路径）：零偏移、不覆盖总量、拥有任务级写入。
    #[must_use]
    pub fn whole_task() -> Self {
        Self {
            base: 0,
            total_override: 0,
            owns_task_total: true,
            strict_total: false,
        }
    }

    /// 把本资源相对的分段快照映射进任务坐标：区间 +base；base>0 时前插一个
    /// 覆盖 [0, base) 的 100% 前缀段（index=-1 哨兵；真实段索引不动，保持
    /// SegmentSplit 事件与快照的索引精确关联）。
    fn map_snapshot(&self, mut snapshot: Vec<SegmentProgressInfo>) -> Vec<SegmentProgressInfo> {
        if self.base <= 0 {
            return snapshot;
        }
        for s in &mut snapshot {
            s.start_byte += self.base;
            s.end_byte += self.base;
        }
        snapshot.insert(
            0,
            SegmentProgressInfo {
                index: -1,
                start_byte: 0,
                end_byte: self.base - 1,
                downloaded_bytes: self.base,
            },
        );
        snapshot
    }
}

/// 进程级「按 host 统计活动下载任务」表，用于同源并发公平预算。
///
/// 同一站点 / 同一 CDN 出口对超过约 26 条并发连接会在中途降速（见
/// [`FIXED_STABLE_CONNS`]）。两个同源任务各开 26 条就会踩线，因此把
/// 稳定上限按该 host 当前的活动任务数平分：只有本任务时保持原额度，
/// 多任务时每任务 floor(26 / N) 条。额度只影响新 worker 的补充，进行中的
/// 连接绝不打断——多余 worker 在完成当前段后自然退休。
static HOST_ACTIVE_TASKS: OnceLock<StdMutex<HashMap<String, HashSet<String>>>> = OnceLock::new();

fn host_active_tasks() -> &'static StdMutex<HashMap<String, HashSet<String>>> {
    HOST_ACTIVE_TASKS.get_or_init(|| StdMutex::new(HashMap::new()))
}

/// 活动任务登记守卫：构造即注册，Drop 即注销（覆盖所有提前 return / 取消路径）。
struct HostShareGuard {
    host: Option<String>,
    task_id: String,
}

impl HostShareGuard {
    fn register(url: &str, task_id: &str) -> Self {
        let host = extract_host(url);
        if let Some(h) = &host
            && let Ok(mut map) = host_active_tasks().lock()
        {
            map.entry(h.clone())
                .or_default()
                .insert(task_id.to_string());
        }
        Self {
            host,
            task_id: task_id.to_string(),
        }
    }
}

impl Drop for HostShareGuard {
    fn drop(&mut self) {
        let Some(host) = &self.host else {
            return;
        };
        if let Ok(mut map) = host_active_tasks().lock()
            && let Some(tasks) = map.get_mut(host)
        {
            tasks.remove(&self.task_id);
            if tasks.is_empty() {
                map.remove(host);
            }
        }
    }
}

/// 同 host 活动任务数 >1 时返回每任务额度；只有本任务时返回 None（保持原行为）。
fn host_share_limit(host: Option<&str>) -> Option<usize> {
    let host = host?;
    let map = host_active_tasks().lock().ok()?;
    let n = map.get(host).map_or(0, |s| s.len());
    if n <= 1 {
        return None;
    }
    Some((fixed_stable_conns() as usize / n).max(1))
}

/// 本次 coordinator generation 中仍在读取 body 的已验证响应数。
///
/// `total_downloaded` 与 Completed 段都包含恢复前的历史进度，不能证明“当前这批
/// 连接里仍有请求成功”。域名连接上限只有在 403/429 与另一个已通过 Range、
/// validator、大小和编码校验的存活响应并存时才可学习。
#[derive(Default)]
struct GenerationEvidence {
    active_responses: AtomicI64,
}

impl GenerationEvidence {
    fn has_active_response(&self) -> bool {
        self.active_responses.load(Ordering::Relaxed) > 0
    }

    fn can_learn_conn_cap(&self, server_rejection: bool) -> bool {
        server_rejection && self.has_active_response()
    }

    fn response_started(&self) -> ActiveResponseGuard<'_> {
        self.active_responses.fetch_add(1, Ordering::Relaxed);
        ActiveResponseGuard {
            counter: &self.active_responses,
        }
    }
}

struct ActiveResponseGuard<'a> {
    counter: &'a AtomicI64,
}

impl Drop for ActiveResponseGuard<'_> {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::Relaxed);
    }
}

/// spawn_worker 所需共享句柄的集合，支持事件循环中途（ramp-up 扩容）动态增开
/// worker——启动时与扩容时走完全相同的 spawn 路径，避免两处参数漂移。
///
/// 注意：持有一个 `event_tx` clone 意味着 worker 事件 channel 在整个事件循环
/// 期间不会因"所有 worker 退出"而关闭（`event_rx.recv()` 的 `None` 分支变为
/// 防御性代码）。所有退出路径均由显式条件覆盖：all_done / cancel / 致命错误
/// break / 串行模式的 any_alive 检查。
struct WorkerSpawnCtx {
    event_tx: mpsc::Sender<WorkerEvent>,
    task_id: String,
    url: String,
    dest: PathBuf,
    use_parts: bool,
    planned_total: Arc<AtomicI64>,
    size_is_estimate: bool,
    first_validators: Arc<StdMutex<Option<(String, String)>>>,
    nodes: Arc<NodePool>,
    worker_cancel: CancellationToken,
    conn_sensitive: Arc<AtomicBool>,
    reconnect_hostile: Arc<AtomicBool>,
    range_verdict: Arc<AtomicU8>,
    total_downloaded: Arc<AtomicI64>,
    generation_evidence: Arc<GenerationEvidence>,
    seg_states: Arc<StdMutex<Vec<SegmentProgressInfo>>>,
    db: Db,
    speed_limiter: SpeedLimiter,
    spec: crate::downloader::RequestSpec,
    etag: String,
    last_modified: String,
    sync_gate: FileSyncGate,
    /// worker 周期 durable 进度（seg_index → 段内已 fsync 覆盖字节）；coordinator 批量落库。
    durable_progress: Arc<StdMutex<HashMap<i32, i64>>>,
    scope: ReportScope,
    spawn_gen: i64,
    /// 是否启用无缓冲直写（Windows 单文件 + 对齐布局 + 磁盘探测通过）。
    direct_io: bool,
}

impl WorkerSpawnCtx {
    /// 新建一个 worker（分配 channel + spawn task），返回其分配通道与句柄。
    fn spawn(
        &self,
        worker_id: usize,
    ) -> (mpsc::Sender<WorkerAssignment>, tokio::task::JoinHandle<()>) {
        let (assign_tx, assign_rx) = mpsc::channel::<WorkerAssignment>(4);
        let handle = spawn_worker(
            worker_id,
            assign_rx,
            self.event_tx.clone(),
            self.task_id.clone(),
            self.url.clone(),
            self.dest.clone(),
            self.use_parts,
            self.planned_total.clone(),
            self.size_is_estimate,
            self.first_validators.clone(),
            self.nodes.clone(),
            self.worker_cancel.clone(),
            self.conn_sensitive.clone(),
            self.reconnect_hostile.clone(),
            self.range_verdict.clone(),
            self.total_downloaded.clone(),
            self.generation_evidence.clone(),
            self.seg_states.clone(),
            self.db.clone(),
            self.speed_limiter.clone(),
            self.spec.clone(),
            self.etag.clone(),
            self.last_modified.clone(),
            self.sync_gate.clone(),
            self.durable_progress.clone(),
            self.scope,
            self.spawn_gen,
            self.direct_io,
        );
        (assign_tx, handle)
    }
}

// ---------------------------------------------------------------------------
// Coordinator
// ---------------------------------------------------------------------------

/// Run the dynamic segment coordinator.
/// 成功时返回本次下载的【最终有效总大小】：当途中发生就地扩容（服务器 206
/// `Content-Range` 分母自报真实大小 > 规划，见 [`DownloadError::TrueSizeLarger`]）
/// 或 resume 漂移吸附时，可能不同于入参 `total_bytes`——调用方
/// （`run_download_inner`）须以返回值校准完整性检查与完成信号。
///
/// `scope`：子范围下载的任务级上报映射（见 [`ReportScope`]）；整任务路径
/// 传 [`ReportScope::whole_task`]。
///
///
/// This replaces the old "spawn N tasks and join" logic in
/// `download_multi_segment`.  The function signature is intentionally close to
/// the original so it can be swapped in with minimal changes.
#[allow(clippy::too_many_arguments)]
pub async fn run_coordinated_download(
    task_id: &str,
    url: &str,
    dest: &Path,
    total_bytes: i64,
    // `total_bytes` 是否为【未经 probe 验证的估计值】（fresh hint 模式）。透传至
    // do_segment 决定 Content-Range 分母的扩容容差（估计值→零容差）。
    size_is_estimate: bool,
    initial_segment_count: i32,
    nodes: Arc<NodePool>,
    db: &Db,
    progress_tx: &mpsc::Sender<ProgressUpdate>,
    cancel_token: &CancellationToken,
    speed_limiter: &SpeedLimiter,
    spec: &crate::downloader::RequestSpec,
    sink: &dyn EventSink,
    etag: &str,
    last_modified: &str,
    scope: ReportScope,
    spawn_gen: i64,
    // 是否允许 hint 解封抬高 worker_cap：仅 Auto 默认档（segment_count<=0 且
    // auto_max_connections 等于引擎默认值）为 true；用户显式段数或自定义上限
    // 时 false，尊重其设定的天花板。
    allow_hint_uncap: bool,
    // `ProxyMode::Auto` 直连起飞任务的热切换上下文（None = 非 Auto/无候选/
    // 已按缓存走代理——三者皆无运行中切换，本函数零行为变化）。
    auto_proxy: Option<Arc<crate::auto_proxy::AutoProxyCtx>>,
    // 固定并发模式：用户在界面显式选定段数时 true。语义：
    // - 第一毫秒就按用户设定同时建立全部 N 条连接（不做 16 起步的渐进 ramp）；
    // - 域名连接上限缓存 / hint 解封一律不参与（用户设定优先，否则「设置线程
    //   无效」——同域名学过低 cap 时用户改 32 也照旧被压回低值）；
    // - 不做倍增扩容 / 乘性收缩 / 崩塌回滚（自适应只属于 Auto 档）；
    // - 允许把工作段拆到 N×2 个（存活连接数仍恒为 N），让先完成的 worker 立刻
    //   咬住尾部慢段，消除收尾阶段「只剩一两条连接在跑」的拖尾。
    fixed_concurrency: bool,
) -> Result<i64, DownloadError> {
    // ----- 0. Defensive checks ------------------------------------------------
    if total_bytes <= 0 {
        return Err(DownloadError::Other(format!(
            "coordinator: invalid total_bytes={total_bytes} for task {task_id}"
        )));
    }
    if initial_segment_count < 1 {
        return Err(DownloadError::Other(format!(
            "coordinator: invalid initial_segment_count={initial_segment_count} for task {task_id}"
        )));
    }
    // 同源并发公平预算：任务在协调器内的整个生命周期都计入该 host 的活动任务数。
    let host_guard = HostShareGuard::register(url, task_id);
    // 段数钳制：保证每个新建分段至少覆盖 1 字节。build_fresh_segments 用
    // chunk = total_bytes / count；当 count > total_bytes 时 chunk=0，会生成大量
    // start>end 的空段，worker 据此发出非法 Range（如 bytes=0--1），分段永远无法
    // 被标记 Completed，整个下载**死循环**（实测：1 字节文件配 32 段必 hang）。
    // 生产路径通常在上游钳制，但此处作为 coordinator 自身的防御兜底（其防御检查
    // 此前只挡 total_bytes<=0 / count<1，漏了 count>total_bytes 这条）。
    let initial_segment_count = if (initial_segment_count as i64) > total_bytes {
        // total_bytes 在 count>total_bytes 时必然很小，可安全转 i32。
        total_bytes as i32
    } else {
        initial_segment_count
    };

    // ----- 0.5 夺取段行布局属主权 --------------------------------------------
    // 必须先于 load_segments/建行：从这一刻起，旧 spawn 迟到的段进度写入
    // （update_segment_progress_bounded 的 epoch 存在性守卫）全类失效——
    // 不存在"重建后、夺权前"的空窗。写失败仅降级为旧的 start_byte 单守卫
    // 行为（迟到写至多被钳制，见 db 层文档），不阻断下载。
    if let Err(e) = db.set_segments_epoch(task_id, spawn_gen).await {
        log_info!(
            "[coordinator] task {} set_segments_epoch({}) failed: {}（迟到写防护降级）",
            task_id,
            spawn_gen,
            e
        );
    }

    // ----- 1. Build initial segment map from DB or fresh calculation ---------
    let existing = db.load_segments(task_id).await?;
    let mut segments: BTreeMap<i32, LiveSegment> = BTreeMap::new();
    let mut next_index: i32;
    let parts_dir = parts_dir_for(dest);
    let mut use_parts: bool;

    if existing.is_empty() {
        // Create fresh segments (uniform split).
        //
        // hint 模式（size_is_estimate，Range 未经 probe 验证）只规划【一个】
        // 覆盖全文件的段：首连接是不带 Range 的 plain GET，若首响应证实
        // Range 支持（RangeVerdict → SUPPORTED），ramp 补充循环会经
        // find_next_work 的动态拆分把这个大段逐步切给带 Range 的并发
        // worker（IDM 式先单流后升级）；若不支持，这个段本身就覆盖整个
        // 文件，plain GET 流一路下完——**不存在**"预切段在吸收合并落地前
        // 被旧预算截断"的竞速（预算从一开始就是全文件）。
        let plan_count = if size_is_estimate {
            1
        } else if fixed_concurrency {
            // 固定并发档：连接数恒等于用户设定 N，但**初始就切 2N 个工作段**。
            // 24 条连接各领一段 40MB 时，慢段一拖尾就只剩一两条连接在跑，
            // 实测整任务 6.8s（前 5s 稳定 157，最后 0.8s 掉到几十）。
            // 预切成 2N 段后每段约 20MB，worker 干完就换下一段，收尾的
            // “最后一段”也减半，且不需要在任务中动态拆分。
            {
                // 诊断可调：LUNATH_DL_PRESPLIT_MULT=2/3（默认 2，封顶 64）。
                // 3N 让收尾的工作段更细，代价是请求数增加；正式默认值由
                // 真机 A/B 决定。
                let mut mult = std::env::var("LUNATH_DL_PRESPLIT_MULT")
                    .ok()
                    .and_then(|v| v.trim().parse::<i32>().ok())
                    .filter(|v| (1..=4).contains(v))
                    .unwrap_or(2);
                if nodes.is_multi() {
                    mult = mult.max(3);
                }
                (effective_fixed_workers(initial_segment_count).saturating_mul(mult))
                    .min(MAX_SEGMENTS)
            }
        } else {
            initial_segment_count
        };
        use_parts = parts_mode_enabled(total_bytes);
        if use_parts {
            let _ = tokio::fs::remove_dir_all(&parts_dir).await;
            tokio::fs::create_dir_all(&parts_dir).await?;
        }
        let (fresh, db_segs) = build_fresh_segments(plan_count, total_bytes);
        segments = fresh;
        db.insert_segments(task_id, &db_segs).await?;
        next_index = plan_count;
    } else {
        // Restore from DB (resume scenario).
        // A parts directory means this task was created with per-segment part
        // files; legacy single-file temp data keeps using the legacy writer.
        use_parts = parts_dir.is_dir();
        next_index = 0;
        for seg in &existing {
            let state = if seg.downloaded_bytes >= (seg.end_byte - seg.start_byte + 1) {
                SegState::Completed
            } else {
                SegState::Pending
            };
            segments.insert(
                seg.index,
                LiveSegment {
                    index: seg.index,
                    start_byte: seg.start_byte,
                    end_byte: seg.end_byte,
                    downloaded_bytes: seg.downloaded_bytes,
                    state,
                },
            );
            if seg.index >= next_index {
                next_index = seg.index + 1;
            }
        }
    }

    // Verify the invariant: segment ranges must cover [0, total_bytes-1] exactly.
    //
    // When resuming, the freshly probed total_bytes may differ from the value
    // encoded in DB segment boundaries (e.g. CDN re-signing shifts Content-Length
    // by a few bytes, or the server file has genuinely changed size).
    //
    // Three distinct cases:
    //
    //  db_total == total_bytes
    //    → Exact match.  Trust DB segments as-is.
    //
    //  db_total < total_bytes  (server reports a *larger* file)
    //    → Two sub-cases distinguished by a tolerance threshold:
    //
    //      delta <= threshold  (CDN drift — Transfer-Encoding overhead,
    //                           dynamic header injection, signed-URL padding…)
    //        → The extra bytes the server "claims" are not real file content.
    //          Trust DB segments and correct tasks.total_bytes to db_total so
    //          the progress bar reaches exactly 100 % when segments complete.
    //
    //      delta > threshold  (file genuinely grew on the server)
    //        → The tail content is real and must be downloaded.  Rebuild
    //          segments from scratch using the new total_bytes so every byte
    //          is covered.  Without this, the tail would never be fetched,
    //          the file would be silently truncated, and the integrity check
    //          would still pass because it compares against the old db_total.
    //
    //  db_total > total_bytes  (server reports a *smaller* file)
    //    → Do NOT trust DB segments.  Requesting Range bytes beyond the server's
    //      actual EOF would return 416 Range Not Satisfiable.  Fall through with
    //      total_bytes so validate_coverage detects the mismatch and rebuilds
    //      segments to fit the new (smaller) file size.
    //
    // Threshold: same formula used in db::update_task_file_info_resume —
    //   1 % of db_total, capped at 1 MiB, floor 1 byte.
    // Keeping both thresholds in sync ensures the two layers never disagree
    // about whether a size change is "real".
    let mut effective_total_bytes = if !existing.is_empty() {
        // segments is non-empty here; max() will always return Some.
        let db_total = segments
            .values()
            .map(|s| s.end_byte + 1)
            .max()
            .unwrap_or(total_bytes); // unreachable, defensive only

        if db_total != total_bytes {
            log_info!(
                "[coordinator] task {} total_bytes probe={} vs db_segments={}",
                task_id,
                total_bytes,
                db_total
            );
        }

        if db_total == total_bytes {
            // Exact match — nothing to do.
            db_total
        } else if db_total < total_bytes {
            // Server reports a larger file than what the DB segments cover.
            // Decide whether this is CDN drift or a genuine file growth.
            let threshold: i64 = if scope.strict_total {
                // 权威 total（轨对 scope）：任何不等即换轨/换画质/真变化，
                // 一律重建，绝不吸附。
                0
            } else {
                (db_total / 100).clamp(1, 1_048_576)
            };
            let delta = total_bytes - db_total;

            if delta <= threshold {
                // CDN drift — the extra bytes are not real file content.
                // Trust existing segments and snap tasks.total_bytes back to
                // db_total so the UI reaches 100 % on segment completion.
                log_info!(
                    "[coordinator] task {} probe={} db={} delta={} <= threshold={}: \
                     CDN drift, trusting DB segments",
                    task_id,
                    total_bytes,
                    db_total,
                    delta,
                    threshold
                );
                if scope.owns_task_total {
                    let _ = db.update_task_total_bytes(task_id, db_total).await;
                }
                db_total
            } else {
                // Genuine file growth — the tail bytes are real and must be
                // fetched.  Rebuild segments from scratch using the new size.
                // This discards all prior progress, but keeping the old
                // segments would silently truncate the file.
                log_info!(
                    "[coordinator] task {} probe={} db={} delta={} > threshold={}: \
                     file genuinely grew, rebuilding segments to avoid tail truncation",
                    task_id,
                    total_bytes,
                    db_total,
                    delta,
                    threshold
                );
                db.delete_segments(task_id).await?;
                let (fresh, db_segs) = build_fresh_segments(initial_segment_count, total_bytes);
                segments = fresh;
                db.insert_segments(task_id, &db_segs).await?;
                next_index = initial_segment_count;
                let _ = if scope.owns_task_total {
                    db.update_task_total_bytes(task_id, total_bytes).await
                } else {
                    Ok(())
                };
                // Return early — segments are already valid, skip validate_coverage.
                // Re-run pre-allocation and workers with total_bytes.
                total_bytes
            }
        } else {
            // db_total > total_bytes: server file is smaller than DB segments cover.
            // Using db_total would issue Range requests past EOF → 416 errors.
            // Use total_bytes so validate_coverage below detects the mismatch
            // and resets segments to the current file size.
            log_info!(
                "[coordinator] task {} DB segments cover {} bytes but server reports only {}; \
                 resetting segments to avoid out-of-range requests",
                task_id,
                db_total,
                total_bytes
            );
            total_bytes
        }
    } else {
        total_bytes
    };

    if let Err(msg) = validate_coverage(&segments, effective_total_bytes) {
        log_info!(
            "[coordinator] task {} segment coverage invalid: {}. Resetting all segments.",
            task_id,
            msg
        );
        // Coverage is broken (e.g. partial split persisted before crash, or file
        // size changed so db_total > total_bytes above).
        // Safest recovery: wipe segments and start fresh.
        db.delete_segments(task_id).await?;
        use_parts = parts_mode_enabled(total_bytes);
        if use_parts {
            let _ = tokio::fs::remove_dir_all(&parts_dir).await;
            tokio::fs::create_dir_all(&parts_dir).await?;
        } else {
            let _ = tokio::fs::remove_dir_all(&parts_dir).await;
        }
        let (fresh, db_segs) = build_fresh_segments(initial_segment_count, total_bytes);
        segments = fresh;
        db.insert_segments(task_id, &db_segs).await?;
        next_index = initial_segment_count;
        // update_task_total_bytes may have set tasks.total_bytes to db_total earlier
        // (db_total <= total_bytes path).  After a fresh reset the canonical size is
        // total_bytes (from probe), so re-sync.
        if scope.owns_task_total {
            let _ = db.update_task_total_bytes(task_id, total_bytes).await;
        }
    }

    // Integrity check for resumed files: verify the file on disk is intact.
    //
    // 重要局限性（避免给维护者制造虚假安全感）：本检查只能基于**文件大小**判断，
    // 而多段下载会在写入任何数据**之前**就把临时文件预分配到 effective_total_bytes
    // （见下方第 2 步 fallocate/SetFileInformationByHandle）。因此正常续传时
    // file_len 恒等于 effective_total_bytes，它**无法**反映“实际已写入内容量”，
    // 也就**无法**检测以下内容空洞类损坏：
    //   - 崩溃发生在 seek+write 与 update_segment_progress 之间（DB 记账领先磁盘）；
    //   - 外部工具截断了内容但保留了 apparent size；
    //   - 稀疏空洞被读为 0。
    // 这类内容损坏只能由末尾的 seg_total 聚合检查（run_coordinated_download 第 8 步）
    // 或可选的 checksum 兜底，size 检查对此形同虚设。
    //
    // 本检查能可靠捕获的，仅是**文件比上次预分配后更短**的情形：文件被外部删除
    // （file_len==0）或被截断到 effective_total_bytes 以下。一旦续传时（db_downloaded>0）
    // 文件存在，则上一会话必然已执行过预分配（预分配先于任何 worker 写入），
    // 故 file_len 本应 >= effective_total_bytes；若更短即为外部损坏，重置是安全的，
    // 且因合规续传文件恒 >= effective_total_bytes 而不会误伤。
    {
        let db_downloaded: i64 = segments.values().map(|s| s.downloaded_bytes).sum();
        if use_parts {
            // Per-segment part files: each part must be at least as long as the
            // persisted progress for its segment. Anything shorter is external
            // damage (or a lost write) and safely restarts from zero.
            let mut invalid = false;
            if db_downloaded > 0 {
                for seg in segments.values() {
                    if seg.downloaded_bytes <= 0 {
                        continue;
                    }
                    let part = part_file_for(dest, seg.index);
                    let plen = tokio::fs::metadata(&part)
                        .await
                        .map(|m| m.len())
                        .unwrap_or(0);
                    if plen < seg.downloaded_bytes as u64 {
                        invalid = true;
                        break;
                    }
                }
            }
            if invalid {
                log_info!(
                    "[coordinator] task {} part-file integrity mismatch (db_downloaded={}). Resetting.",
                    task_id,
                    db_downloaded
                );
                for seg in segments.values_mut() {
                    seg.downloaded_bytes = 0;
                    seg.state = SegState::Pending;
                }
                db.reset_segments_progress(task_id).await?;
                let _ = tokio::fs::remove_dir_all(&parts_dir).await;
                tokio::fs::create_dir_all(&parts_dir).await?;
            }
        } else {
            let file_len = match tokio::fs::metadata(dest).await {
                Ok(m) => m.len() as i64,
                Err(_) => 0,
            };
            // 与 effective_total_bytes 比较（而非更弱的 db_downloaded）：预分配后合规
            // 续传文件长度恒 >= effective_total_bytes，低于即为外部截断/删除。
            if db_downloaded > 0
                && (file_len == 0 || file_len < db_downloaded || file_len < effective_total_bytes)
            {
                log_info!(
                    "[coordinator] task {} file integrity mismatch: file_len={}, db_downloaded={}, expected>={}. Resetting.",
                    task_id,
                    file_len,
                    db_downloaded,
                    effective_total_bytes
                );
                for seg in segments.values_mut() {
                    seg.downloaded_bytes = 0;
                    seg.state = SegState::Pending;
                }
                db.reset_segments_progress(task_id).await?;
            }
        }
    }

    // ----- 1.9 直写模式决策（Windows 单文件 + 对齐布局 + 启动磁盘自探测）--------
    // 为什么需要：经页缓存的并发写 1 GB 会顶到系统脏页水位，Windows 全局写节流
    // 会让 worker 写/flush、协调器日志、DB JSON 落盘一起冻结 10–14 秒（用户看到的
    // 「中段/后段突然卡死、掉到几十 KB 或六十几 MB/s」）。绕过页缓存的无缓冲 +
    // 写穿直写（1 MB 对齐块、全局单线程写泵 QD=1）实测同机 1.4–1.7 GB/s、无
    // 脏页积压、无全局节流；且 QD=1 在磁盘降速窗口内仍保持 0.9–1.3 GB/s
    // （同窗口 QD=16 只有 ~20 MB/s，见 direct_io.rs 顶部基准数据）。
    // 自动探测：在目标同目录用与下载完全相同的写路径（QD=1 串行 1 MB 块）
    // 单次写 16 MB 记录当前盘速（日志记录），只要直写路径可用就启用直写；探测失败
    // （目录不可写/不支持）才退回旧的缓冲写路径（功能不受影响）。
    let layout_aligned = layout_block_aligned(&segments, effective_total_bytes);
    let mut direct_io = false;
    if cfg!(target_os = "windows") && !use_parts && !size_is_estimate && layout_aligned {
        // 单次探测（16 MB，QD=1 串行，与正式写路径一致）：
        // 2026-12-22 实测：磁盘正处降速窗口时，旧逻辑（64MB × 最多 3 次重试）
        // 让首字节晚了 11 秒。探测只用于「记录当前盘速 + 确认直写路径可用」，
        // 慢盘没有必要重试——慢时直写只是自然背压（QD=1 在降速窗口仍优于高 QD），
        // 快时 16 MB 只耗 ~11 ms。探测失败（目录不可写/不支持）才回退缓冲写。
        match crate::direct_io::probe_direct_write(dest).await {
            Ok(p) => {
                log_info!(
                    "[dl-perf] disk probe: direct write {}MB/{}ms={:.0}MB/s maxBlockLat={}ms qd={} -> direct(no-buffering+write-through, single-writer pump)",
                    p.bytes / (1024 * 1024),
                    p.elapsed_ms,
                    p.mb_per_sec(),
                    p.max_block_ms,
                    p.streams
                );
                direct_io = true;
            }
            Err(e) => {
                log_info!(
                    "[dl-perf] disk probe failed -> fallback to buffered writes: {e}"
                );
            }
        }
    } else {
        log_info!(
            "[dl-perf] direct write disabled: windows={} use_parts={} size_is_estimate={} layout_aligned={}",
            cfg!(target_os = "windows"),
            use_parts,
            size_is_estimate,
            layout_aligned
        );
    }

    // ----- 2. Pre-allocate file to full size --------------------------------
    // 平台策略（fallocate / SetFileInformationByHandle / set_len 回退）见
    // preallocate_file_len——就地扩容（TrueSizeLarger）复用同一助手延长文件。
    if use_parts {
        // 新任务的所有分段（包括 0）都写入各自顺序追加的 part 文件，下载结束后
        // 一次顺序合并。不要再把 0 段放进稀疏目标文件后多线程随机回填：
        // NTFS 会因有效数据长度（VDL）反复扩张而把 1 GiB 合并拖到 9 秒以上。
        tokio::fs::create_dir_all(&parts_dir).await?;
    } else {
        // 直写模式下文件按 1 MB 对齐长度预分配：最后一段残块零填充写出后，
        // 收尾时再截回精确总长（见第 8.5 步 truncate_file_len）。
        let prealloc_len = if direct_io {
            crate::direct_io::align_up(effective_total_bytes, crate::direct_io::DIRECT_BLOCK_I64) as u64
        } else {
            effective_total_bytes as u64
        };
        preallocate_file_len(dest, prealloc_len, direct_io).await?;
    }

    // ----- 3. Shared state for progress reporting ---------------------------
    let total_downloaded = Arc::new(AtomicI64::new(
        segments.values().map(|s| s.downloaded_bytes).sum::<i64>(),
    ));
    let generation_evidence = Arc::new(GenerationEvidence::default());

    // 规划总大小的【共享可变】视图。worker 栈上的 i64 拷贝会在就地扩容后过期
    // （尾段 worker 拿旧值 → 对同一分母反复误报 TrueSizeLarger / 进度上报错误
    // 总量），故经 Arc<AtomicI64> 共享，仅由 coordinator 在扩容时单点更新。
    let planned_total = Arc::new(AtomicI64::new(effective_total_bytes));

    // hint 模式（无 probe 基线）的跨段版本一致性基线：第一个 206 响应携带的
    // (ETag, Last-Modified)。见 do_segment 内的 latch 守卫。
    let first_validators: Arc<StdMutex<Option<(String, String)>>> = Arc::new(StdMutex::new(None));

    // The shared segment-progress vector mirrors the `segments` map and is
    // updated by workers via std::sync::Mutex (cheap, no async).
    let seg_states: Arc<StdMutex<Vec<SegmentProgressInfo>>> =
        Arc::new(StdMutex::new(build_seg_state_vec(&segments)));

    // ----- 4. Event channel (workers → coordinator) -------------------------
    let (event_tx, mut event_rx) = mpsc::channel::<WorkerEvent>(64);

    // ----- 5. Worker pool ---------------------------------------------------
    // 渐进启动：`initial_segment_count` 是【最大连接数上限】，
    // 不是启动并发。启动只开 RAMP_INITIAL_WORKERS 条连接，后续由事件循环的
    // ramp 定时分支按吞吐反馈逐步扩容到 worker_cap。
    let pending_count = segments
        .values()
        .filter(|s| s.state == SegState::Pending)
        .count();

    // 用户显式段数（>0）是本任务唯一硬上限；动态拆分、hint、ramp 均不得越过。
    let task_segment_cap = initial_segment_count.clamp(1, MAX_SEGMENTS) as usize;
    // 本任务的连接数硬上限：规划段数 ∧ MAX_SEGMENTS ∧ 域名学习缓存；
    // 无负面 cap 且允许 hint 解封时，可再抬到 hint×2（见 hint_uncap_ceiling）。
    let start_hint: Option<usize> = domain_conn_hint(url).map(|h| h as usize);
    let mut base_worker_cap = {
        if fixed_concurrency {
            // 用户手选档位决定工作段数；实际并发由稳定上限控制，
            // 但硬上限是“设定 + 5”（24 档最多 29，默认跑 26）。
            // 域名缓存/hint 不参与，避免“设置 24、实际被学习缓存改回 8/64”。
            effective_fixed_workers(initial_segment_count) as usize
        } else {
            let mut cap = task_segment_cap;
            if let Some(domain_cap) = domain_conn_cap(url) {
                let dc = domain_cap.max(1) as usize;
                if dc < cap {
                    log_info!(
                        "[adaptive] task {} 域名连接上限缓存命中：cap {} -> {}",
                        task_id,
                        cap,
                        dc
                    );
                    cap = dc;
                }
            }
            let before_uncap = cap;
            cap = hint_uncap_ceiling(
                allow_hint_uncap,
                domain_conn_cap(url),
                domain_conn_hint(url),
                cap,
            );
            if cap > before_uncap {
                log_info!(
                    "[adaptive] task {} hint 解封：cap {} -> {}（hint={:?}）",
                    task_id,
                    before_uncap,
                    cap,
                    domain_conn_hint(url)
                );
            }
            cap
        }
    };
    // 多节点直连实测：两个最快上游、16 条连接（每节点约 8 条）即可稳定
    // 打满用户链路；26/32 条会过度并发，CDN 在尾段突发限速反而制造长尾。
    // 仅在真正多节点池启用时收敛，单节点/代理任务完全保持原并发策略。
    if nodes.is_multi() {
        let capped = base_worker_cap.min(RAMP_INITIAL_WORKERS);
        if capped < base_worker_cap {
            log_info!(
                "[adaptive] task {} 多节点池最优并发={}（原额度 {}）",
                task_id,
                capped,
                base_worker_cap
            );
            base_worker_cap = capped;
        }
    }
    // 同 host 存在其它活动任务时按稳定上限平分；只有本任务时额度不变。
    let mut worker_cap = base_worker_cap;
    if let Some(share) = host_share_limit(host_guard.host.as_deref()) {
        worker_cap = worker_cap.min(share);
        log_info!(
            "[host-budget] task {} 同源任务共享并发：本任务额度 {}（共享上限 {}）",
            task_id,
            worker_cap,
            share
        );
    }
    // 当前允许的活跃连接额度（ramp 控制变量，1..=worker_cap 内调整）。
    // 命中同域名正面起步提示时直接以已证明规模起步（消除重复爬坡）。
    // 固定并发模式：额度一开始就等于用户设定值，首个 tick 即可把全部连接拉起。
    let mut allowed_workers = if fixed_concurrency {
        worker_cap
    } else {
        initial_allowed_workers(worker_cap, domain_conn_hint(url))
    };
    // 分段拆分上限（= 允许同时存在的未完成段数，不含已完成段）。
    // 固定并发模式给到 N×2：多出来的 Pending 段只是工作队列，不会多开连接
    // （worker 数量仍由 allowed_workers=N 约束），但能让先干完的 worker 立刻
    // 咬住尾部慢段，收尾阶段不再只剩一两条连接拖尾。
    let split_cap = if fixed_concurrency {
        (worker_cap * 2).min(MAX_SEGMENTS as usize)
    } else {
        task_segment_cap
    };
    // 固定并发模式的拆分预算：至多额外拆 N 段（总段数 ≤ 2N）。Auto 档不限。
    let mut split_budget: usize = if fixed_concurrency {
        worker_cap
    } else {
        usize::MAX
    };
    // 慢启动宽限窗计数：扩容后的第一个评估窗被新连接 TCP slow-start/TLS
    // 握手拖累，直接拿它判定扩容效果会系统性低估、偏向冻结在低并发
    // （LunathBox 偏差，上游无此机制——上游以 1.05 宽判据吸收该偏差，
    // LunathBox 收紧到 1.25 后必须补宽限窗才能两全）。
    let mut ramp_warmup_ticks: u32 = 0;
    if allowed_workers > RAMP_INITIAL_WORKERS {
        log_info!(
            "[adaptive] task {} 正面起步提示命中：起步额度 {}（cap={}）",
            task_id,
            allowed_workers,
            worker_cap
        );
    }
    // 受益过的规模：起步额度作为下界；Improved 时抬到当时 allowed，
    // shrink/Collapse 回滚后 min 收敛。任务尾学习取 proven ∩ beneficial。
    let mut beneficial_scale: usize = allowed_workers;
    // 只为 Pending 段开 worker；resume 时多数段可能已完成。
    // 存在开放式首段候选（从字节 0 起的零进度 Pending 段，判据与下方
    // pending_assignments 的 open_ended 完全一致）时，初始只启动它一个：
    // 开放式首段是配额型端点（fnOS multiple-download 等）的潜在生命线，与
    // 其他 worker 并发启动会竞速消耗请求配额——竞速输掉 = 生命线永远 400 =
    // 任务死（实测随机复现）。其余 worker 由 ramp tick（RAMP_TICK_SECS=2s）
    // 自然补齐，正常服务器仅第二连接晚 2s，多段吞吐无感。
    let _has_open_ended_candidate = segments
        .values()
        .any(|s| s.state == SegState::Pending && s.start_byte + s.downloaded_bytes == 0);
    // v1.2.0：Range 已验证的任务直接满并发起步；仅未验证 hint 模式保留单连接生命线。
    // v1.2.0-final：满并发起步，不再为配额端点牺牲正常网络速度。
    let initial_workers = pending_count.min(allowed_workers);
    // worker 周期 durable 进度汇聚表：各段仅在 fsync 覆盖推进时写入，
    // coordinator 每 DB_SAVE_INTERVAL_SECS 抽干后一次事务批量落库。
    let durable_progress: Arc<StdMutex<HashMap<i32, i64>>> =
        Arc::new(StdMutex::new(HashMap::new()));

    // fdatasync 合并闸：多段共享，把各 worker 每 3s 的整盘 fsync 合并为全局约每
    // MIN_SYNC_GAP 一次（fdatasync 本就刷整个 inode，per-fd 重复毫无意义）。
    let sync_gate = FileSyncGate::new();

    let mut worker_assign_txs: Vec<Option<mpsc::Sender<WorkerAssignment>>> =
        Vec::with_capacity(initial_workers);
    let mut worker_handles: Vec<Option<tokio::task::JoinHandle<()>>> =
        Vec::with_capacity(initial_workers);

    // Collect pending assignments.
    let mut pending_assignments: Vec<WorkerAssignment> = segments
        .values()
        .filter(|s| s.state == SegState::Pending)
        .map(|s| WorkerAssignment {
            seg_index: s.index,
            seg_start: s.start_byte,
            actual_start: s.start_byte + s.downloaded_bytes,
            seg_end: s.end_byte,
            // 从字节 0 起始的段用开放式 Range（fresh 下载恒有且仅有一个；
            // resume 时仅当该段零进度）。其余段闭区间。
            open_ended: s.start_byte + s.downloaded_bytes == 0,
            // hint 模式（Range 未验证）的首连接完全不带 Range 头——配额型
            // 端点对 bounded Range 一律 400 且作废 token（fnOS 实测）。
            no_range: size_is_estimate && s.start_byte + s.downloaded_bytes == 0,
        })
        .collect();
    let mut assign_iter = pending_assignments.drain(..);

    // 协调器专属【子令牌】：所有 workers 监听它，而非任务主令牌 cancel_token。
    // 关键不变式——协调器遇致命错误（Path B）时只 cancel 这个子令牌来停掉 workers，
    // 【绝不】cancel 主令牌：run_download_inner 捕获 RangeNotSupported 后要用【存活的
    // 主令牌】回退 download_single 单流下载；若主令牌被 cancel，单流回退会瞬间命中
    // cancelled() 一个字节都下不了 → 任务永久卡死（历史致命 BUG）。用户主动取消时
    // cancel 主令牌，子令牌作为其 child 自动级联取消，workers 照常停止，语义不变。
    let worker_cancel = cancel_token.child_token();

    // 连接敏感 latch：workers 一旦观察到服务器对 Range 请求返回非 206（瞬时/持续 200），
    // 置位此标志。coordinator 据此停止【主动拆分】（见下方 proactive 定时分支）以降低
    // 连接 churn——每次拆分最终=一次新连接，激进预拆分会推高连接建立速率，从而诱发
    // alist 代理迅雷/光鸭云盘等连接受限后端的瞬时 200。按需的 reactive 拆分（空闲
    // worker 抢救尾段）仍保留，故不引入尾段停滞。仅在观察到敏感行为后生效——正常
    // 服务器永不置位，行为与优化前完全一致（零回归）。
    let conn_sensitive = Arc::new(AtomicBool::new(false));

    // 重连敌意 latch：吸收合并发生（配额型端点的强信号——新连接已被 400/403
    // 拒绝且 Pending 段已并入唯一存活流）时由 coordinator 置位。worker 据此把
    // 停滞容忍从 5s 提到 60s（见 CHUNK_STALL_TIMEOUT_HOSTILE）：此时掐流重连
    // 必然撞拒绝，等价于判死整个任务。
    let reconnect_hostile = Arc::new(AtomicBool::new(false));

    // Range 能力裁决（见 RANGE_VERDICT_* 常量）：hint 模式从 UNKNOWN 起步，
    // 首连接 plain GET 的响应决定裁决；probe/resume 路径恒 SUPPORTED。
    let range_verdict = Arc::new(AtomicU8::new(if size_is_estimate {
        RANGE_VERDICT_UNKNOWN
    } else {
        RANGE_VERDICT_SUPPORTED
    }));

    // worker 生成上下文：启动与 ramp 扩容共用同一 spawn 路径。
    let ctx = WorkerSpawnCtx {
        event_tx,
        task_id: task_id.to_string(),
        url: url.to_string(),
        dest: dest.to_path_buf(),
        use_parts,
        planned_total: planned_total.clone(),
        size_is_estimate,
        first_validators: first_validators.clone(),
        nodes: nodes.clone(),
        worker_cancel: worker_cancel.clone(),
        conn_sensitive: conn_sensitive.clone(),
        reconnect_hostile: reconnect_hostile.clone(),
        total_downloaded: total_downloaded.clone(),
        generation_evidence: generation_evidence.clone(),
        range_verdict: range_verdict.clone(),
        seg_states: seg_states.clone(),
        db: db.clone(),
        speed_limiter: speed_limiter.clone(),
        spec: spec.clone(),
        etag: etag.to_string(),
        last_modified: last_modified.to_string(),
        sync_gate: sync_gate.clone(),
        durable_progress: durable_progress.clone(),
        scope,
        spawn_gen,
        direct_io,
    };

    // 开放式首段跟踪：当前仍由某 worker 持有开放式响应流的段索引；
    // 该段 Done/Failed 时清除（流已不在）。
    let mut open_ended_streaming: Option<i32> = None;

    for worker_id in 0..initial_workers {
        let (assign_tx, handle) = ctx.spawn(worker_id);

        // Send initial assignment (if available).
        if let Some(assignment) = assign_iter.next() {
            let seg_idx = assignment.seg_index;
            let is_open_ended = assignment.open_ended;
            if let Some(seg) = segments.get_mut(&seg_idx) {
                seg.state = SegState::Active;
            }
            // This send cannot fail — channel just created with capacity 4.
            let _ = assign_tx.try_send(assignment);
            if is_open_ended {
                open_ended_streaming = Some(seg_idx);
            }
        }

        worker_assign_txs.push(Some(assign_tx));
        worker_handles.push(Some(handle));
    }
    drop(assign_iter);
    drop(pending_assignments);

    // If all segments are already completed (rare but possible), exit early.
    if all_done(&segments) {
        for tx in &mut worker_assign_txs {
            *tx = None;
        }
        for handle in &mut worker_handles {
            if let Some(h) = handle.take() {
                let _ = h.await;
            }
        }
        if use_parts {
            merge_part_files(dest, &segments, effective_total_bytes).await?;
        }
        return Ok(effective_total_bytes);
    }

    // Windows parts 模式：启动独立的顺序合并线程，随下载进度增量把连续完成前缀
    // 拼进目标文件（见 PartsMerger 注释）。旧任务若存在「0 段直接写入了 dest、
    // 没有 0.part」的遗留布局，则退回末尾一次性 merge_part_files。
    let legacy_part_layout = use_parts
        && segments.values().any(|s| {
            s.state == SegState::Completed
                && s.downloaded_bytes >= s.size()
                && !part_file_for(dest, s.index).exists()
        });
    let mut parts_merger = if use_parts && !legacy_part_layout {
        let pair = (dest.to_path_buf(), parts_dir.clone());
        match tokio::task::spawn_blocking(move || {
            PartsMerger::start(&pair.0, &pair.1, effective_total_bytes)
        })
        .await
        {
            Ok(Ok(m)) => Some(m),
            Ok(Err(e)) => return Err(e),
            Err(e) => {
                return Err(DownloadError::Other(format!(
                    "spawn parts merger task failed: {e}"
                )));
            }
        }
    } else {
        None
    };
    let mut merged_seg_indices: std::collections::HashSet<i32> =
        std::collections::HashSet::new();
    // resume 时 DB 里已 Completed 的分段不会再收到 Done 事件：启动即登记。
    for seg in segments.values() {
        submit_completed_segment_to_merger(&parts_merger, &mut merged_seg_indices, seg);
    }

    // ----- 6. Coordinator event loop ----------------------------------------
    // serial_mode: 当检测到服务器拒绝多连接（403/429）时置为 true，
    // 此后 coordinator 同一时刻只分配一个分段给一个 worker，
    // 避免并发连接触发服务器的反多线程机制。
    let mut serial_mode = false;
    let mut final_error: Option<DownloadError> = None;
    // 本次下载已执行的就地扩容次数（TrueSizeLarger 分支，上限 MAX_SIZE_EXPANSIONS）。
    let mut expansions: u32 = 0;

    // 吞吐量跟踪：用于动态调整 MIN_SPLIT_BYTES
    let mut last_throughput_time = Instant::now();
    // 拆分阈值用的稳定吞吐基线：从任务起点累计的平均吞吐。
    // 用瞬时 500ms 窗口会在收尾塌速时把阈值一路压到 512KB，反而裂出几十个
    // 小段、每条都新建连接——v1.2.0 收尾塌速就是这个正反馈。平均值在收尾
    // 仍接近峰值，阈值稳定在「单连接 0.5 秒量」。
    let download_started = Instant::now();
    let mut current_min_split = MIN_SPLIT_BYTES;

    // Proactive split timer: pre-create Pending segments so the next idle
    // worker can pick one up immediately without a split in the hot path.
    let mut proactive_interval =
        tokio::time::interval(Duration::from_secs(PROACTIVE_SPLIT_INTERVAL_SECS));
    proactive_interval.tick().await; // consume the immediate first tick

    // ---- 渐进/自适应连接调度状态 ----
    // freeze：Active 可倍增扩容；Soft 冷却后 +1 试探；Hard 永久停扩。
    // 固定并发模式（用户手选段数）从一开始就是 Hard：不扩容、不收缩、不回滚。
    let mut freeze = if fixed_concurrency {
        FreezeState::Hard
    } else {
        FreezeState::Active
    };
    // 分级降级计数：第 1 次拒绝 → 乘性减半（保留存活连接）；第 2 次 → 串行模式。
    let mut reject_strikes: u32 = 0;
    // 上个 ramp tick 刚扩容，本 tick 用窗口吞吐评估扩容效果。
    let mut awaiting_ramp_eval = false;
    // 当前 awaiting 是否为软冻结 +1 试探窗（非倍增）。试探失败不写域名缓存。
    let mut probe_window = false;
    // 整任务累计软试探次数（受 RAMP_SOFT_PROBE_TASK_BUDGET 约束）。
    let mut soft_probe_task_used: u32 = 0;
    let mut pre_grow_throughput = 0.0_f64;
    // 扩容前的连接额度：评估判定崩塌/试探失败时回滚到此规模。
    let mut pre_grow_workers = allowed_workers;
    // 任务内观察到的峰值窗口吞吐（持续劣化收缩的参照基准）。
    let mut peak_throughput = 0.0_f64;
    // 持续劣化计数：连续 RAMP_SHRINK_STRIKES 个窗口跌破峰值 × RAMP_COLLAPSE_FACTOR
    // 时乘性收缩。吞吐恢复即清零。
    let mut shrink_strikes: u32 = 0;
    // 崩塌回滚的持续证据计数与观察窗状态（目标规模 / 崩塌前吞吐）。
    // 单窗崩塌只记一次 strike 并进入观察：连续 RAMP_COLLAPSE_STRIKES 个窗口
    // 都跌破崩塌线才真正回滚；期间吞吐恢复到崩塌线上即撤销观察。
    let mut collapse_strikes: u32 = 0;
    let mut collapse_watch_workers: usize = 0;
    let mut collapse_watch_baseline: f64 = 0.0;
    // 正面学习：任务内【无拒绝窗口】观察到的最大存活连接数。任务无拒绝
    // 成功完成时作为同域名起步提示落盘（见函数末尾第 9 步）。
    let mut proven_scale: usize = 0;
    // ramp 独立采样窗口（与上方 min_split 采样解耦，互不污染窗口边界）。
    let mut ramp_last_bytes = total_downloaded.load(Ordering::Relaxed);
    let mut ramp_last_time = Instant::now();
    // 本地写盘停顿事件的窗口基线（逐窗取增量，作为「吞吐下降是否可归因于
    // 本地 IO」的证据，见 IO_STALL_THRESHOLD_MS）。
    let mut ramp_last_io_stalls = io_stall_events();
    // 首个评估窗提前到 500ms：开放式首段必须单独先发（配额型端点的生命线），
    // 旧实现要等满一个 2s tick 才放出其余 worker —— 用户感知就是"起步慢半拍"。
    // 500ms 足以观察到首响应（206/200）并让其余连接接上，同时不增加同时开局
    // 的请求数（第一个 tick 之后仍按正常 2s 节奏评估）。
    let mut ramp_interval = tokio::time::interval_at(
        tokio::time::Instant::now() + Duration::from_millis(500),
        Duration::from_secs(RAMP_TICK_SECS),
    );

    // ---- ProxyMode::Auto 热切换状态机（None 时零开销）----
    // 由下方 ramp tick 驱动：守卫命中才 off-loop 采样，采样证明代理显著
    // 更快时经 NodePool::switch_to_client 在分段边界切换（见 auto_proxy 模块文档）。
    let mut auto_switch = auto_proxy.map(crate::auto_proxy::AutoSwitchState::new);

    // UI 进度快照：coordinator 单点每 UI_REPORT_INTERVAL_MS 汇总 seg_states，
    // 取代各 worker 内 200ms 分散上报（字段语义与原 worker 发送一致）。
    let mut ui_interval =
        tokio::time::interval(Duration::from_millis(UI_REPORT_INTERVAL_MS as u64));
    ui_interval.tick().await; // consume the immediate first tick

    // 段进度批量落库：抽干 durable_progress，一次事务写入（与 worker 周期对齐）。
    let mut db_flush_interval = tokio::time::interval(Duration::from_secs(DB_SAVE_INTERVAL_SECS));
    db_flush_interval.tick().await; // consume the immediate first tick

    let mut last_iter_at = Instant::now();
    loop {
        let iter_gap = last_iter_at.elapsed();
        if iter_gap.as_millis() > 800 {
            log_info!("[dl-perf] coord loop gap {}ms", iter_gap.as_millis());
        }
        last_iter_at = Instant::now();
        tokio::select! {
            biased;

            _ = cancel_token.cancelled() => {
                for tx in &mut worker_assign_txs {
                    *tx = None;
                }
                final_error = Some(DownloadError::Cancelled);
                break;
            }

            event = event_rx.recv() => {
                match event {
                    Some(WorkerEvent::Done { worker_id, seg_index, downloaded_bytes }) => {
                        if open_ended_streaming == Some(seg_index) {
                            open_ended_streaming = None;
                        }
                        // Mark segment completed in our authoritative map.
                        // 合并竞态兜底：开放式首段被 merge 扩容的瞬间，worker 可能
                        // 已在【旧边界】break 并上报 Done——downloaded < size。直接
                        // 标 Completed 会把未下载的尾部当成已完成（静默空洞）。此时
                        // 把余量拆成新 Pending 段、本段收缩为已下区间后标记完成。
                        let mut shortfall_child: Option<i32> = None;
                        if let Some(seg) = segments.get_mut(&seg_index) {
                            if downloaded_bytes > 0 && downloaded_bytes < seg.size() {
                                let mut rem_start = seg.start_byte + downloaded_bytes;
                                // 直写对齐布局：子段起点必须落在 DIRECT_BLOCK 整数倍
                                // （向下对齐，父段多声明的保留区由子段重下覆盖；不足
                                // 一个块时保持原位，子段因起点非对齐自动退回缓冲写）。
                                if direct_io {
                                    let aligned_rem = crate::direct_io::align_down(
                                        rem_start,
                                        crate::direct_io::DIRECT_BLOCK_I64,
                                    );
                                    if aligned_rem > seg.start_byte {
                                        rem_start = aligned_rem;
                                    }
                                }
                                let rem_end = seg.end_byte;
                                seg.end_byte = rem_start - 1;
                                seg.downloaded_bytes = rem_start - seg.start_byte;
                                seg.state = SegState::Completed;
                                let child_idx = next_index;
                                next_index += 1;
                                segments.insert(child_idx, LiveSegment {
                                    index: child_idx,
                                    start_byte: rem_start,
                                    end_byte: rem_end,
                                    downloaded_bytes: 0,
                                    state: SegState::Pending,
                                });
                                shortfall_child = Some(child_idx);
                            } else {
                                // Cap downloaded_bytes to segment size: a worker may
                                // have written one chunk past the split boundary before
                                // seg_states reflected the shrunk end_byte.  Clamping
                                // here keeps the coordinator's total accurate.
                                seg.downloaded_bytes = downloaded_bytes.min(seg.size());
                                seg.state = SegState::Completed;
                            }
                        }
                        if let Some(child_idx) = shortfall_child {
                            log_info!(
                                "[coordinator] task {} seg {} Done 短量（{} < 段大小），余量拆回 Pending 段 #{}",
                                task_id,
                                seg_index,
                                downloaded_bytes,
                                child_idx
                            );
                            persist_segment_change(
                                db, task_id, &segments, child_idx, Some(seg_index), true,
                            ).await;
                            send_split_event(
                                sink, task_id, seg_index, child_idx, &segments, false, scope,
                            );
                            rebuild_seg_states(&segments, &seg_states);
                        }
                        // 增量顺序合并：本段完成即交给合并线程（若它正好接上连续前缀）。
                        if let Some(seg) = segments.get(&seg_index) {
                            submit_completed_segment_to_merger(
                                &parts_merger,
                                &mut merged_seg_indices,
                                seg,
                            );
                        }

                        // Sync the coordinator's view of active segments'
                        // downloaded_bytes from the shared state (updated by
                        // workers in real-time) so that split-point calculations
                        // use current data, not stale initial values.
                        sync_downloaded_from_shared(&mut segments, &seg_states);

                        // Try to assign new work to this worker.
                        // 串行模式下：同一时刻只允许一个 worker 工作，
                        // 且不进行分段拆分（避免产生新的并发连接）。
                        // 动态计算最小拆分阈值：根据最近的实时吞吐量调整，
                        // 低速时更积极拆分，高速时保守避免 HTTP 请求开销。
                        {
                            let now = Instant::now();
                            if now.duration_since(last_throughput_time).as_millis() >= 500 {
                                let current_bytes = total_downloaded.load(Ordering::Relaxed);
                                let elapsed_total = download_started.elapsed().as_secs_f64();
                                let avg_throughput = if elapsed_total > 0.1 {
                                    current_bytes as f64 / elapsed_total
                                } else {
                                    0.0
                                };
                                // 拆分段的价值按「一条连接 0.5 秒的量」衡量：
                                // 用当前存活连接数把总吞吐折算成单连接速率。
                                let conns_now = worker_assign_txs
                                    .iter()
                                    .filter(|t| t.is_some())
                                    .count()
                                    .max(1);
                                current_min_split =
                                    dynamic_min_split_bytes(avg_throughput, conns_now);
                                // 手选线程时，低于 8 MB 的剩余段不再拆：每条新段都要
                                // 新建 TCP+TLS，服务端对新连接配速更低，拆得越碎越慢。
                                if fixed_concurrency {
                                    current_min_split = current_min_split.max(8 * 1024 * 1024);
                                }
                                last_throughput_time = now;
                            }
                        }

                        let assignment_min_split = if fixed_concurrency {
                            fixed_tail_rescue_min_split(
                                &segments,
                                (effective_total_bytes
                                    - total_downloaded.load(Ordering::Relaxed))
                                .max(0),
                                effective_total_bytes,
                                current_min_split,
                            )
                        } else {
                            current_min_split
                        };
                        let next_work = if serial_mode {
                            let other_active =
                                segments.values().any(|s| s.state == SegState::Active);
                            if other_active {
                                // 还有其他 worker 在下载 → 退休当前 worker，等它完成
                                None
                            } else {
                                // 无其他活跃连接 → 取一个 Pending 分段（不拆分）
                                find_next_pending_only(&mut segments)
                            }
                        } else if worker_assign_txs.iter().filter(|tx| tx.is_some()).count()
                            > allowed_workers
                        {
                            // 乘性降级后的【自然退休】：存活 worker 数超出当前额度，
                            // 本 worker 完成当前段后不再领新活——绝不 cancel 进行中
                            // 的连接，已下载进度零丢弃。
                            None
                        } else {
                            find_next_work(
                                &mut segments,
                                &mut next_index,
                                effective_total_bytes,
                                assignment_min_split,
                                split_cap,
                                split_budget > 0,
                            )
                        };

                        if let Some(next) = next_work {
                            let new_seg_idx = next.assignment.seg_index;
                            if next.split_parent.is_some() {
                                split_budget = split_budget.saturating_sub(1);
                            }

                            // Persist new/updated segments to DB.
                            if next.split_parent.is_some() {
                                persist_segment_change(
                                    db, task_id, &segments,
                                    new_seg_idx, next.split_parent, true,
                                ).await;
                            }

                            // Notify host about the split event (if this came from a split).
                            if let Some(parent_idx) = next.split_parent {
                                send_split_event(
                                    sink, task_id, parent_idx, new_seg_idx,
                                    &segments, false, scope,
                                );
                            }

                            // Update shared visualization state (segment count
                            // or ranges may have changed due to split).
                            rebuild_seg_states(&segments, &seg_states);

                            if let Some(Some(tx)) = worker_assign_txs.get(worker_id)
                                && tx.send(next.assignment).await.is_err() {
                                    // Worker died — reclaim segment.
                                    if let Some(seg) = segments.get_mut(&new_seg_idx) {
                                        seg.state = SegState::Pending;
                                    }
                                }
                        } else {
                            // No more work — retire this worker.
                            if let Some(slot) = worker_assign_txs.get_mut(worker_id) {
                                *slot = None;
                            }
                        }

                        // Check if all segments are done.
                        if all_done(&segments) {
                            for tx in &mut worker_assign_txs {
                                *tx = None;
                            }
                            break;
                        }
                    }

                    Some(WorkerEvent::Failed { worker_id, seg_index, error }) => {
                        // 段失败即其响应流已断；若正是开放式首段则解除跟踪
                        //（重派 assignment 均为闭区间，不再具备开放式语义）。
                        if open_ended_streaming == Some(seg_index) {
                            open_ended_streaming = None;
                        }
                        // --- 就地扩容：服务器自报真实大小 > 当前规划 ----------
                        // （BUG-HTTP-HINT-UNDERSIZED）hint 偏小/文件在下载中增长。
                        // 处理方式是【就地扩容】而非清空重下：延长预分配 → 追加
                        // 尾段 [旧 total, 真实 total) → 更新共享 planned_total →
                        // 给仍存活的 worker 重新派工。已下数据全部保留（区间对齐、
                        // 版本一致由 do_segment 守卫），代价与文件体积无关。
                        //
                        // 并发重复报告：两个 worker 的 206 可能同时携带同一个更大
                        // 分母，第二个 Failed 到达时扩容已完成（reported <=
                        // effective）——按 stale 处理：不烧配额、不进致命分支，
                        // 仅把失败段回 Pending 并重新派工（worker 重试时会从共享
                        // planned_total 读到新值，不再误报）。
                        if let DownloadError::TrueSizeLarger(reported) = &error {
                            let reported_total = *reported;
                            if reported_total > effective_total_bytes {
                                if direct_io {
                                    // 直写对齐布局无法就地扩容：旧文件尾残块（对齐填充到
                                    // 对齐长度）与新尾段首块共享同一个 1 MB 块，正在写盘
                                    // 的多路无缓冲写无法热切换。显式失败但保留数据与
                                    // DB 进度（下次重试会重新探测真实长度并续传）。
                                    log_info!(
                                        "[coordinator] task {} 直写模式遇到服务器自报文件增长 {} > {}，\
                                         对齐布局无法就地扩容，任务显式失败（数据保留，重试可续）",
                                        task_id,
                                        reported_total,
                                        effective_total_bytes
                                    );
                                    worker_cancel.cancel();
                                    if let Some(seg) = segments.get_mut(&seg_index) {
                                        seg.state = SegState::Pending;
                                    }
                                    for tx in &mut worker_assign_txs {
                                        *tx = None;
                                    }
                                    final_error =
                                        Some(DownloadError::TrueSizeLarger(reported_total));
                                    break;
                                }
                                if expansions >= MAX_SIZE_EXPANSIONS {
                                    // 配额耗尽：文件仍在增长/病态分母膨胀。显式
                                    // 失败（fail-loud），但【不清数据】——DB 段行
                                    // 与临时文件保留，重试时 resume 重新 probe。
                                    log_info!(
                                        "[coordinator] task {} 就地扩容已达上限 {}（服务器仍自报更大 \
                                         {} > {}），文件持续增长/分母异常，任务显式失败（数据保留可续）",
                                        task_id,
                                        MAX_SIZE_EXPANSIONS,
                                        reported_total,
                                        effective_total_bytes
                                    );
                                    worker_cancel.cancel();
                                    if let Some(seg) = segments.get_mut(&seg_index) {
                                        seg.state = SegState::Pending;
                                    }
                                    for tx in &mut worker_assign_txs {
                                        *tx = None;
                                    }
                                    final_error =
                                        Some(DownloadError::TrueSizeLarger(reported_total));
                                    break;
                                }
                                // 物理扩容临时文件（逻辑 EOF + 尽量物理分配）。
                                // 失败（如 ENOSPC）是致命错误：停 workers 上报。
                                if !use_parts {
                                    if let Err(e) =
                                        preallocate_file_len(dest, reported_total as u64, use_parts).await
                                    {
                                        log_info!(
                                            "[coordinator] task {} 就地扩容预分配失败: {}",
                                            task_id,
                                            e
                                        );
                                        worker_cancel.cancel();
                                        if let Some(seg) = segments.get_mut(&seg_index) {
                                            seg.state = SegState::Pending;
                                        }
                                        for tx in &mut worker_assign_txs {
                                            *tx = None;
                                        }
                                        final_error = Some(e);
                                        break;
                                    }
                                }
                                expansions += 1;
                                let old_total = effective_total_bytes;
                                let tail_idx = next_index;
                                next_index += 1;
                                segments.insert(
                                    tail_idx,
                                    LiveSegment {
                                        index: tail_idx,
                                        start_byte: old_total,
                                        end_byte: reported_total - 1,
                                        downloaded_bytes: 0,
                                        state: SegState::Pending,
                                    },
                                );
                                effective_total_bytes = reported_total;
                                planned_total.store(reported_total, Ordering::Relaxed);
                                persist_segment_change(
                                    db, task_id, &segments, tail_idx, None, true,
                                ).await;
                                if scope.owns_task_total {
                                    let _ = db
                                        .update_task_total_bytes(task_id, reported_total)
                                        .await;
                                }
                                rebuild_seg_states(&segments, &seg_states);
                                log_info!(
                                    "[coordinator] task {} 就地扩容（第 {}/{} 次）：规划 {} -> 服务器自报 \
                                     {}，追加尾段 #{} [{}, {}]，已下数据零丢弃",
                                    task_id,
                                    expansions,
                                    MAX_SIZE_EXPANSIONS,
                                    old_total,
                                    reported_total,
                                    tail_idx,
                                    old_total,
                                    reported_total - 1
                                );
                            } else {
                                log_info!(
                                    "[coordinator] task {} seg {} 滞后的 TrueSizeLarger（{} <= 已扩容 \
                                     {}），按 stale 重派",
                                    task_id,
                                    seg_index,
                                    reported_total,
                                    effective_total_bytes
                                );
                            }
                            // 失败段回 Pending，并给仍存活的 worker 重新派工
                            // （worker 对 TrueSizeLarger 保活等待新 assignment）。
                            if let Some(seg) = segments.get_mut(&seg_index) {
                                seg.state = SegState::Pending;
                            }
                            let verdict_ok = range_verdict.load(Ordering::Relaxed)
                                == RANGE_VERDICT_SUPPORTED;
                            let assignment_min_split = if fixed_concurrency {
                                fixed_tail_rescue_min_split(
                                    &segments,
                                    (effective_total_bytes
                                        - total_downloaded.load(Ordering::Relaxed))
                                    .max(0),
                                    effective_total_bytes,
                                    current_min_split,
                                )
                            } else {
                                current_min_split
                            };
                            let next_work = if !verdict_ok {
                                // Range 裁决未确认支持（hint 首枪 plain GET 抛出
                                // TrueSizeLarger 的路径）：绝不生成带 Range 的重派工
                                // ——配额型端点会被 bounded Range 作废 token。只允许
                                // 「从 0 起的零进度段」保持 plain GET 语义重飞；其余
                                // 段放回 Pending（该裁决下 ramp/proactive 均被门控，
                                // 若因此无工可派，存活性兜底会 fail-loud 保数据）。
                                match find_next_pending_only(&mut segments) {
                                    Some(mut nw) if nw.assignment.actual_start == 0 => {
                                        nw.assignment.open_ended = true;
                                        nw.assignment.no_range = true;
                                        Some(nw)
                                    }
                                    Some(nw) => {
                                        if let Some(seg) =
                                            segments.get_mut(&nw.assignment.seg_index)
                                        {
                                            seg.state = SegState::Pending;
                                        }
                                        None
                                    }
                                    None => None,
                                }
                            } else if serial_mode {
                                let other_active = segments.values()
                                    .any(|s| s.state == SegState::Active);
                                if other_active {
                                    None
                                } else {
                                    find_next_pending_only(&mut segments)
                                }
                            } else {
                                find_next_work(
                                    &mut segments,
                                    &mut next_index,
                                    effective_total_bytes,
                                    assignment_min_split,
                                    split_cap,
                                    split_budget > 0,
                                )
                            };
                            if let Some(next) = next_work {
                                let new_seg_idx = next.assignment.seg_index;
                            if next.split_parent.is_some() {
                                split_budget = split_budget.saturating_sub(1);
                            }
                                let redispatch_open = next.assignment.open_ended;
                                if next.split_parent.is_some() {
                                persist_segment_change(
                                    db, task_id, &segments,
                                    new_seg_idx, next.split_parent, true,
                                ).await;
                            }
                                if let Some(parent_idx) = next.split_parent {
                                    send_split_event(
                                        sink, task_id, parent_idx, new_seg_idx,
                                        &segments, false, scope,
                                    );
                                }
                                rebuild_seg_states(&segments, &seg_states);
                                if let Some(Some(tx)) = worker_assign_txs.get(worker_id) {
                                    if tx.send(next.assignment).await.is_err() {
                                        if let Some(seg) = segments.get_mut(&new_seg_idx) {
                                            seg.state = SegState::Pending;
                                        }
                                    } else if redispatch_open {
                                        // plain/开放式语义的重飞段重新成为可吸收的
                                        // 生命线（初始派工同款跟踪）。
                                        open_ended_streaming = Some(new_seg_idx);
                                    }
                                }
                            } else if let Some(slot) = worker_assign_txs.get_mut(worker_id) {
                                *slot = None;
                            }
                            continue;
                        }
                        // --- 多 CDN 节点可归因失败：回收段重派 ----------------
                        // worker 已在钉定租约上把节点可归因错误翻译为
                        // CdnNodeFailed（SYS 租约错误不经翻译，不会到达此臂），
                        // 且 NodePool 已完成降权/踢除——此处只需把段回 Pending
                        // 并重新派工：下一次租借自然避开劣质节点。节点池全灭时
                        // 租约退 SYS，其错误走原语义分支——本臂绝不可能把任务
                        // 拖入无限循环。派工逻辑与 TrueSizeLarger 重派完全同款
                        //（verdict / 串行模式门控一致）。
                        if let DownloadError::CdnNodeFailed(msg) = &error {
                            log_info!(
                                "[coordinator] task {} seg {} CDN 节点失败，回收重派: {}",
                                task_id,
                                seg_index,
                                msg
                            );
                            if let Some(seg) = segments.get_mut(&seg_index) {
                                seg.state = SegState::Pending;
                            }
                            let verdict_ok = range_verdict.load(Ordering::Relaxed)
                                == RANGE_VERDICT_SUPPORTED;
                            let assignment_min_split = if fixed_concurrency {
                                fixed_tail_rescue_min_split(
                                    &segments,
                                    (effective_total_bytes
                                        - total_downloaded.load(Ordering::Relaxed))
                                    .max(0),
                                    effective_total_bytes,
                                    current_min_split,
                                )
                            } else {
                                current_min_split
                            };
                            let next_work = if !verdict_ok {
                                match find_next_pending_only(&mut segments) {
                                    Some(mut nw) if nw.assignment.actual_start == 0 => {
                                        nw.assignment.open_ended = true;
                                        nw.assignment.no_range = true;
                                        Some(nw)
                                    }
                                    Some(nw) => {
                                        if let Some(seg) =
                                            segments.get_mut(&nw.assignment.seg_index)
                                        {
                                            seg.state = SegState::Pending;
                                        }
                                        None
                                    }
                                    None => None,
                                }
                            } else if serial_mode {
                                let other_active = segments.values()
                                    .any(|s| s.state == SegState::Active);
                                if other_active {
                                    None
                                } else {
                                    find_next_pending_only(&mut segments)
                                }
                            } else {
                                find_next_work(
                                    &mut segments,
                                    &mut next_index,
                                    effective_total_bytes,
                                    assignment_min_split,
                                    split_cap,
                                    split_budget > 0,
                                )
                            };
                            if let Some(next) = next_work {
                                let new_seg_idx = next.assignment.seg_index;
                            if next.split_parent.is_some() {
                                split_budget = split_budget.saturating_sub(1);
                            }
                                let redispatch_open = next.assignment.open_ended;
                                if next.split_parent.is_some() {
                                persist_segment_change(
                                    db, task_id, &segments,
                                    new_seg_idx, next.split_parent, true,
                                ).await;
                            }
                                if let Some(parent_idx) = next.split_parent {
                                    send_split_event(
                                        sink, task_id, parent_idx, new_seg_idx,
                                        &segments, false, scope,
                                    );
                                }
                                rebuild_seg_states(&segments, &seg_states);
                                if let Some(Some(tx)) = worker_assign_txs.get(worker_id) {
                                    if tx.send(next.assignment).await.is_err() {
                                        if let Some(seg) = segments.get_mut(&new_seg_idx) {
                                            seg.state = SegState::Pending;
                                        }
                                    } else if redispatch_open {
                                        open_ended_streaming = Some(new_seg_idx);
                                    }
                                } else if let Some(seg) = segments.get_mut(&new_seg_idx) {
                                    // worker 槽位已退休（竞态防御）：段回 Pending
                                    // 由存活 worker 的 Done 流程拾取。
                                    seg.state = SegState::Pending;
                                }
                            } else if let Some(slot) = worker_assign_txs.get_mut(worker_id) {
                                // 无工可派（串行模式他段在跑等）：退休本 worker，
                                // Pending 段由存活 worker 拾取（与既有重派同款）。
                                *slot = None;
                            }
                            continue;
                        }

                        // 失败处置分三类：
                        //   (1) 403/429/400 拒绝，且本 generation 还有其它请求在途；
                        //   (2) 任务已有可保留 Range 进度后偶发 200 全量响应；
                        //   (3) 当前 URL 全部拒绝、真·无 Range 或其它致命错误。
                        // (1)(2) 走串行降级：保数据、退休失败 worker、保活其它 worker；
                        // (3) 走 Path B：仅停 workers 并上报错误。
                        let is_range_err =
                            matches!(error, DownloadError::RangeNotSupported(_));
                        // 是否存在任何可保留进度；这里允许历史进度参与，只用于决定
                        // 重试/清盘，不用于学习跨任务域名连接上限。
                        let any_data = total_downloaded.load(Ordering::Relaxed) > 0;
                        // Active 只代表当前 generation 请求仍在途；Completed 是历史
                        // 状态，绝不能作为“当前还有其它连接”的证据。
                        let other_in_flight = has_other_in_flight(&segments, seg_index);

                        // Range 曾工作过却收到 RangeNotSupported，可按瞬时 200 处理以
                        // 保留进度；是否写域名 cap 仍由存活的已验证响应单独门控。
                        let transient_range = is_range_err && any_data;
                        let server_rejection = is_server_rejection(&error);
                        // 400 可参与当前任务降级，但语义宽泛，永不写域名连接缓存。
                        let conn_rejection = server_rejection || is_http_400(&error);
                        if (conn_rejection && other_in_flight) || transient_range {
                            // ---- 分级自适应降级 ----
                            // 第 1 次拒绝且存活连接充足：乘性减半连接额度，冻结扩容，
                            // 保留所有存活连接（超额部分完成当前段后自然退休）；
                            // 再次拒绝（或本就只有 <=2 条连接）才降到串行模式。
                            reject_strikes += 1;
                            freeze = FreezeState::Hard;
                            awaiting_ramp_eval = false;
                            probe_window = false;
                            let reason = if transient_range {
                                "transient-200"
                            } else {
                                "server-rejection"
                            };
                            let alive = worker_assign_txs
                                .iter()
                                .filter(|tx| tx.is_some())
                                .count();
                            if !serial_mode && reject_strikes == 1 && alive > 2 {
                                allowed_workers = (alive / 2).max(1);
                                log_info!(
                                    "[adaptive] task {} ramp down: {} -> {}, reason={}, \
                                     preserve_active=true",
                                    task_id,
                                    alive,
                                    allowed_workers,
                                    reason
                                );
                                // 仅当拒绝发生时有另一个【已验证响应】仍在传 body，
                                // 才能证明是连接压力而非签名 URL 整体失效。
                                if generation_evidence.can_learn_conn_cap(server_rejection) {
                                    record_domain_conn_cap_persist(
                                        url,
                                        allowed_workers as i32,
                                        db,
                                    );
                                }
                            } else if !serial_mode {
                                // ---- 降级为串行模式 ----
                                log_info!(
                                    "[coordinator] task {} seg {} 降级为串行模式 (reason={})",
                                    task_id,
                                    seg_index,
                                    reason
                                );
                                serial_mode = true;
                                // 同上：只凭历史 Completed 段或其它尚未收到响应的
                                // Active 请求，不能把整个域名投毒成 24h 单连接。
                                if generation_evidence.can_learn_conn_cap(server_rejection) {
                                    record_single_conn_domain_persist(url, db);
                                }
                            }

                            // 将失败分段标记为 Pending，等待串行下载
                            if let Some(seg) = segments.get_mut(&seg_index) {
                                seg.state = SegState::Pending;
                            }

                            // ---- 开放式首段吸收（连接配额自救）----
                            // 服务器拒绝新连接，但开放式首段的响应流仍活着：把
                            // 右侧【字节连续且零进度】的 Pending 段全部并入该段，
                            // 复用这条已建立的流下完整个文件，无需任何新请求。
                            // 这是配额型端点（fnOS multiple-download）唯一能下完
                            // 的方式。见 absorb_pending_into_open_stream。
                            absorb_pending_into_open_stream(
                                db,
                                task_id,
                                &mut segments,
                                &seg_states,
                                open_ended_streaming,
                                &reconnect_hostile,
                            )
                            .await;

                            // 退休当前失败的 worker（关闭其分配通道）
                            if let Some(slot) = worker_assign_txs.get_mut(worker_id) {
                                *slot = None;
                            }

                            // 安全检查：如果所有 worker 都已退休且无活跃分段，
                            // 说明服务器甚至拒绝单连接 → 多段路线无法继续。
                            let any_alive = worker_assign_txs.iter().any(|tx| tx.is_some())
                                || segments.values().any(|s| s.state == SegState::Active);
                            if !any_alive && !all_done(&segments) {
                                // 归一为 RangeNotSupported 上抛（run_download_inner
                                // 捕获后清盘回退单流 plain GET）的两种情形：
                                //   • any_data==0：从未有任何段拿到过 206/写入数据，
                                //     磁盘无可保留进度。Range 敌对的配额型端点
                                //     （fnOS multiple-download 对带 Range 的请求回
                                //     400，仅裸 GET 可用）唯一能下完的方式。
                                //   • 触发错误本身是 RangeNotSupported（瞬时 200
                                //     家族且重试打满）**且已下进度可忽略**（<
                                //     RANGE_FAMILY_DISCARD_MAX）：服务器持续对
                                //     Range 回 200 全量——plain GET 必然可用，丢弃
                                //     少量已下数据换一次性下完。
                                // 其余 any_data>0 的失败保留致命错误（fail-loud +
                                // 数据保留）：403/429/400 是配额/并发问题，清盘重下
                                // 反丢进度；深进度大文件即便是 200 家族也绝不清盘
                                // ——resume 重新 probe 后仍有机会多段续传，无条件
                                // 清盘会把 90% 进度的 4GB 文件整个重下。
                                let downloaded = total_downloaded.load(Ordering::Relaxed);
                                let range_family =
                                    matches!(error, DownloadError::RangeNotSupported(_));
                                let discard_ok = downloaded < RANGE_FAMILY_DISCARD_MAX;
                                final_error = Some(if !any_data || (range_family && discard_ok) {
                                    DownloadError::RangeNotSupported(format!(
                                        "every connection rejected ({error})"
                                    ))
                                } else {
                                    DownloadError::Other(format!(
                                        "服务器拒绝所有下载连接（包括单连接），无法继续下载：{error}"
                                    ))
                                });
                                break;
                            }

                            // 不 break、不 cancel — 让已建立连接的 active workers
                            // 继续下载。当它们完成后，Done 事件会触发串行分配剩余
                            // Pending 分段。
                        } else {
                            // Path B：真·无 Range 或其它致命错误。
                            // 只 cancel【子令牌】停 workers，【绝不】cancel 主令牌——
                            // run_download_inner 捕获 RangeNotSupported 后要用【存活的
                            // 主令牌】回退 download_single 单流；cancel 主令牌会让回退
                            // 瞬间命中 cancelled() 一个字节都下不了 → 任务永久卡死
                            // （历史致命 BUG）。真·无 Range 时 do_segment 已按
                            // any_data==0 记录主机单连接缓存，此处无需再记。
                            worker_cancel.cancel();
                            if let Some(seg) = segments.get_mut(&seg_index) {
                                seg.state = SegState::Pending;
                            }
                            for tx in &mut worker_assign_txs {
                                *tx = None;
                            }
                            if final_error.is_none() {
                                // 连接级拒绝（400/403/429）且从未下到任何字节：与上方
                                // "全员被拒"出口同理，归一为 RangeNotSupported 触发
                                // 单流 plain GET 回退（16 连接同时被拒时，最后一个失败
                                // 事件看到的其余段全是 Pending，走的是本分支而非上方）。
                                final_error = Some(if conn_rejection && !any_data {
                                    DownloadError::RangeNotSupported(format!(
                                        "every connection rejected, no byte ever served: {error}"
                                    ))
                                } else {
                                    error
                                });
                            }
                            break;
                        }
                    }

                    Some(WorkerEvent::RangeVerdict { supports_range }) => {
                        if supports_range {
                            // 首响应证实 Range 支持（206 或 Accept-Ranges: bytes）：
                            // ramp 裁决门放行，后续 tick 照常扩容多段；持久化标记，
                            // 此后 resume 走正常 probe 路径（写失败仅降级：resume
                            // 会再走一次保守启动，多花一次裁决，无正确性影响）。
                            let _ = db.set_task_range_verified(task_id, true).await;
                            log_info!(
                                "[coordinator] task {} hint 首响应确认 Range 支持，放行多段扩容",
                                task_id
                            );
                        } else {
                            // 首响应无 Range 能力证据：本任务判定为 Range 敌对/
                            // 未知（配额型端点对 bounded Range 一律 400 且作废
                            // token）。hint 任务规划期只建了一个覆盖全文件的段，
                            // 这条 plain GET 流就是唯一生命线：冻结扩容、抑制
                            // 主动拆分、提高停滞容忍（掐流重连必被拒）。吸收
                            // 调用兜底 resume 等存在多段的边角（通常为 no-op）。
                            log_info!(
                                "[coordinator] task {} hint 首响应无 Range 支持证据，\
                                 保持首段 plain GET 单流下完",
                                task_id
                            );
                            freeze = FreezeState::Hard;
                            conn_sensitive.store(true, Ordering::Relaxed);
                            reconnect_hostile.store(true, Ordering::Relaxed);
                            absorb_pending_into_open_stream(
                                db,
                                task_id,
                                &mut segments,
                                &seg_states,
                                open_ended_streaming,
                                &reconnect_hostile,
                            )
                            .await;
                        }
                    }

                    Some(WorkerEvent::OpenEndedEstablished) => {
                        // open-ended 首响应已通过校验：立即触发一次 ramp pass
                        // 放出机队，不必干等下一个 2s tick。
                        ramp_interval.reset_immediately();
                    }

                    None => {
                        // All workers dropped their event_tx — we're done.
                        break;
                    }
                }
            }

            // --- Proactive split timer ------------------------------------
            // Periodically pre-split the largest active segment to create a
            // Pending segment.  The next worker to finish picks it up via
            // find_next_work → Strategy 1 (Pending), skipping the expensive
            // split + DB-persist that would otherwise block the Done handler.
            _ = proactive_interval.tick() => {
                // conn_sensitive：一旦观察到服务器对 Range 返回非 206（见 do_segment 置位处），
                // 停止【主动拆分】以降低连接 churn（reactive 拆分仍保留做尾段抢救）。
                // range_verdict：hint 任务在首响应裁决前/裁决为不支持时，绝不拆分——
                // 拆分会临时缩小首段共享预算，在「响应头已到、UNSUPPORTED 事件仍在
                // 途中」的窗口里可能让首段 plain GET 流被旧预算提前截断。
                if !serial_mode
                    && !fixed_concurrency
                    && !conn_sensitive.load(Ordering::Relaxed)
                    && range_verdict.load(Ordering::Relaxed) == RANGE_VERDICT_SUPPORTED
                    && !all_done(&segments)
                {
                    sync_downloaded_from_shared(&mut segments, &seg_states);
                    // Try proactive split at the normal threshold first; if that fails
                    // (last segment has < current_min_split but >= TAIL_MIN_SPLIT_BYTES
                    // remaining), also try the tail micro threshold so the proactive
                    // timer covers the full range from current_min_split down to 64 KB.
                    let work = try_proactive_split(
                        &mut segments,
                        &mut next_index,
                        current_min_split,
                            split_cap,
                        )
                    .or_else(|| {
                        if current_min_split > TAIL_MIN_SPLIT_BYTES {
                            // Mirror the straggler guard from find_next_work Strategy 3:
                            // only pre-create a pending micro-segment when there is a
                            // genuine outlier (largest active segment ≥ 2 × TAIL_MIN_SPLIT_BYTES).
                            // Pre-splitting equally-small segments would prime idle workers
                            // to cascade-split the tail and retire en-masse at 99%.
                            let max_remaining = segments
                                .values()
                                .filter(|s| s.state == SegState::Active)
                                .map(|s| s.remaining())
                                .max()
                                .unwrap_or(0);
                            if max_remaining >= 2 * TAIL_MIN_SPLIT_BYTES {
                                try_proactive_split(
                                    &mut segments,
                                    &mut next_index,
                                    TAIL_MIN_SPLIT_BYTES,
                            split_cap,
                        )
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    });
                    if let Some(next) = work {
                        let new_seg_idx = next.assignment.seg_index;
                            if next.split_parent.is_some() {
                                split_budget = split_budget.saturating_sub(1);
                            }
                        if next.split_parent.is_some() {
                                persist_segment_change(
                                    db, task_id, &segments,
                                    new_seg_idx, next.split_parent, true,
                                ).await;
                            }
                        if let Some(parent_idx) = next.split_parent {
                            send_split_event(
                                sink, task_id, parent_idx, new_seg_idx,
                                &segments, true, scope,
                            );
                        }
                        rebuild_seg_states(&segments, &seg_states);
                    }
                }
            }

            // --- Adaptive ramp timer -------------------------------------
            // 渐进启动 + 自适应扩容：每个窗口测一次总吞吐；上次扩容有净收益且
            // 无拒绝/连接敏感信号时倍增连接额度，否则软/硬冻结；随后按额度
            // 补充 worker（优先领 Pending 段，否则拆分最大 Active 段）。
            _ = ramp_interval.tick() => {
                let now = Instant::now();
                let bytes = total_downloaded.load(Ordering::Relaxed);

                // 槽位对账：worker task 可能未经事件通道即消亡（panic 展开、
                // Done 派工时 send 失败但槽位仍为 Some 的历史缝隙）。以
                // JoinHandle::is_finished 为准清掉死槽位，否则 alive 永远
                // 高估，下方存活性兜底永不触发，任务会无错误地永久停滞。
                for (tx, h) in worker_assign_txs.iter_mut().zip(worker_handles.iter()) {
                    if tx.is_some() && h.as_ref().is_none_or(|h| h.is_finished()) {
                        *tx = None;
                    }
                }
                let mut alive = worker_assign_txs.iter().filter(|t| t.is_some()).count();

                // 同源并发公平预算：任务数变化（另一同源任务开始/结束）时，按
                // floor(26 / N) 重算本任务额度。缩额度不打断在途连接——多余
                // worker 在完成当前段后由 Done 派工的额度检查自然退休；固定并发
                // 档在其它任务退出后把额度提回用户设定。
                let share_target = host_share_limit(host_guard.host.as_deref())
                    .map_or(base_worker_cap, |share| base_worker_cap.min(share));
                if share_target != worker_cap {
                    let old_worker_cap = worker_cap;
                    worker_cap = share_target;
                    if fixed_concurrency {
                        let old_allowed = allowed_workers;
                        allowed_workers = worker_cap;
                        if allowed_workers != old_allowed {
                            log_info!(
                                "[host-budget] task {} 同源额度调整 {} -> {}，允许并发 {} -> {}",
                                task_id,
                                old_worker_cap,
                                worker_cap,
                                old_allowed,
                                allowed_workers
                            );
                        }
                    } else if allowed_workers > worker_cap {
                        allowed_workers = worker_cap;
                        log_info!(
                            "[host-budget] task {} 同源额度调整 {} -> {}，允许并发收紧到 {}",
                            task_id,
                            old_worker_cap,
                            worker_cap,
                            allowed_workers
                        );
                    }
                }

                // 短窗口守卫（open-ended 即时放队后常见）：只做对账 + 按当前
                // 额度补队，跳过吞吐采样/评估/shrink/扩容，且不推进 ramp_last_*
                // ——保证下个整窗测速干净。awaiting 顺延到下个整窗消费。
                let dt_ms = now.duration_since(ramp_last_time).as_millis();
                if dt_ms < RAMP_MIN_EVAL_WINDOW_MS {
                    let range_ok =
                        range_verdict.load(Ordering::Relaxed) == RANGE_VERDICT_SUPPORTED;
                    if !serial_mode && !all_done(&segments) && range_ok {
                        while alive < allowed_workers {
                            sync_downloaded_from_shared(&mut segments, &seg_states);
                            let assignment_min_split = if fixed_concurrency {
                                fixed_tail_rescue_min_split(
                                    &segments,
                                    (effective_total_bytes
                                        - total_downloaded.load(Ordering::Relaxed))
                                    .max(0),
                                    effective_total_bytes,
                                    current_min_split,
                                )
                            } else {
                                current_min_split
                            };
                            let Some(next) = find_next_work(
                                &mut segments,
                                &mut next_index,
                                effective_total_bytes,
                                assignment_min_split,
                                split_cap,
                                split_budget > 0,
                            ) else {
                                break;
                            };
                            let new_seg_idx = next.assignment.seg_index;
                            if next.split_parent.is_some() {
                                split_budget = split_budget.saturating_sub(1);
                            }
                            if next.split_parent.is_some() {
                                persist_segment_change(
                                    db, task_id, &segments,
                                    new_seg_idx, next.split_parent, true,
                                ).await;
                            }
                            if let Some(parent_idx) = next.split_parent {
                                send_split_event(
                                    sink, task_id, parent_idx, new_seg_idx,
                                    &segments, false, scope,
                                );
                            }
                            rebuild_seg_states(&segments, &seg_states);
                            let worker_id = worker_assign_txs.len();
                            let (assign_tx, handle) = ctx.spawn(worker_id);
                            if assign_tx.try_send(next.assignment).is_err() {
                                if let Some(seg) = segments.get_mut(&new_seg_idx) {
                                    seg.state = SegState::Pending;
                                }
                                break;
                            }
                            worker_assign_txs.push(Some(assign_tx));
                            worker_handles.push(Some(handle));
                            alive += 1;
                        }
                    }
                    if alive == 0 && !all_done(&segments) {
                        log_info!(
                            "[coordinator] task {} 所有 worker 已退出但任务未完成，退出事件循环",
                            task_id
                        );
                        break;
                    }
                    continue;
                }

                // 1. 测量本窗口总吞吐（独立采样窗口，与 min_split 采样解耦）。
                let elapsed = now.duration_since(ramp_last_time).as_secs_f64();
                let throughput = if elapsed > 0.0 {
                    (bytes - ramp_last_bytes).max(0) as f64 / elapsed
                } else {
                    0.0
                };
                ramp_last_bytes = bytes;
                ramp_last_time = now;

                // 本地写盘停顿证据（本窗口增量）：worker 的单次 write/flush 阻塞
                // 超过 IO_STALL_THRESHOLD_MS 即计一次。有停顿时本窗口的吞吐下降
                // 不可归因于服务器 —— 它是本地磁盘/页缓存问题，降并发只会让它更慢。
                let io_stalls_now = io_stall_events();
                let io_stalled = io_stalls_now > ramp_last_io_stalls;
                ramp_last_io_stalls = io_stalls_now;
                // 本 tick 是否刚消费过扩容评估（避免同一窗口对崩塌重复计数）。
                let mut collapse_handled_this_tick = false;

                // 性能探针：ramp 窗口采样（默认关闭，零开销）。
                if crate::perf_probe::enabled() {
                    let sample = crate::perf_probe::RampSample {
                        alive,
                        allowed: allowed_workers,
                        cap: worker_cap,
                        window_mbps: throughput / 1_000_000.0,
                        total_mbps: crate::perf_probe::total_bytes() as f64 / 1_000_000.0,
                    };
                    let line = sample.format();
                    log_info!("{line}");
                    crate::perf_probe::record_event(line);
                    // 全局相位累计（写路径各阶段的累计耗时）——定位阻塞点。
                    let totals = crate::perf_probe::phase_totals();
                    let tline = totals.format("global");
                    log_info!("{tline}");
                    crate::perf_probe::record_event(tline);
                }

                // Soft 冷却计时：仅完整 tick 累加（短窗口不进此路径）。
                if !awaiting_ramp_eval
                    && let FreezeState::Soft {
                        ref mut ticks_waited,
                        ..
                    } = freeze
                {
                    *ticks_waited = ticks_waited.saturating_add(1);
                }

                // ---- ProxyMode::Auto：慢任务的代理采样/热切换钩子 ----
                // 观察值全部取自本 tick 现成状态，零新增统计；状态机内部
                // off-loop 采样，本调用只做守卫判定/结果落地，不阻塞事件循环。
                if let Some(state) = auto_switch.as_mut() {
                    let obs = crate::auto_proxy::TickObs {
                        throughput_bps: throughput,
                        alive,
                        remaining_bytes: effective_total_bytes.saturating_sub(bytes),
                        limiter_active: speed_limiter.limit() > 0,
                        conn_sensitive: conn_sensitive.load(Ordering::Relaxed),
                    };
                    state
                        .on_ramp_tick(
                            obs, &nodes, db, sink, task_id, url, spec, etag, last_modified,
                        )
                        .await;
                }

                // 正面学习采样：本窗口以 alive 条连接产生了真实吞吐且全程无
                // 拒绝/降级/连接敏感信号 → 该规模已被服务器实际接受。
                if throughput > 0.0
                    && reject_strikes == 0
                    && !serial_mode
                    && !conn_sensitive.load(Ordering::Relaxed)
                    && alive > proven_scale
                {
                    proven_scale = alive;
                }

                // Range 裁决门（hint 模式）：首响应未到（UNKNOWN）或已判不支持
                // （UNSUPPORTED，吸收合并已由 RangeVerdict 事件完成）时，跳过
                // 扩容与补充——裁决前绝不发出任何带 Range 的请求。
                let range_ok =
                    range_verdict.load(Ordering::Relaxed) == RANGE_VERDICT_SUPPORTED;
                if !serial_mode && !all_done(&segments) && range_ok {
                    // 尾部判据：进入尾部即冻结连接额度、短路
                    // 自适应 collapse/shrink/expand，绝不因尾部固有的吞吐下降收缩
                    // 连接或学习域名上限；补 worker 循环仍按当前额度死磕剩余字节。
                    let remaining = (effective_total_bytes - bytes).max(0);
                    let tail = is_tail(remaining, worker_cap, effective_total_bytes);
                    let mut shrunk_this_tick = false;
                    // 本 tick 判定的崩塌回滚（目标规模, 崩塌前吞吐, 是否有拒绝证据）。
                    // 与上面同一变量名区分：这是 tick 级待执行动作。
                    let mut collapse_rollback: Option<(usize, f64, bool)> = None;
                    if tail {
                        // 丢弃待评估的扩容：清 awaiting_ramp_eval 使下方 collapse
                        // 评估短路（不回滚、不写域名缓存、不改 freeze）。
                        awaiting_ramp_eval = false;
                        probe_window = false;
                    }
                    // 2. 评估上一次扩容/试探的效果。
                    // 固定并发模式没有扩容/试探，此段整体短路。
                    if !fixed_concurrency && awaiting_ramp_eval {
                        // 慢启动宽限窗：扩容后首个窗口被新连接 slow-start 拖累，
                        // 跳过采样与判定，保留 awaiting 状态让下个整窗干净测量。
                        if ramp_warmup_ticks > 0 {
                            ramp_warmup_ticks -= 1;
                        } else {
                        awaiting_ramp_eval = false;
                        let was_probe = probe_window;
                        probe_window = false;
                        let verdict = ramp_verdict(pre_grow_throughput, throughput);
                        if was_probe {
                            // 试探窗：Improved → 恢复 Active；Freeze/Collapse → 回滚
                            // 且**绝不写域名缓存**（试探崩塌 ≠ 真 Collapse）。
                            let attempts = match freeze {
                                FreezeState::Soft { attempts, .. } => attempts,
                                _ => 0,
                            };
                            let cooldown = match freeze {
                                FreezeState::Soft { cooldown, .. } => cooldown,
                                _ => RAMP_SOFT_PROBE_COOLDOWN_TICKS,
                            };
                            let (next, rollback) =
                                soft_probe_eval_transition(verdict, attempts, cooldown);
                            freeze = next;
                            if rollback {
                                let old = allowed_workers;
                                allowed_workers = pre_grow_workers.max(1);
                                beneficial_scale = beneficial_scale.min(allowed_workers);
                                log_info!(
                                    "[adaptive] task {} 软试探回滚：{} -> {}（verdict={:?}）",
                                    task_id,
                                    old,
                                    allowed_workers,
                                    verdict
                                );
                            } else {
                                // Improved：恢复正常倍增，受益规模同步到当前额度。
                                beneficial_scale = allowed_workers;
                                log_info!(
                                    "[adaptive] task {} 软试探成功：{} conns，恢复倍增扩容",
                                    task_id,
                                    allowed_workers
                                );
                            }
                        } else {
                            match verdict {
                                RampVerdict::Improved => {
                                    beneficial_scale = allowed_workers;
                                }
                                RampVerdict::Collapse => {
                                    // 崩塌回滚的可靠证据门槛（见 RAMP_COLLAPSE_STRIKES /
                                    // IO_STALL_THRESHOLD_MS）：本窗口只登记观察证据，真正
                                    // 回滚由下方 2d 统一执行（与观察窗确认共用一段逻辑）。
                                    let rejection_backed =
                                        reject_strikes > 0 || conn_sensitive.load(Ordering::Relaxed);
                                    collapse_watch_workers =
                                        collapse_watch_workers.max(pre_grow_workers.max(1));
                                    if collapse_watch_baseline <= 0.0 {
                                        collapse_watch_baseline = pre_grow_throughput;
                                    }
                                    collapse_handled_this_tick = true;
                                    if io_stalled {
                                        // 本窗口有本地写盘停顿时序证据 → 判决搁置：不计数、
                                        // 不回滚，等下个干净窗口重新观察（吞吐下降是本地磁盘
                                        // 造成的，降并发只会更慢）。
                                        collapse_strikes = 0;
                                        freeze = freeze_verdict_next_state(soft_probe_task_used);
                                        log_info!(
                                            "[adaptive] task {} collapse 判决搁置：本窗口存在本地写盘停顿\
                                             （write/flush 单次阻塞 >= {}ms），throughput {:.0} B/s，不回滚",
                                            task_id,
                                            IO_STALL_THRESHOLD_MS,
                                            throughput
                                        );
                                    } else {
                                        collapse_strikes += 1;
                                        if rejection_backed
                                            || collapse_strikes >= RAMP_COLLAPSE_STRIKES
                                        {
                                            collapse_rollback = Some((
                                                collapse_watch_workers,
                                                collapse_watch_baseline,
                                                rejection_backed,
                                            ));
                                        } else {
                                            freeze =
                                                freeze_verdict_next_state(soft_probe_task_used);
                                            log_info!(
                                                "[adaptive] task {} ramp collapse 观察窗 {}/{}：throughput \
                                                 {:.0} -> {:.0} B/s，暂不回滚（回滚需连续证据）",
                                                task_id,
                                                collapse_strikes,
                                                RAMP_COLLAPSE_STRIKES,
                                                collapse_watch_baseline,
                                                throughput
                                            );
                                        }
                                    }
                                }
                                RampVerdict::Freeze => {
                                    // 探索期：起步 hint 已被越过时回滚到扩容前规模
                                    // （多余 worker 自然退休），不写域名缓存。
                                    // fresh ramp（无 hint 或未越过 hint）停在扩容后规模。
                                    if start_hint.is_some_and(|h| pre_grow_workers >= h) {
                                        let old = allowed_workers;
                                        allowed_workers = pre_grow_workers.max(1);
                                        beneficial_scale =
                                            beneficial_scale.min(allowed_workers);
                                        log_info!(
                                            "[adaptive] task {} ramp freeze 回滚：{} -> {} \
                                             （pre_grow≥start_hint，不写域名缓存）",
                                            task_id,
                                            old,
                                            allowed_workers
                                        );
                                    }
                                    freeze = freeze_verdict_next_state(soft_probe_task_used);
                                    log_info!(
                                        "[adaptive] task {} ramp freeze at {} conns: throughput \
                                         {:.0} -> {:.0} B/s (no gain, state={:?})",
                                        task_id,
                                        allowed_workers,
                                        pre_grow_throughput,
                                        throughput,
                                        freeze
                                    );
                                }
                            }
                        }
                        }
                    }

                    // 2b. 持续劣化收缩：以峰值窗口吞吐为参照。仅在非扩容评估期
                    //     （冻结后或额度已到顶——起步即被惩罚时扩容评估从未发生）
                    //     且存活数恰等于额度时计数：alive < allowed 是下载尾声
                    //     （worker 自然退休），alive > allowed 是回滚/收缩后的
                    //     过渡期（多余连接尚未退光、惩罚尚未解除），两者的低吞吐
                    //     都不是当前额度的责任。收缩不写域名缓存——单窗口证据
                    //     弱于扩容前后的直接对照，误学习会让同域名 24h 内全部降速。
                    //
                    //     峰值随时间衰减：启动瞬间的突发窗口（页缓存/链路 burst）
                    //     不该永久钉死参照系。每 tick 乘 RAMP_PEAK_DECAY，惩罚
                    //     检测只需 2 个窗口（4s），衰减对灵敏度无感。
                    let freeze_for_shrink = !matches!(freeze, FreezeState::Active);
                    peak_throughput *= RAMP_PEAK_DECAY;
                    if throughput > peak_throughput {
                        peak_throughput = throughput;
                        shrink_strikes = 0;
                    } else if !fixed_concurrency
                        && !tail
                        // 本地写盘停顿窗口不作收缩证据（吞吐下降不可归因于服务器）。
                        && !io_stalled
                        && should_shrink(
                            throughput,
                            peak_throughput,
                            allowed_workers,
                            worker_cap,
                            alive,
                            freeze_for_shrink,
                            awaiting_ramp_eval,
                        )
                    {
                        shrink_strikes += 1;
                        if shrink_strikes >= RAMP_SHRINK_STRIKES {
                            shrink_strikes = 0;
                            let old = allowed_workers;
                            allowed_workers = (allowed_workers / 2).max(1);
                            beneficial_scale = beneficial_scale.min(allowed_workers);
                            shrunk_this_tick = true;
                            // 收缩后至少进入 Soft 冷却，避免下一完整 tick 立即倍增回
                            // 原额度；冷却/试探期间仍劣化则升级 Hard。
                            freeze = sustained_shrink_next_state(freeze, soft_probe_task_used);
                            log_info!(
                                "[adaptive] task {} sustained degradation shrink: {} -> {} \
                                 conns, throughput {:.0} B/s < peak {:.0} × {:.2}",
                                task_id,
                                old,
                                allowed_workers,
                                throughput,
                                peak_throughput,
                                RAMP_COLLAPSE_FACTOR
                            );
                        }
                    } else {
                        shrink_strikes = 0;
                    }

                    // 2c. 崩塌观察窗的持续确认：扩容后单窗跌破崩塌线不足以回滚，
                    //     连续 RAMP_COLLAPSE_STRIKES 个【无本地写盘停顿】的窗口都跌破
                    //     才构成「服务器惩罚性限速」的可靠证据（见 RAMP_COLLAPSE_STRIKES）。
                    if !fixed_concurrency
                        && collapse_watch_workers > 0
                        && !collapse_handled_this_tick
                        && !tail
                    {
                        if io_stalled {
                            collapse_strikes = 0;
                            log_info!(
                                "[adaptive] task {} collapse 观察窗撤销：本窗口存在本地写盘停顿（IO 证据）",
                                task_id
                            );
                        } else if throughput < collapse_watch_baseline * RAMP_COLLAPSE_FACTOR {
                            collapse_strikes += 1;
                            if collapse_strikes >= RAMP_COLLAPSE_STRIKES {
                                collapse_rollback = Some((
                                    collapse_watch_workers,
                                    collapse_watch_baseline,
                                    reject_strikes > 0 || conn_sensitive.load(Ordering::Relaxed),
                                ));
                            } else {
                                log_info!(
                                    "[adaptive] task {} ramp collapse 观察窗 {}/{}：throughput {:.0} B/s \
                                     < {:.0} x {:.2}，继续观察",
                                    task_id,
                                    collapse_strikes,
                                    RAMP_COLLAPSE_STRIKES,
                                    throughput,
                                    collapse_watch_baseline,
                                    RAMP_COLLAPSE_FACTOR
                                );
                            }
                        } else {
                            // 吞吐回到崩塌线上 → 单窗抖动，撤销观察，绝不回滚。
                            collapse_watch_workers = 0;
                            collapse_watch_baseline = 0.0;
                            collapse_strikes = 0;
                            log_info!(
                                "[adaptive] task {} 单窗抖动已排除：throughput 回到 {:.0} B/s（高于崩塌线），不回滚",
                                task_id,
                                throughput
                            );
                        }
                    }

                    // 2d. 执行崩塌回滚（唯一携带域名缓存写入的路径之一，且仅在有
                    //     拒绝类证据时写缓存）。
                    if let Some((target, baseline, rejection_backed)) = collapse_rollback {
                        freeze = FreezeState::Hard;
                        let old = allowed_workers;
                        // 只降不升：观察期间若已发生过收缩，绝不因回滚把额度抬回去。
                        allowed_workers = target.max(1).min(old);
                        beneficial_scale = beneficial_scale.min(allowed_workers);
                        // 多余 worker 完成当前段后经 Done 派工的额度检查自然退休；
                        // 进行中的连接与已下数据零丢弃。
                        //
                        // LunathBox 偏差（上游无条件记忆）：域名 cap 持久化必须有
                        // 【服务器拒绝类证据】佐证（403/429 拒绝 strike 或连接敏感
                        // 信号）。纯吞吐崩塌不写缓存——瓶颈链路上有其它下载器
                        // （IDM/浏览器/另一任务）争抢时本任务吞吐同样会骤降，误记
                        // 低值会让同域名此后 24h 全部以低并发起步（竞争性塌缩被
                        // 当成惩罚性限速永久学习，越用越慢）。
                        if rejection_backed {
                            record_domain_conn_cap_persist(url, allowed_workers as i32, db);
                        }
                        log_info!(
                            "[adaptive] task {} ramp collapse rollback: {} -> {} \
                             conns, throughput {:.0} -> {:.0} B/s{}",
                            task_id,
                            old,
                            allowed_workers,
                            baseline,
                            throughput,
                            if rejection_backed {
                                "（回滚并记入域名上限）".to_string()
                            } else {
                                "（回滚；连续窗口证据，无拒绝证据，不写域名缓存）".to_string()
                            }
                        );
                        collapse_strikes = 0;
                        collapse_watch_workers = 0;
                        collapse_watch_baseline = 0.0;
                    }
                    // 3.+4. 补充与扩容（顺序敏感）：先把存活数补齐到当前额度，
                    //    再用【补齐后】的存活数判定扩容/软试探，扩容成功后立刻
                    //    补充新增额度。扩容每 tick 至多一次。
                    let mut expanded_this_tick = false;
                    loop {
                        // 按额度补充 worker：与 Done 派工同一逻辑（Pending 优先，
                        // 否则拆分最大 Active 段），启动与扩容共用 ctx.spawn 路径。
                        while alive < allowed_workers {
                            sync_downloaded_from_shared(&mut segments, &seg_states);
                            let assignment_min_split = if fixed_concurrency {
                                fixed_tail_rescue_min_split(
                                    &segments,
                                    (effective_total_bytes
                                        - total_downloaded.load(Ordering::Relaxed))
                                    .max(0),
                                    effective_total_bytes,
                                    current_min_split,
                                )
                            } else {
                                current_min_split
                            };
                            let Some(next) = find_next_work(
                                &mut segments,
                                &mut next_index,
                                effective_total_bytes,
                                assignment_min_split,
                                split_cap,
                                split_budget > 0,
                            ) else {
                                break;
                            };
                            let new_seg_idx = next.assignment.seg_index;
                            if next.split_parent.is_some() {
                                split_budget = split_budget.saturating_sub(1);
                            }
                            if next.split_parent.is_some() {
                                persist_segment_change(
                                    db, task_id, &segments,
                                    new_seg_idx, next.split_parent, true,
                                ).await;
                            }
                            if let Some(parent_idx) = next.split_parent {
                                send_split_event(
                                    sink, task_id, parent_idx, new_seg_idx,
                                    &segments, false, scope,
                                );
                            }
                            rebuild_seg_states(&segments, &seg_states);
                            let worker_id = worker_assign_txs.len();
                            let (assign_tx, handle) = ctx.spawn(worker_id);
                            // channel 刚创建（容量 4），try_send 不可能失败；防御回退。
                            if assign_tx.try_send(next.assignment).is_err() {
                                if let Some(seg) = segments.get_mut(&new_seg_idx) {
                                    seg.state = SegState::Pending;
                                }
                                break;
                            }
                            worker_assign_txs.push(Some(assign_tx));
                            worker_handles.push(Some(handle));
                            alive += 1;
                        }

                        if expanded_this_tick || tail || shrunk_this_tick || fixed_concurrency {
                            break;
                        }

                        // 软冻结 +1 试探（评估/shrink 之后、正常倍增之前）。
                        if soft_probe_ready(
                            freeze,
                            tail,
                            range_ok,
                            serial_mode,
                            conn_sensitive.load(Ordering::Relaxed),
                            reject_strikes,
                            alive,
                            allowed_workers,
                            worker_cap,
                            soft_probe_task_used,
                        ) {
                            pre_grow_throughput = throughput;
                            pre_grow_workers = allowed_workers;
                            awaiting_ramp_eval = true;
                            probe_window = true;
                            ramp_warmup_ticks = 1;
                            soft_probe_task_used =
                                soft_probe_task_used.saturating_add(1);
                            let old = allowed_workers;
                            allowed_workers = (allowed_workers + 1).min(worker_cap);
                            expanded_this_tick = true;
                            log_info!(
                                "[adaptive] task {} 软解冻试探：{} -> {}",
                                task_id,
                                old,
                                allowed_workers
                            );
                            continue;
                        }

                        // 正常倍增扩容：仅 Active 时 should_expand 的 frozen=false。
                        let expand_frozen = !matches!(freeze, FreezeState::Active);
                        if !should_expand(
                            expand_frozen,
                            conn_sensitive.load(Ordering::Relaxed),
                            alive,
                            allowed_workers,
                            worker_cap,
                            shrunk_this_tick,
                        ) {
                            break;
                        }
                        pre_grow_throughput = throughput;
                        pre_grow_workers = allowed_workers;
                        awaiting_ramp_eval = true;
                        probe_window = false;
                        ramp_warmup_ticks = 1;
                        let old = allowed_workers;
                        allowed_workers = (allowed_workers * 2).min(worker_cap);
                        expanded_this_tick = true;
                        log_info!(
                            "[adaptive] task {} ramp up: {} -> {} (cap={}), \
                             throughput={:.0} B/s, range_ok=true",
                            task_id,
                            old,
                            allowed_workers,
                            worker_cap,
                            throughput
                        );
                    }
                }

                // 5. 存活性兜底：ctx 持有 event_tx，worker 全部退出（如 panic）
                //    不再触发 channel 关闭。若无存活 worker、任务未完成且上面的
                //    补充循环也无法开工，退出事件循环——交由第 8 步完整性检查
                //    报错，与旧实现 channel-close 路径语义等价。
                if alive == 0 && !all_done(&segments) {
                    log_info!(
                        "[coordinator] task {} 所有 worker 已退出但任务未完成，退出事件循环",
                        task_id
                    );
                    break;
                }
            }

            // --- UI progress snapshot ------------------------------------
            // 单点汇总：字段与原 worker 内 200ms 上报完全一致（status=1、
            // downloaded_bytes = total_downloaded + scope.base、total_bytes 取
            // total_override 或 planned_total、segment_details 经 map_snapshot）。
            _ = ui_interval.tick() => {
                let current_total = total_downloaded.load(Ordering::Relaxed);
                let snapshot = seg_states
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                let report_total = if scope.total_override > 0 {
                    scope.total_override
                } else {
                    planned_total.load(Ordering::Relaxed)
                };
                let _ = progress_tx
                    .send(ProgressUpdate {
                        task_id: task_id.to_string(),
                        downloaded_bytes: current_total + scope.base,
                        total_bytes: report_total,
                        status: 1,
                        error_message: String::new(),
                        file_name: String::new(),
                        segment_details: Some(scope.map_snapshot(snapshot)),
                        // 真实存活 worker 数（连接数上限由 allowed_workers 约束）。
                        // 界面「活跃连接」显示以本值为准，不再拿分段总数推算。
                        active_conns: worker_assign_txs.iter().filter(|t| t.is_some()).count()
                            as i32,
                        ..Default::default()
                    })
                    .await;
            }

            // --- Durable segment progress batch flush --------------------
            // 抽干 worker 侧 durable 水位，过滤 Completed/未知段后一次事务批量写。
            // 完成写仍由 worker 覆盖 fsync 后立即落库，不经本通道。
            _ = db_flush_interval.tick() => {
                let rows = take_durable_progress_rows(&durable_progress, &segments);
                if !rows.is_empty()
                    && let Err(e) = db
                        .update_segments_progress_batch(task_id, spawn_gen, &rows)
                        .await
                {
                    log_info!(
                        "[coordinator] task {} durable batch flush failed (non-fatal): {}",
                        task_id,
                        e
                    );
                }
            }

        }
    }

    // ----- 7. Wait for all worker tasks to finish ---------------------------
    let t_final = Instant::now();
    for handle in &mut worker_handles {
        if let Some(h) = handle.take() {
            let _ = h.await;
        }
    }
    log_info!("[dl-perf] final workers_joined t={}ms", t_final.elapsed().as_millis());

    // 抽干剩余 durable 水位（循环退出后 interval 不再 tick）。
    {
        let rows = take_durable_progress_rows(&durable_progress, &segments);
        if !rows.is_empty()
            && let Err(e) = db
                .update_segments_progress_batch(task_id, spawn_gen, &rows)
                .await
        {
            log_info!(
                "[coordinator] task {} final durable batch failed (non-fatal): {}",
                task_id,
                e
            );
        }
    }

    if let Some(err) = final_error {
        if use_parts {
            // 用户主动暂停/取消：已完成分段在热路径未 fsync，这里补做并持久化
            // 进度，保证 resume 直接跳过这些分段而不是整任务重下。
            if matches!(err, DownloadError::Cancelled) && parts_merger.is_some() {
                sync_downloaded_from_shared(&mut segments, &seg_states);
                persist_synced_completed_parts(db, task_id, spawn_gen, dest, &segments).await;
            }
            if let Some(m) = parts_merger.take() {
                let _ = tokio::task::spawn_blocking(move || m.abort()).await;
            }
        }
        return Err(err);
    }

    // ----- 8. Final verification --------------------------------------------
    // Sync one last time to get the most accurate downloaded_bytes.
    sync_downloaded_from_shared(&mut segments, &seg_states);

    let seg_total: i64 = segments.values().map(|s| s.downloaded_bytes).sum();
    if seg_total < effective_total_bytes {
        if let Some(m) = parts_merger.take() {
            let _ = tokio::task::spawn_blocking(move || m.abort()).await;
        }
        return Err(DownloadError::Other(format!(
            "coordinator: incomplete download, segments total={} expected={}",
            seg_total, effective_total_bytes
        )));
    }

    // Verify byte-range coverage as a final safety net.
    if let Err(msg) = validate_coverage(&segments, effective_total_bytes) {
        if let Some(m) = parts_merger.take() {
            let _ = tokio::task::spawn_blocking(move || m.abort()).await;
        }
        return Err(DownloadError::Other(format!(
            "coordinator: post-download coverage error: {}",
            msg
        )));
    }

    // Flush the authoritative in-memory downloaded_bytes (already capped to
    // segment size) back to the DB in a single transaction.  This is the
    // canonical final state: any overshoot from the split race is corrected
    // here, ensuring run_download_inner's integrity check sees correct totals.
    let flush_updates: Vec<(i32, i64)> = segments
        .values()
        .map(|s| (s.index, s.downloaded_bytes))
        .collect();
    if let Err(e) = db.flush_segments_progress(task_id, flush_updates).await {
        log_info!(
            "[coordinator] task {} final flush failed (non-fatal): {}",
            task_id,
            e
        );
    }
    log_info!("[dl-perf] final db_flush t={}ms", t_final.elapsed().as_millis());

    // ----- 9. 正面域名学习 --------------------------------------------------
    // 任务全程无拒绝/降级/连接敏感信号且以多连接规模真实运行过 → 把
    // proven ∩ beneficial（受益过的规模，而非仅被接受过的规模）记为同域名
    // 起步提示。Freeze 不回滚场景下 proven 可能棘轮抬升，beneficial 钳制之。
    // 出现过任何拒绝信号的路径绝不记录——那些观察已由负面 cap 面接管。
    let hint_scale = beneficial_hint_scale(proven_scale, beneficial_scale);
    if hint_scale > RAMP_INITIAL_WORKERS
        && reject_strikes == 0
        && !serial_mode
        && !conn_sensitive.load(Ordering::Relaxed)
    {
        record_domain_conn_hint_persist(url, hint_scale as i32, db);
    }

    // Windows per-segment part files → one sequential pass into the temp file.
    if use_parts {
        if let Some(merger) = parts_merger.take() {
            // 补交任何可能漏登记的分段（resume 完成段、Done 竞态等），随后收尾。
            for seg in segments.values() {
                if seg.state == SegState::Completed
                    && seg.downloaded_bytes >= seg.size()
                    && merged_seg_indices.insert(seg.index)
                {
                    merger.submit(MergeMsg::Segment {
                        index: seg.index,
                        start: seg.start_byte,
                        len: seg.size(),
                    });
                }
            }
            drop(merged_seg_indices);
            log_info!("[dl-perf] final merger_finish_begin t={}ms", t_final.elapsed().as_millis());
            tokio::task::spawn_blocking(move || merger.finish(effective_total_bytes))
                .await
                .map_err(|e| DownloadError::Other(format!("parts merger join failed: {e}")))??;
            log_info!("[dl-perf] final merger_finish_done t={}ms", t_final.elapsed().as_millis());
        } else {
            merge_part_files(dest, &segments, effective_total_bytes).await?;
        }
    } else {
        // 单目标文件（Windows 稀疏直写）路径：所有分段已写完并通过覆盖校验，
        // 此刻恢复为普通（非稀疏）文件属性，交付物与常规文件完全一致。
        // 直写模式下预分配长度是 1 MB 对齐值（最后一段残块零填充到块边界写出），
        // 先截回精确总长再清稀疏标记。非直写模式也校验一次（若上次中断的直写任务
        // 留下对齐长度文件、本次探测失败退回缓冲写，这里同样要截掉尾部填充）。
        #[cfg(target_os = "windows")]
        {
            truncate_file_len(dest, effective_total_bytes as u64).await?;
            log_info!(
                "[dl-perf] final truncate to exact total={} direct={} t={}ms",
                effective_total_bytes,
                direct_io,
                t_final.elapsed().as_millis()
            );
        }
        clear_sparse_flag(dest).await;
        log_info!(
            "[dl-perf] final clear_sparse t={}ms",
            t_final.elapsed().as_millis()
        );
    }

    // 落盘屏障：等待后台写盘线程把所有内存 DB 变更真正写入 accel_state.json
    // （热路径只做非阻塞标记，不阻塞协调器/worker）。
    db.flush_pending().await;
    log_info!(
        "[dl-perf] final db_flush_pending t={}ms",
        t_final.elapsed().as_millis()
    );

    Ok(effective_total_bytes)
}

/// 清除 Windows 临时文件上的稀疏标记（FILE_SET_SPARSE_BUFFER { SetSparse: FALSE }）。
///
/// 仅在下载完整且分段覆盖校验通过后调用：此时 [0, total) 每个字节都已真实写入，
/// 文件没有稀疏空洞，清除标记只翻属性位、不产生额外写放大。失败仅记日志
/// （文件内容仍完整可用，只是保留稀疏属性）。
async fn clear_sparse_flag(dest: &Path) {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::io::AsRawHandle;
        let dest = dest.to_path_buf();
        let res = tokio::task::spawn_blocking(move || -> std::io::Result<()> {
            let f = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&dest)?;
            let handle = f.as_raw_handle();
            #[repr(C)]
            struct SetSparseBuf {
                set_sparse: u32,
            }
            let sb = SetSparseBuf { set_sparse: 0 };
            let ok = unsafe {
                windows_sys::Win32::System::IO::DeviceIoControl(
                    handle,
                    windows_sys::Win32::System::Ioctl::FSCTL_SET_SPARSE,
                    &sb as *const SetSparseBuf as *const core::ffi::c_void,
                    std::mem::size_of::<SetSparseBuf>() as u32,
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        })
        .await;
        match res {
            Ok(Ok(())) => {}
            Ok(Err(e)) => log_info!("[coordinator] 清除稀疏标记失败（非致命）: {e}"),
            Err(e) => log_info!("[coordinator] 清除稀疏标记任务异常（非致命）: {e}"),
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = dest;
    }
}

/// 把 `dest` 预分配/扩容到至少 `target_len` 字节（逻辑 EOF + 尽量物理分配）。
/// 已 `>= target_len` 时为 no-op。两处使用：
///   1. 下载启动时的整文件预分配（coordinator 第 2 步）；
///   2. 就地扩容（[`DownloadError::TrueSizeLarger`]）时延长临时文件——此时其它
///      worker 可能正持有各自句柄在低偏移写入：Windows 默认共享模式允许并发
///      SetEndOfFile 扩展，Linux fallocate 同理，均不影响进行中的写。
///
/// 平台策略：
/// - Linux:   fallocate(2) 分配真实磁盘块（不写零，近乎瞬时），避免
///   set_len()/ftruncate 稀疏文件导致的碎片化和延迟 ENOSPC。
/// - Windows: FSCTL_SET_SPARSE 标记稀疏 + SetEndOfFile 设逻辑大小。稀疏文件
///   的 VDL 随 EOF 一次到位，多段并发偏移写不会触发 NTFS 的间隙清零
///   （见 parts_mode_enabled 上方实测数据）；完成后 clear_sparse_flag 复原。
/// - 其它:    回退 set_len()。
async fn preallocate_file_len(
    dest: &Path,
    target_len: u64,
    sparse: bool,
) -> Result<(), DownloadError> {
    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(dest)
        .await?;
    let current_len = file.metadata().await?.len();
    // Windows 直写模式（sparse=true）：即使长度已够也要走一遍 Windows 分支确认
    // 稀疏标记（否则旧版本留下的非稀疏同长文件 + 无缓冲偏移写可能触发 VDL 清零）。
    #[cfg(target_os = "windows")]
    let need_sparse_pass = sparse;
    #[cfg(not(target_os = "windows"))]
    let need_sparse_pass = false;
    if current_len >= target_len && !need_sparse_pass {
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    {
        if current_len >= target_len {
            return Ok(());
        }
        let std_file = file.into_std().await;
        tokio::task::spawn_blocking(move || -> Result<(), DownloadError> {
            use std::os::unix::io::AsRawFd;
            let fd = std_file.as_raw_fd();
            // fallocate(fd, 0, 0, len): 预分配 [0, len) 范围的磁盘块，
            // 不写零，ext4/XFS/Btrfs 均支持，耗时 O(1)。
            // mode=0 同时将文件大小设为 max(当前大小, offset+len)。
            let ret = unsafe { libc::fallocate(fd, 0, 0, target_len as libc::off_t) };
            if ret == 0 {
                return Ok(());
            }
            // fallocate 失败 — 检查是否为文件系统不支持
            let err = std::io::Error::last_os_error();
            let raw = err.raw_os_error().unwrap_or(0);
            if raw == libc::EOPNOTSUPP || raw == libc::ENOSYS {
                // tmpfs/NFS 等不支持 fallocate 的文件系统，回退到 ftruncate
                log_info!(
                    "[coordinator] fallocate 不支持 (errno={}), 回退到 ftruncate",
                    raw
                );
                std_file.set_len(target_len)?;
                Ok(())
            } else {
                // ENOSPC 等真实错误，直接上报（提前检测磁盘空间不足）
                Err(err.into())
            }
        })
        .await
        .map_err(|e| DownloadError::Other(format!("fallocate task panicked: {e}")))??;
    }
    #[cfg(target_os = "windows")]
    {
        let std_file = file.into_std().await;
        tokio::task::spawn_blocking(move || -> Result<(), DownloadError> {
            use std::os::windows::io::AsRawHandle;
            let handle = std_file.as_raw_handle();
            let _ = sparse;
            // Step 1: 无条件启用稀疏标记（FILE_SET_SPARSE_BUFFER { SetSparse: TRUE }）。
            // 稀疏文件在 SetEndOfFile 时直接把有效数据长度（VDL）推到 EOF，后续
            // 多线程在任意偏移写入都不再触发 NTFS 的 VDL 间隙清零；非稀疏文件
            // 同负载实测 1010 MB 缓冲写 9.5 s + FlushFileBuffers 35.4 s，而稀疏
            // 仅 0.43 s + 0.47 s。下载完成后由 clear_sparse_flag 恢复为普通文件。
            #[repr(C)]
            struct SetSparseBuf {
                set_sparse: u32,
            }
            let sb = SetSparseBuf { set_sparse: 1 };
            let ok = unsafe {
                windows_sys::Win32::System::IO::DeviceIoControl(
                    handle,
                    windows_sys::Win32::System::Ioctl::FSCTL_SET_SPARSE,
                    &sb as *const SetSparseBuf as *const core::ffi::c_void,
                    std::mem::size_of::<SetSparseBuf>() as u32,
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                // FAT32/exFAT/网络驱动器等不支持时仅记录日志，不中断（退化为
                // 普通文件行为；若 VDL 清零导致变慢，性能日志中的 write 相位可见）。
                log_info!(
                    "[coordinator] FSCTL_SET_SPARSE 启用失败（非致命）: {}",
                    std::io::Error::last_os_error()
                );
            }
            // Step 2: 设置逻辑 EOF——后续 seek+write 依赖此值。
            // 稀疏文件只扩展逻辑大小，不写零、不预占物理簇；磁盘不足会在后续
            // 写入时以真实 IO 错误上报。已有长度足够时不重设（避免无谓改 VDL）。
            if std_file.metadata()?.len() < target_len {
                std_file.set_len(target_len)?;
            }
            Ok(())
        })
        .await
        .map_err(|e| DownloadError::Other(format!("prealloc task panicked: {e}")))??;
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        file.set_len(target_len).await?;
    }
    Ok(())
}

/// 把 `dest` 截断到精确字节数（直写模式专用）。
///
/// 直写模式按 1 MB 对齐长度预分配文件，文件最后一段的残块在 flush 时零填充到
/// 块边界写出（否则无缓冲写不允许非对齐长度）；验证通过后、清除稀疏标记与
/// 改名前，用本函数把文件截回真实总长，去除尾部填充字节。
#[cfg(target_os = "windows")]
async fn truncate_file_len(dest: &Path, exact_len: u64) -> Result<(), DownloadError> {
    let dest = dest.to_path_buf();
    tokio::task::spawn_blocking(move || -> std::io::Result<()> {
        let f = std::fs::OpenOptions::new().write(true).open(&dest)?;
        if f.metadata()?.len() != exact_len {
            f.set_len(exact_len)?;
        }
        Ok(())
    })
    .await
    .map_err(|e| DownloadError::Other(format!("truncate task panicked: {e}")))??;
    Ok(())
}

/// hint 模式（无 probe 基线）的跨段版本一致性检查。
///
/// probe 被跳过时（浏览器扩展 hint 保护一次性签名 URL），`expected_etag` /
/// `expected_last_modified` 均为空，do_segment 的常规版本守卫恒不生效——多段间
/// 没有任何版本一致性保障：文件在下载中途被【替换】会拼出新旧混合的损坏文件。
/// 本函数以【第一个 206 响应】携带的 (ETag, Last-Modified) 为基线（latch），后续
/// 所有段（含就地扩容追加的尾段）与之比较。
///
/// 比较策略与 probe 路径一致（缺失容忍）：仅当基线与响应【双方均非空】且不等时
/// 判为漂移，返回 `Err(基线)`；CDN 在 206 上剥离 validator（空串）永不比较。
fn check_cross_segment_validators(
    first_validators: &StdMutex<Option<(String, String)>>,
    resp_etag: &str,
    resp_lm: &str,
) -> Result<(), (String, String)> {
    let mut guard = match first_validators.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    match guard.as_ref() {
        None => {
            *guard = Some((resp_etag.to_string(), resp_lm.to_string()));
            Ok(())
        }
        Some((base_etag, base_lm)) => {
            let etag_mismatch =
                !base_etag.is_empty() && !resp_etag.is_empty() && base_etag != resp_etag;
            let lm_mismatch = !base_lm.is_empty() && !resp_lm.is_empty() && base_lm != resp_lm;
            if etag_mismatch || lm_mismatch {
                Err((base_etag.clone(), base_lm.clone()))
            } else {
                Ok(())
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Helper: build fresh uniform segments
// ---------------------------------------------------------------------------

/// Create `count` uniform segments spanning `[0, total_bytes-1]` and return
/// both the in-memory map and the DB tuples for batch insertion.
///
/// Windows 直写（无缓冲 + 写穿）要求分段边界落在 [`DIRECT_BLOCK_I64`] 的整数倍上
/// （见 direct_io 模块文档）。当文件足够大（每段至少 1 个对齐块）时按「块数」
/// 均匀分配到各段；小文件保持旧的字节均分逻辑。
fn build_fresh_segments(count: i32, total_bytes: i64) -> FreshSegments {
    let count = count.max(1);
    #[cfg(target_os = "windows")]
    if total_bytes >= count as i64 * crate::direct_io::DIRECT_BLOCK_I64 {
        use crate::direct_io::{DIRECT_BLOCK_I64 as BLK, align_up};
        // 含不完整最后一块的总块数（向上取整）。
        let total_blocks = align_up(total_bytes, BLK) / BLK;
        let base = total_blocks / count as i64;
        let rem = total_blocks % count as i64;
        let mut segments = BTreeMap::new();
        let mut db_segs = Vec::with_capacity(count as usize);
        let mut block_cursor = 0i64;
        for i in 0..count {
            let nb = base + if (i as i64) < rem { 1 } else { 0 };
            let start = block_cursor * BLK;
            let end_excl = ((block_cursor + nb) * BLK).min(total_bytes);
            block_cursor += nb;
            let end = end_excl - 1;
            segments.insert(
                i,
                LiveSegment {
                    index: i,
                    start_byte: start,
                    end_byte: end,
                    downloaded_bytes: 0,
                    state: SegState::Pending,
                },
            );
            db_segs.push((i, start, end));
        }
        return (segments, db_segs);
    }
    let count_i64 = count as i64;
    let chunk = total_bytes / count_i64;
    let mut segments = BTreeMap::new();
    let mut db_segs = Vec::with_capacity(count as usize);
    for i in 0..count {
        let start = i as i64 * chunk;
        let end = if i == count - 1 {
            total_bytes - 1
        } else {
            (i as i64 + 1) * chunk - 1
        };
        segments.insert(
            i,
            LiveSegment {
                index: i,
                start_byte: start,
                end_byte: end,
                downloaded_bytes: 0,
                state: SegState::Pending,
            },
        );
        db_segs.push((i, start, end));
    }
    (segments, db_segs)
}

/// 分段布局是否整体按 [`DIRECT_BLOCK_I64`] 对齐（直写模式的前提）：
/// 每段起点是块整数倍；除文件末尾段（`end_byte + 1 == total_bytes`）外，
/// 每段终点 + 1 也是块整数倍。恢复的旧任务布局不满足时自动退回缓冲写。
fn layout_block_aligned(segments: &BTreeMap<i32, LiveSegment>, total_bytes: i64) -> bool {
    let blk = crate::direct_io::DIRECT_BLOCK_I64;
    // 整文件不足 2 个对齐块时仍走旧的中点切分（小文件/测试场景，直写模式也不会启用）。
    if !cfg!(windows) || segments.is_empty() || total_bytes < 2 * blk {
        return false;
    }
    segments.values().all(|s| {
        s.start_byte % blk == 0 && ((s.end_byte + 1) % blk == 0 || s.end_byte + 1 == total_bytes)
    })
}

/// 计算切分点。对齐布局下切分点必须落在 [`DIRECT_BLOCK_I64`] 整数倍上
/// （否则父段残块与子段首块共享同一个 1 MB 块，无缓冲对齐写无法互斥）；
/// 非对齐布局（hint 单段 / 旧任务 / 小文件）保持旧的「剩余区间中点」切分。
fn aligned_split_point(current_pos: i64, remaining: i64, end_byte: i64, aligned: bool) -> Option<i64> {
    if remaining < 2 {
        return None;
    }
    let mid = current_pos + remaining / 2;
    if !aligned {
        return if mid > current_pos && mid <= end_byte {
            Some(mid)
        } else {
            None
        };
    }
    use crate::direct_io::{DIRECT_BLOCK_I64 as BLK, align_down, align_up};
    let up = align_up(mid, BLK);
    if up > current_pos && up <= end_byte {
        return Some(up);
    }
    let down = align_down(mid, BLK);
    if down > current_pos && down <= end_byte {
        return Some(down);
    }
    None
}

// ---------------------------------------------------------------------------
// Windows scattered-write workaround: per-segment part files
// ---------------------------------------------------------------------------
//
// NTFS tracks a file's valid data length (VDL). When several workers preallocate
// one file and write far-apart offsets, every write beyond the current VDL makes
// NTFS zero-fill the gap synchronously. Measured on Windows 11/NVMe: the same
// 932 MB download writes in ~0.9 s sequentially, but 26 concurrent buffered
// writers on one preallocated file take 20-45 s (the "starts at 150 MB/s then
// drops to 25 MB/s" bug).
//
// On Windows we therefore let each worker append to its own part file (each VDL
// grows sequentially, so every write is fast) and concatenate the parts in range
// order once all segments complete. Other platforms keep the single-file path.
// `LUNATH_DL_LEGACY_SINGLEFILE=1` forces the legacy path for A/B diagnostics.
//
// 【v1.4.0-stable 复测修订】parts + 合并路径在 QLC NVMe 上被实测否决：
//   * 1 GB 下载要写 2 GB（parts 1 GB + 合并拷贝 1 GB）、16 个并发写流 + 合并
//     流同时写回，本机 128 MB/s 级磁盘上写回积压；合并线程在 700MB 之后只剩
//     ~30 MB/s，尾部拖 9–23 秒；
//   * 合并期对目标文件调用 FlushFileBuffers（sync_data）实测一次卡 14.07 秒；
//   * 协调器每个分段 Done 触发的 Db JSON ReplaceFileW 实测 0.3–0.6 秒。
// 根因其实是「非稀疏预分配文件 + 多线程偏移写会触发 NTFS VDL 间隙同步清零」。
// 只要先用 FSCTL_SET_SPARSE 标记稀疏再把 EOF 设到目标大小，NTFS 不再清零，
// 16 路并发偏移直写同一目标文件在本机实测：1010 MB 缓冲写 0.43 s +
// FlushFileBuffers 0.47 s（对照：非稀疏同代码 9.5 s + 35.4 s）。
// 因此 Windows 默认改回单目标文件直写（preallocate_file_len 内启用稀疏），
// 彻底去掉 2× 写放大、合并拷贝与合并期刷盘；parts 路径仅保留给旧任务续传
// （磁盘上已存在 .parts 目录的恢复场景）。
fn parts_mode_enabled(total_bytes: i64) -> bool {
    let _ = total_bytes;
    false
}

fn parts_dir_for(dest: &Path) -> PathBuf {
    let mut name = dest.as_os_str().to_os_string();
    name.push(".parts");
    PathBuf::from(name)
}

fn part_file_for(dest: &Path, index: i32) -> PathBuf {
    parts_dir_for(dest).join(format!("{index}.part"))
}

// ---------------------------------------------------------------------------
// 增量顺序合并（Windows parts 模式）
// ---------------------------------------------------------------------------
//
// 旧实现等全部分段下载完毕后才一次性把 part 文件拼进目标文件：1 GiB 顺序拷贝
// 在健康磁盘上约 0.8–1.2s，在写回积压的盘上可放大到 7–30s，既是收尾"卡在 100%"
// 的直接原因，也从 transfer elapsed 里硬扣掉 1s 级平均速度。
// 现在由独立的阻塞线程按起始偏移顺序增量拷贝：一旦 [0, merge_pos) 之后连续的
// 分段全部 Completed，就立刻把这批 part 顺序追加进目标文件（每次只写连续前缀，
// NTFS 的 VDL 单调顺序增长，不会触发零填充）；下载结束时只剩最后一批尾段需要
// 拷贝，通常 < 200ms。分片仍保留到 Finish 校验通过并 sync 后才删除，因此中途
// 暂停/失败后 resume 仍按原语义从头重拼，不会丢数据。

enum MergeMsg {
    Segment { index: i32, start: i64, len: i64 },
    Finish { expected_total: i64 },
}

struct PartsMerger {
    tx: Option<std::sync::mpsc::Sender<MergeMsg>>,
    handle: Option<std::thread::JoinHandle<Result<(), DownloadError>>>,
}

impl PartsMerger {
    fn start(dest: &Path, parts_dir: &Path, reserve_bytes: i64) -> Result<Self, DownloadError> {
        let (tx, rx) = std::sync::mpsc::channel::<MergeMsg>();
        let dest_owned = dest.to_path_buf();
        let parts_owned = parts_dir.to_path_buf();
        let handle = std::thread::Builder::new()
            .name("ldt-part-merge".to_string())
            .spawn(move || parts_merge_worker(&dest_owned, &parts_owned, reserve_bytes, rx))
            .map_err(|e| DownloadError::Other(format!("spawn parts merger failed: {e}")))?;
        Ok(Self {
            tx: Some(tx),
            handle: Some(handle),
        })
    }

    fn submit(&self, msg: MergeMsg) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(msg);
        }
    }

    fn finish(mut self, expected_total: i64) -> Result<(), DownloadError> {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(MergeMsg::Finish { expected_total });
        }
        self.join()
    }

    /// 取消/失败路径：丢弃待处理消息并等待线程退出（不校验、不删 part）。
    fn abort(mut self) {
        self.tx.take();
        let _ = self.join();
    }

    fn join(&mut self) -> Result<(), DownloadError> {
        match self.handle.take() {
            Some(h) => h
                .join()
                .map_err(|_| DownloadError::Other("parts merger thread panicked".to_string()))?,
            None => Ok(()),
        }
    }
}

fn parts_merge_worker(
    dest: &Path,
    parts_dir: &Path,
    reserve_bytes: i64,
    rx: std::sync::mpsc::Receiver<MergeMsg>,
) -> Result<(), DownloadError> {
    use std::collections::BTreeMap;
    use std::io::{Read, Write};
    let merge_t0 = std::time::Instant::now();
    let mut copied_bytes_logged: i64 = 0;

    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(DownloadError::Io)?;
    }
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(dest)
        .map_err(DownloadError::Io)?;
    // 开始合并时一次性预留 NTFS 物理簇（只保留分配，不改 EOF），避免逐段追加
    // 过程中反复扩展文件分配导致元数据与簇回收停顿。失败非致命。
    #[cfg(target_os = "windows")]
    if reserve_bytes > 0 {
        use std::os::windows::io::AsRawHandle;
        #[repr(C)]
        struct FileAllocInfo {
            allocation_size: i64,
        }
        let info = FileAllocInfo {
            allocation_size: reserve_bytes,
        };
        let ok = unsafe {
            windows_sys::Win32::Storage::FileSystem::SetFileInformationByHandle(
                out.as_raw_handle(),
                windows_sys::Win32::Storage::FileSystem::FileAllocationInfo,
                &info as *const _ as *const core::ffi::c_void,
                std::mem::size_of::<FileAllocInfo>() as u32,
            )
        };
        if ok == 0 {
            log_info!(
                "[parts-merge] reserve allocation {} bytes failed (non-fatal): {}",
                reserve_bytes,
                std::io::Error::last_os_error()
            );
        }
    }
    #[cfg(not(target_os = "windows"))]
    let _ = reserve_bytes;
    let mut buf = vec![0u8; 8 * 1024 * 1024];
    let mut pos: i64 = 0;
    let mut pending: BTreeMap<i64, (i32, i64)> = BTreeMap::new();
    let mut finish_total: Option<i64> = None;

    loop {
        let msg = match rx.recv() {
            Ok(m) => m,
            // 发送端被丢弃（取消/失败）：保留已写前缀与全部 part，直接退出。
            Err(_) => return Ok(()),
        };
        match msg {
            MergeMsg::Segment { index, start, len } => {
                pending.insert(start, (index, len));
            }
            MergeMsg::Finish { expected_total } => {
                finish_total = Some(expected_total);
            }
        }
        loop {
            let Some((&start, &(idx, len))) = pending.iter().next() else {
                break;
            };
            if start != pos {
                break;
            }
            pending.remove(&start);
            let part_path = parts_dir.join(format!("{idx}.part"));
            let mut part = std::fs::File::open(&part_path).map_err(|e| {
                DownloadError::Other(format!(
                    "part file missing for merge segment {idx}: {e}"
                ))
            })?;
            let mut remaining = len;
            while remaining > 0 {
                let want = remaining.min(buf.len() as i64) as usize;
                let n = part.read(&mut buf[..want]).map_err(DownloadError::Io)?;
                if n == 0 {
                    return Err(DownloadError::Other(format!(
                        "part file truncated for merge segment {idx}: {remaining} bytes still missing"
                    )));
                }
                out.write_all(&buf[..n]).map_err(DownloadError::Io)?;
                remaining -= n as i64;
            }
            pos += len;
            log_info!(
                "[dl-perf] merge seg={idx} copied pos={}MB pending={} t={}ms",
                pos / 1048576,
                pending.len(),
                merge_t0.elapsed().as_millis()
            );
            copied_bytes_logged = pos;
        }
        // 合并中途不得调用 FlushFileBuffers（sync_data）：本机 QLC NVMe 实测在
        // 464MB/812MB 处分别卡 188/215ms 与 14072ms，期间所有 worker 的写盘
        // 全部阻塞、下载冻结。因此仅在所有分段拼完后的 Finish 阶段同步一次。
        if let Some(total) = finish_total {
            if pos != total || !pending.is_empty() {
                return Err(DownloadError::Other(format!(
                    "part merge coverage error: merged={pos} expected={total} pending={}",
                    pending.len()
                )));
            }
            let tf = std::time::Instant::now();
            let _ = out.flush();
            let _ = out.sync_data();
            let t_tail_sync = tf.elapsed().as_millis();
            let ts2 = std::time::Instant::now();
            let _ = out.sync_all();
            let t_sync_all = ts2.elapsed().as_millis();
            drop(out);
            let _ = std::fs::remove_dir_all(parts_dir);
            let t_remove = ts2.elapsed().as_millis().saturating_sub(t_sync_all);
            log_info!(
                "[dl-perf] merge finish pos={}MB tail_sync={}ms sync_all={}ms remove={}ms total_t={}ms",
                pos / 1048576,
                t_tail_sync,
                t_sync_all,
                t_remove,
                merge_t0.elapsed().as_millis()
            );
            let _ = copied_bytes_logged;
            return Ok(());
        }
    }
}

fn submit_completed_segment_to_merger(
    merger: &Option<PartsMerger>,
    sent: &mut std::collections::HashSet<i32>,
    seg: &LiveSegment,
) {
    if let Some(m) = merger
        && seg.state == SegState::Completed
        && seg.downloaded_bytes >= seg.size()
        && sent.insert(seg.index)
    {
        m.submit(MergeMsg::Segment {
            index: seg.index,
            start: seg.start_byte,
            len: seg.size(),
        });
    }
}

/// 暂停/取消时调用：parts 模式下下载热路径不做任何 part 文件 fdatasync（避免
/// 周期性整盘刷写风暴拖垮写盘与网络）。为了让已完整下载的分段在 resume 时
/// 不必重下，这里在用户主动暂停/取消的收尾阶段串行 fdatasync 已完成分段的
/// part 文件，并把【已真正落盘】的分段进度一次性写回 DB。中途崩溃/掉电不会
/// 走这条路径，DB 进度保持保守，不会出现「DB 完成但盘上是空洞」。
async fn persist_synced_completed_parts(
    db: &Db,
    task_id: &str,
    spawn_gen: i64,
    dest: &Path,
    segments: &BTreeMap<i32, LiveSegment>,
) {
    let jobs: Vec<(i32, i64, std::path::PathBuf, i64)> = segments
        .values()
        .filter(|s| s.state == SegState::Completed && s.downloaded_bytes > 0)
        .map(|s| {
            (
                s.index,
                s.start_byte,
                part_file_for(dest, s.index),
                s.downloaded_bytes.min(s.size()),
            )
        })
        .collect();
    if jobs.is_empty() {
        return;
    }
    let synced = tokio::task::spawn_blocking(move || {
        let mut rows: Vec<(i32, i64, i64)> = Vec::new();
        for (idx, start, path, bytes) in jobs {
            let ok = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&path)
                .and_then(|f| f.sync_data())
                .is_ok();
            if ok {
                rows.push((idx, bytes, start));
            }
        }
        rows
    })
    .await
    .unwrap_or_default();
    if !synced.is_empty()
        && let Err(e) = db
            .update_segments_progress_batch(task_id, spawn_gen, &synced)
            .await
    {
        log_info!(
            "[coordinator] task {} pause progress persist failed (non-fatal): {}",
            task_id,
            e
        );
    }
}

/// Concatenate per-segment part files into `dest` in byte-range order.
/// Part files are removed only after the merged file has been flushed+synced,
/// so a failed merge still leaves everything needed for a later retry.
async fn merge_part_files(
    dest: &Path,
    segments: &BTreeMap<i32, LiveSegment>,
    expected_total: i64,
) -> Result<(), DownloadError> {
    use tokio::fs::OpenOptions as StdOpenOptions;

    if let Some(parent) = dest.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let parts_dir = parts_dir_for(dest);
    let mut ordered: Vec<&LiveSegment> = segments.values().collect();
    ordered.sort_by_key(|s| s.start_byte);

    // Fresh tasks keep segment 0 directly in `dest` and preallocate it to the
    // full logical size. Reuse that existing file and overwrite sequentially
    // from segment-0 length onward. Old unfinished tasks still have 0.part;
    // those take the legacy full-copy branch.
    let seg0_in_dest = ordered.first().is_some_and(|s| {
        s.index == 0
            && s.start_byte == 0
            && s.downloaded_bytes >= s.end_byte - s.start_byte + 1
            && !part_file_for(dest, 0).exists()
    });
    let mut expected_pos: i64;
    let mut out;
    let start_at = 0usize;
    if seg0_in_dest {
        let seg0_len = ordered[0].end_byte - ordered[0].start_byte + 1;
        for window in ordered.windows(2) {
            if window[1].start_byte != window[0].end_byte + 1 {
                return Err(DownloadError::Other(
                    "part merge coverage gap before parallel copy".to_string(),
                ));
            }
        }
        if ordered.last().map(|s| s.end_byte + 1) != Some(expected_total) {
            return Err(DownloadError::Other(
                "part merge total mismatch before parallel copy".to_string(),
            ));
        }
        if seg0_len <= 0 {
            return Err(DownloadError::Other(
                "invalid segment-0 length for parallel merge".to_string(),
            ));
        }
        let jobs: Vec<(PathBuf, i64, i64)> = ordered
            .iter()
            .skip(1)
            .map(|seg| {
                (
                    part_file_for(dest, seg.index),
                    seg.start_byte,
                    seg.end_byte - seg.start_byte + 1,
                )
            })
            .collect();
        let dest_owned = dest.to_path_buf();
        tokio::task::spawn_blocking(move || {
            merge_part_files_parallel_blocking(&dest_owned, &jobs)
        })
        .await
        .map_err(|e| DownloadError::Other(format!("parallel merge panicked: {e}")))??;
        let _ = tokio::fs::remove_dir_all(&parts_dir).await;
        return Ok(());
    } else {
        out = StdOpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(dest)
            .await?;
        expected_pos = 0;
    }
    let mut buf = vec![0u8; 8 * 1024 * 1024];
    for seg in ordered.into_iter().skip(start_at) {
        let seg_len = seg.end_byte - seg.start_byte + 1;
        // A split race can leave downloaded_bytes a few bytes above the final
        // segment length; the part file's first seg_len bytes are still the
        // authoritative content for this range, so only require >= seg_len.
        if seg.start_byte != expected_pos || seg.downloaded_bytes < seg_len {
            return Err(DownloadError::Other(format!(
                "part merge coverage error at segment {}: range=[{},{}] downloaded={} expected_start={}",
                seg.index, seg.start_byte, seg.end_byte, seg.downloaded_bytes, expected_pos
            )));
        }
        let part_path = part_file_for(dest, seg.index);
        let mut part = match tokio::fs::File::open(&part_path).await {
            Ok(f) => f,
            Err(e) => {
                return Err(DownloadError::Other(format!(
                    "part file missing for segment {}: {e}",
                    seg.index
                )));
            }
        };
        let mut remaining = seg_len;
        while remaining > 0 {
            let want = remaining.min(buf.len() as i64) as usize;
            let n = part.read(&mut buf[..want]).await?;
            if n == 0 {
                return Err(DownloadError::Other(format!(
                    "part file truncated for segment {}: {} bytes still missing",
                    seg.index, remaining
                )));
            }
            out.write_all(&buf[..n]).await?;
            remaining -= n as i64;
        }
        drop(part);
        expected_pos = seg.end_byte + 1;
    }
    out.flush().await?;
    let _ = out.sync_all().await;
    drop(out);
    if expected_pos != expected_total {
        return Err(DownloadError::Other(format!(
            "part merge total mismatch: merged={} expected={}",
            expected_pos, expected_total
        )));
    }
    let _ = tokio::fs::remove_dir_all(&parts_dir).await;
    Ok(())
}

#[cfg(target_os = "windows")]
fn merge_part_files_parallel_blocking(
    dest: &Path,
    jobs: &[(PathBuf, i64, i64)],
) -> Result<(), DownloadError> {
    use std::io::{Read, Seek, SeekFrom, Write};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let next = AtomicUsize::new(0);
    let workers = jobs.len().min(16).max(1);
    let result: Result<(), String> = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            let next = &next;
            handles.push(scope.spawn(move || -> Result<(), String> {
                let mut out = std::fs::OpenOptions::new()
                    .write(true)
                    .open(dest)
                    .map_err(|e| format!("open merge destination: {e}"))?;
                let mut buf = vec![0u8; 8 * 1024 * 1024];
                loop {
                    let idx = next.fetch_add(1, Ordering::Relaxed);
                    let Some((part_path, offset, length)) = jobs.get(idx) else {
                        break;
                    };
                    let mut part = std::fs::File::open(part_path)
                        .map_err(|e| format!("open {}: {e}", part_path.display()))?;
                    out.seek(SeekFrom::Start(*offset as u64))
                        .map_err(|e| format!("seek merge destination: {e}"))?;
                    let mut remaining = *length;
                    while remaining > 0 {
                        let want = remaining.min(buf.len() as i64) as usize;
                        let n = part
                            .read(&mut buf[..want])
                            .map_err(|e| format!("read part: {e}"))?;
                        if n == 0 {
                            return Err(format!(
                                "part {} truncated during parallel merge",
                                part_path.display()
                            ));
                        }
                        out.write_all(&buf[..n])
                            .map_err(|e| format!("write merge destination: {e}"))?;
                        remaining -= n as i64;
                    }
                }
                Ok(())
            }));
        }
        for handle in handles {
            match handle.join() {
                Ok(Ok(())) => {}
                Ok(Err(e)) => return Err(e),
                Err(_) => return Err("parallel merge worker panicked".to_string()),
            }
        }
        Ok(())
    });
    result.map_err(DownloadError::Other)?;
    let out = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(dest)
        .map_err(|e| DownloadError::Io(e))?;
    out.sync_all().map_err(DownloadError::Io)?;
    Ok(())
}

#[cfg(not(target_os = "windows"))]
fn merge_part_files_parallel_blocking(
    _dest: &Path,
    _jobs: &[(PathBuf, i64, i64)],
) -> Result<(), DownloadError> {
    Err(DownloadError::Other(
        "parallel part merge is only valid on Windows".to_string(),
    ))
}

// ---------------------------------------------------------------------------
// Segment coverage validation
// ---------------------------------------------------------------------------

/// Verify that segment ranges cover `[0, total_bytes-1]` with no gaps/overlaps.
fn validate_coverage(
    segments: &BTreeMap<i32, LiveSegment>,
    total_bytes: i64,
) -> Result<(), String> {
    if segments.is_empty() {
        return Err("no segments".to_string());
    }

    // Sort by start_byte to check contiguity.
    let mut sorted: Vec<&LiveSegment> = segments.values().collect();
    sorted.sort_by_key(|s| s.start_byte);

    // First segment must start at 0.
    if sorted[0].start_byte != 0 {
        return Err(format!(
            "first segment starts at {} instead of 0",
            sorted[0].start_byte
        ));
    }

    // Last segment must end at total_bytes - 1.
    let last = sorted[sorted.len() - 1];
    if last.end_byte != total_bytes - 1 {
        return Err(format!(
            "last segment ends at {} instead of {}",
            last.end_byte,
            total_bytes - 1
        ));
    }

    // Check contiguity: each segment's start must be exactly previous end + 1.
    for window in sorted.windows(2) {
        let prev = window[0];
        let curr = window[1];
        let expected_start = prev.end_byte + 1;
        if curr.start_byte != expected_start {
            return Err(format!(
                "gap or overlap between segment {} (end={}) and segment {} (start={})",
                prev.index, prev.end_byte, curr.index, curr.start_byte
            ));
        }
    }

    // Verify total coverage equals total_bytes.
    let total_coverage: i64 = segments.values().map(|s| s.size()).sum();
    if total_coverage != total_bytes {
        return Err(format!(
            "total coverage {} != total_bytes {}",
            total_coverage, total_bytes
        ));
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Work assignment logic
// ---------------------------------------------------------------------------

/// Find the next piece of work for an idle worker.
///
/// Strategy (matching IDM behaviour):
/// 1. If there is a `Pending` segment, return it.
/// 2. Otherwise, try to split the largest `Active` segment in half.
/// 3. If nothing can be split, return `None` (worker should retire).
fn find_next_work(
    segments: &mut BTreeMap<i32, LiveSegment>,
    next_index: &mut i32,
    _total_bytes: i64,
    min_split: i64,
    task_cap: usize,
    allow_split: bool,
) -> Option<NextWork> {
    // Strategy 1: existing Pending segment.
    if let Some(seg) = segments.values().find(|s| s.state == SegState::Pending) {
        let assignment = WorkerAssignment {
            seg_index: seg.index,
            seg_start: seg.start_byte,
            actual_start: seg.start_byte + seg.downloaded_bytes,
            seg_end: seg.end_byte,
            open_ended: false,
            no_range: false,
        };
        let idx = seg.index;
        if let Some(s) = segments.get_mut(&idx) {
            s.state = SegState::Active;
        }
        return Some(NextWork {
            assignment,
            split_parent: None,
        });
    }

    // Strategy 2: split the largest active segment at the dynamic threshold.
    // 固定并发模式下拆分预算用尽后（allow_split=false）不再拆分：
    // 每拆一次都会新开一条 TCP/TLS 连接，服务端对新连接的起步配速更低，
    // 无节制拆分会让收尾变成「建连—慢启动—再拆」的正反馈（用户实测分段数
    // 冲到 100+，平均速度反而掉到 136 MB/s）。
    if !allow_split {
        return None;
    }
    if let Some(work) = try_split_largest(segments, next_index, min_split, task_cap) {
        return Some(work);
    }

    // Strategy 3（v1.3.0 移除）：尾部微拆分（TAIL_MIN_SPLIT_BYTES 重试）。
    //
    // 原设计是让空闲 worker 抢救最后一个慢段，但在高速链路上会形成正反馈：
    // 收尾吞吐下降 → 阈值被压低 → 剩余段被反复对半裂到 512KB → 每个新段都要
    // 重新建 TCP+TLS 连接，服务器对新连接的配速更低，尾部越拖越慢。实测
    // 932 MB 文件最后 20% 因此从约 1.5 s 拖到 30 s。现在只按 min_split 正常
    // 拆分，慢链路本身 min_split 就是 512 KB，无需额外微拆分。
    None
}

/// 串行模式专用：只从 Pending 分段中分配工作，不进行拆分。
///
/// 与 [`find_next_work`] 不同，此函数绝不会拆分 Active 分段来创建新工作，
/// 确保在限制并发连接的服务器上不会发起额外的 HTTP 请求。
fn find_next_pending_only(segments: &mut BTreeMap<i32, LiveSegment>) -> Option<NextWork> {
    let seg = segments.values().find(|s| s.state == SegState::Pending)?;
    let assignment = WorkerAssignment {
        seg_index: seg.index,
        seg_start: seg.start_byte,
        actual_start: seg.start_byte + seg.downloaded_bytes,
        seg_end: seg.end_byte,
        open_ended: false,
        no_range: false,
    };
    let idx = seg.index;
    if let Some(s) = segments.get_mut(&idx) {
        s.state = SegState::Active;
    }
    Some(NextWork {
        assignment,
        split_parent: None,
    })
}

/// IDM-style in-half division: find the active segment with the most remaining
/// bytes and split it at the midpoint of its remaining range.
///
/// Returns a `NextWork` for the **new** segment (upper half), including the
/// index of the parent segment that was shrunk, or `None` if no segment is
/// large enough to split.
fn try_split_largest(
    segments: &mut BTreeMap<i32, LiveSegment>,
    next_index: &mut i32,
    min_split: i64,
    task_cap: usize,
) -> Option<NextWork> {
    // Only count non-Completed segments — Completed slots do not contribute
    // to the concurrent-connection limit. This allows idle workers to keep
    // helping the last active segment even after many historical splits.
    let active_or_pending = segments
        .values()
        .filter(|s| s.state != SegState::Completed)
        .count();
    if active_or_pending >= task_cap {
        return None;
    }

    // Find the active segment with the most remaining bytes.
    let best_idx = segments
        .values()
        .filter(|s| s.state == SegState::Active && s.remaining() >= min_split)
        .max_by_key(|s| s.remaining())
        .map(|s| s.index)?;

    let best = segments.get(&best_idx)?;

    // The current download position in the best segment.
    let current_pos = best.start_byte + best.downloaded_bytes;
    let remaining = best.end_byte - current_pos + 1;

    if remaining < min_split {
        return None;
    }

    // Split point = midpoint of the remaining range. 对齐布局（直写模式）下
    // 必须落在 1 MB 块边界上（见 aligned_split_point）。
    let layout_aligned = layout_block_aligned(
        segments,
        segments.values().map(|s| s.end_byte + 1).max().unwrap_or(0),
    );
    let Some(split_point) = aligned_split_point(current_pos, remaining, best.end_byte, layout_aligned) else {
        return None;
    };

    let old_end = best.end_byte;

    // New segment covers [split_point, old_end].
    let new_index = *next_index;
    *next_index += 1;

    let new_seg = LiveSegment {
        index: new_index,
        start_byte: split_point,
        end_byte: old_end,
        downloaded_bytes: 0,
        state: SegState::Active,
    };

    // Shrink the original segment to [old_start, split_point - 1].
    // The worker currently downloading this segment sees the new end_byte
    // via the shared seg_states and truncates its writes accordingly.
    if let Some(orig) = segments.get_mut(&best_idx) {
        orig.end_byte = split_point - 1;
    }

    let assignment = WorkerAssignment {
        seg_index: new_index,
        seg_start: split_point,
        actual_start: split_point,
        seg_end: old_end,
        open_ended: false,
        no_range: false,
    };

    segments.insert(new_index, new_seg);

    log_info!(
        "[coordinator] split segment {} → new segment {} at byte {} (parent remaining: {}→{})",
        best_idx,
        new_index,
        split_point,
        remaining,
        split_point - current_pos
    );

    Some(NextWork {
        assignment,
        split_parent: Some(best_idx),
    })
}

/// Proactively split the largest active segment while other workers are still
/// running, creating a **Pending** (not Active) child so that an idle or newly-
/// freed worker can pick it up via `find_next_work`.
///
/// Called periodically by the coordinator's proactive-split timer (every
/// [`PROACTIVE_SPLIT_INTERVAL_SECS`] seconds) to pre-create work items.  This
/// moves the split computation + DB persistence off the critical Done-handler
/// path, reducing worker idle time between segments.
///
/// Returns `None` when:
/// - any `Pending` segment already exists (no need to create more), or
/// - no active segment is large enough to split (< `min_split` remaining), or
/// - the segment cap `MAX_SEGMENTS` would be exceeded.
fn try_proactive_split(
    segments: &mut BTreeMap<i32, LiveSegment>,
    next_index: &mut i32,
    min_split: i64,
    task_cap: usize,
) -> Option<NextWork> {
    // Do nothing if there's already a pending segment waiting for a worker.
    if segments.values().any(|s| s.state == SegState::Pending) {
        return None;
    }

    // Only count non-Completed segments — Completed slots do not contribute
    // to the concurrent-connection limit. This allows idle workers to keep
    // helping the last active segment even after many historical splits.
    let active_or_pending = segments
        .values()
        .filter(|s| s.state != SegState::Completed)
        .count();
    if active_or_pending >= task_cap {
        return None;
    }

    // Find the active segment with the most remaining bytes.
    let best_idx = segments
        .values()
        .filter(|s| s.state == SegState::Active && s.remaining() >= min_split)
        .max_by_key(|s| s.remaining())
        .map(|s| s.index)?;

    let best = segments.get(&best_idx)?;
    let current_pos = best.start_byte + best.downloaded_bytes;
    let remaining = best.end_byte - current_pos + 1;

    if remaining < min_split {
        return None;
    }

    let split_point = aligned_split_point(
        current_pos,
        remaining,
        best.end_byte,
        layout_block_aligned(
            segments,
            segments.values().map(|s| s.end_byte + 1).max().unwrap_or(0),
        ),
    )?;

    let old_end = best.end_byte;
    let new_index = *next_index;
    *next_index += 1;

    // New segment is Pending — a worker will pick it up when idle.
    let new_seg = LiveSegment {
        index: new_index,
        start_byte: split_point,
        end_byte: old_end,
        downloaded_bytes: 0,
        state: SegState::Pending,
    };

    if let Some(orig) = segments.get_mut(&best_idx) {
        orig.end_byte = split_point - 1;
    }

    let assignment = WorkerAssignment {
        seg_index: new_index,
        seg_start: split_point,
        actual_start: split_point,
        seg_end: old_end,
        open_ended: false,
        no_range: false,
    };

    segments.insert(new_index, new_seg);

    log_info!(
        "[coordinator] proactive split: segment {} → new pending segment {} at byte {}",
        best_idx,
        new_index,
        split_point
    );

    Some(NextWork {
        assignment,
        split_parent: Some(best_idx),
    })
}

// ---------------------------------------------------------------------------
// Helper: check completion
// ---------------------------------------------------------------------------

fn has_other_in_flight(segments: &BTreeMap<i32, LiveSegment>, failed_index: i32) -> bool {
    segments
        .values()
        .any(|s| s.index != failed_index && s.state == SegState::Active)
}

fn all_done(segments: &BTreeMap<i32, LiveSegment>) -> bool {
    segments.values().all(|s| s.state == SegState::Completed)
}

// ---------------------------------------------------------------------------
// Helpers: shared state synchronization
// ---------------------------------------------------------------------------

/// Build a fresh `Vec<SegmentProgressInfo>` from the segment map.
fn build_seg_state_vec(segments: &BTreeMap<i32, LiveSegment>) -> Vec<SegmentProgressInfo> {
    segments
        .values()
        .map(|s| SegmentProgressInfo {
            index: s.index,
            start_byte: s.start_byte,
            end_byte: s.end_byte,
            downloaded_bytes: s.downloaded_bytes,
        })
        .collect()
}

/// Overwrite the shared visualization state from the authoritative segment map.
///
/// `downloaded_bytes` is **exclusively owned by the worker** (see ownership
/// contract on [`update_seg_state`]); the coordinator only owns `start_byte` /
/// `end_byte` / `index`.  Naively replacing the whole vector from the
/// coordinator's in-memory map would clobber `downloaded_bytes` with a value
/// that may already be stale — between `sync_downloaded_from_shared` at the top
/// of the Done handler and this call there is an `.await` (persist), during
/// which other active workers keep advancing and writing larger
/// `downloaded_bytes` into `seg_states`.  Writing the smaller stale value back
/// would regress those segments' progress, briefly rewind the UI, and feed a
/// stale split point into `try_split_largest`.
///
/// To honour the single-writer contract we preserve each *existing* segment's
/// `downloaded_bytes` from the current shared state and only let
/// newly-introduced segments (split children, absent from the snapshot) take
/// their value from the map.
fn rebuild_seg_states(
    segments: &BTreeMap<i32, LiveSegment>,
    seg_states: &Arc<StdMutex<Vec<SegmentProgressInfo>>>,
) {
    let mut new_states = build_seg_state_vec(segments);
    if let Ok(mut states) = seg_states.lock() {
        // 快照现有各段 worker 维护的 downloaded_bytes（index → bytes）。
        let existing: HashMap<i32, i64> = states
            .iter()
            .map(|s| (s.index, s.downloaded_bytes))
            .collect();
        // 仅恢复快照中已存在的段；split 新生子段不在其中，保持来自 map 的值。
        for s in &mut new_states {
            if let Some(&dl) = existing.get(&s.index) {
                s.downloaded_bytes = dl;
            }
        }
        *states = new_states;
    }
}

/// 把开放式首段右侧【字节连续且零进度】的 Pending 段全部并入该段。
///
/// DB 先行（单事务）：失败则放弃合并（内存不动），避免内存/DB 段布局分叉。
/// 成功吸收 ≥1 段时置位 `reconnect_hostile`（这条流从此是唯一生命线，掐流
/// 重连必被拒）并重建共享 seg_states。返回吸收的段数。
///
/// 两个调用点：连接级拒绝降级（服务器拒绝新连接但首段流仍活着）与 hint 模式
/// `RangeVerdict { supports_range: false }`（首段 plain GET 流是唯一生命线）。
async fn absorb_pending_into_open_stream(
    db: &Db,
    task_id: &str,
    segments: &mut BTreeMap<i32, LiveSegment>,
    seg_states: &Arc<StdMutex<Vec<SegmentProgressInfo>>>,
    open_ended_streaming: Option<i32>,
    reconnect_hostile: &AtomicBool,
) -> usize {
    let Some(open_idx) = open_ended_streaming else {
        return 0;
    };
    let Some(open_end) = segments
        .get(&open_idx)
        .filter(|s| s.state == SegState::Active)
        .map(|s| s.end_byte)
    else {
        return 0;
    };
    let mut new_end = open_end;
    let mut absorbed: Vec<i32> = Vec::new();
    while let Some((idx, end)) = segments
        .values()
        .find(|s| {
            s.state == SegState::Pending && s.downloaded_bytes == 0 && s.start_byte == new_end + 1
        })
        .map(|s| (s.index, s.end_byte))
    {
        new_end = end;
        absorbed.push(idx);
    }
    if absorbed.is_empty() {
        return 0;
    }
    match db
        .persist_merge(task_id, open_idx, new_end, &absorbed)
        .await
    {
        Ok(()) => {
            for idx in &absorbed {
                segments.remove(idx);
            }
            if let Some(seg) = segments.get_mut(&open_idx) {
                seg.end_byte = new_end;
            }
            rebuild_seg_states(segments, seg_states);
            // 吸收合并 = 配额型端点实锤：这条流从此是唯一生命线，重连必被拒。
            // 提高其停滞容忍，禁止轻易掐流。
            reconnect_hostile.store(true, Ordering::Relaxed);
            log_info!(
                "[coordinator] task {} 开放式首段 #{} 吸收 {} 个 Pending 段（新终点 {}），\
                 复用现有连接续流到文件尾",
                task_id,
                open_idx,
                absorbed.len(),
                new_end
            );
            absorbed.len()
        }
        Err(e) => {
            log_info!(
                "[coordinator] task {} persist_merge 失败：{}，放弃合并走常规降级",
                task_id,
                e
            );
            0
        }
    }
}

/// Sync the coordinator's `downloaded_bytes` for Active segments from the
/// shared state (which workers update in real-time).
///
/// Without this, `try_split_largest` would calculate split points based on
/// the initial `downloaded_bytes` at assignment time, potentially placing the
/// split within an already-downloaded region.
fn sync_downloaded_from_shared(
    segments: &mut BTreeMap<i32, LiveSegment>,
    seg_states: &Arc<StdMutex<Vec<SegmentProgressInfo>>>,
) {
    let snapshot = match seg_states.lock() {
        Ok(guard) => guard.clone(),
        Err(e) => e.into_inner().clone(),
    };
    for info in &snapshot {
        if let Some(seg) = segments.get_mut(&info.index)
            && seg.state == SegState::Active
        {
            seg.downloaded_bytes = info.downloaded_bytes;
        }
    }
}

// ---------------------------------------------------------------------------
// Helper: persist segment changes to DB
// ---------------------------------------------------------------------------

/// Persist a segment change (new segment from split, or re-assigned pending)
/// and optionally the parent whose end_byte was shrunk.
///
/// When a `split_parent` is provided, both the child upsert and the parent
/// end_byte update are persisted in a **single** SQLite transaction via
/// `Db::persist_split`, preventing crash-induced overlaps.
///
/// When no parent is given (simple re-assignment), only the child is upserted.
async fn persist_segment_change(
    db: &Db,
    task_id: &str,
    segments: &BTreeMap<i32, LiveSegment>,
    changed_index: i32,
    split_parent: Option<i32>,
    is_new_segment: bool,
) {
    // 预先规划好的 Pending 段在任务开始时已经整批写进 DB；worker 直接
    // 领取它只是内存里的状态切换（Pending→Active），DB 行没有任何变化。
    // 旧实现每次派工都 upsert 一次，48 段预规划时 24 个 worker 同时完成
    // 第一轮后会串行执行 24 次 SQLite 事务，实测把下载卡住约 10 秒
    // （速度归零，随后才恢复）。非新段、非拆分时直接跳过写库。
    if !is_new_segment && split_parent.is_none() {
        return;
    }
    let Some(seg) = segments.get(&changed_index) else {
        return;
    };
    let t_persist = Instant::now();

    if let Some(parent_idx) = split_parent {
        // Split scenario: atomic transaction for both child + parent.
        if let Some(parent) = segments.get(&parent_idx) {
            if let Err(e) = db
                .persist_split(
                    task_id,
                    seg.index,
                    seg.start_byte,
                    seg.end_byte,
                    seg.downloaded_bytes,
                    parent.index,
                    parent.end_byte,
                )
                .await
            {
                log_info!(
                    "[coordinator] persist_split failed: task={}, child={}, parent={}, err={}",
                    task_id,
                    seg.index,
                    parent.index,
                    e
                );
            }
        } else {
            // Parent not found in map — fall back to child-only upsert.
            if let Err(e) = db
                .upsert_segment(
                    task_id,
                    seg.index,
                    seg.start_byte,
                    seg.end_byte,
                    seg.downloaded_bytes,
                )
                .await
            {
                log_info!(
                    "[coordinator] upsert_segment failed: task={}, seg={}, err={}",
                    task_id,
                    seg.index,
                    e
                );
            }
        }
    } else {
        // No parent — simple upsert (e.g. reassigning a pending segment).
        if let Err(e) = db
            .upsert_segment(
                task_id,
                seg.index,
                seg.start_byte,
                seg.end_byte,
                seg.downloaded_bytes,
            )
            .await
        {
            log_info!(
                "[coordinator] upsert_segment failed: task={}, seg={}, err={}",
                task_id,
                seg.index,
                e
            );
        }
    }
    let persist_ms = t_persist.elapsed().as_millis();
    if persist_ms >= 150 {
        log_info!(
            "[dl-perf] persist_segment_change slow: {}ms seg={} parent={:?}",
            persist_ms,
            changed_index,
            split_parent
        );
    }
}

// ---------------------------------------------------------------------------
// Helper: send split event to Dart
// ---------------------------------------------------------------------------

/// Emit an `EngineEvent::SegmentSplit` so the host can animate the split.
/// 字节区间经 `scope` 平移进任务坐标（索引不动），与 ProgressUpdate 快照的
/// 映射保持一致。
fn send_split_event(
    sink: &dyn EventSink,
    task_id: &str,
    parent_idx: i32,
    child_idx: i32,
    segments: &BTreeMap<i32, LiveSegment>,
    is_proactive: bool,
    scope: ReportScope,
) {
    let Some(parent) = segments.get(&parent_idx) else {
        return;
    };
    let Some(child) = segments.get(&child_idx) else {
        return;
    };

    sink.emit(EngineEvent::SegmentSplit {
        task_id: task_id.to_string(),
        parent_index: parent_idx,
        parent_new_end: parent.end_byte + scope.base,
        child_index: child_idx,
        child_start: child.start_byte + scope.base,
        child_end: child.end_byte + scope.base,
        is_proactive,
        total_segments: segments.len() as i32,
    });

    log_info!(
        "[coordinator] split event sent: parent={} new_end={}, child={} [{}, {}], proactive={}, total={}",
        parent_idx,
        parent.end_byte,
        child_idx,
        child.start_byte,
        child.end_byte,
        is_proactive,
        segments.len()
    );
}

// ---------------------------------------------------------------------------
// Worker implementation
// ---------------------------------------------------------------------------

/// Spawn a worker task that loops: receive assignment → download segment → report.
///
/// The worker reuses its HTTP client (and thus TCP/TLS connections) across
/// multiple segment assignments — achieving IDM-style connection reuse.
#[allow(clippy::too_many_arguments)]
fn spawn_worker(
    worker_id: usize,
    mut assign_rx: mpsc::Receiver<WorkerAssignment>,
    event_tx: mpsc::Sender<WorkerEvent>,
    task_id: String,
    url: String,
    dest: PathBuf,
    use_parts: bool,
    planned_total: Arc<AtomicI64>,
    size_is_estimate: bool,
    first_validators: Arc<StdMutex<Option<(String, String)>>>,
    nodes: Arc<NodePool>,
    cancel_token: CancellationToken,
    conn_sensitive: Arc<AtomicBool>,
    reconnect_hostile: Arc<AtomicBool>,
    range_verdict: Arc<AtomicU8>,
    total_downloaded: Arc<AtomicI64>,
    generation_evidence: Arc<GenerationEvidence>,
    seg_states: Arc<StdMutex<Vec<SegmentProgressInfo>>>,
    db: Db,
    speed_limiter: SpeedLimiter,
    spec: crate::downloader::RequestSpec,
    etag: String,
    last_modified: String,
    sync_gate: FileSyncGate,
    durable_progress: Arc<StdMutex<HashMap<i32, i64>>>,
    scope: ReportScope,
    spawn_gen: i64,
    direct_io: bool,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        // Worker loop: keep accepting assignments until the channel closes.
        while let Some(assignment) = assign_rx.recv().await {
            if cancel_token.is_cancelled() {
                break;
            }

            // 每个 assignment 租借一个节点：段内重试沿用同一租约的 client
            //（keep-alive 连接不丢）；段失败重派后的下一次租借自然避开被
            // 降权/踢除的节点——段间节点切换零新增状态机。
            let lease = nodes.lease();
            let seg_started = Instant::now();
            let lease_pinned = lease.is_pinned();
            let lease_slow_floor_bps = lease.slow_floor_bps();

            crate::perf_probe::record_assign(
                assignment.seg_index,
                assignment.seg_start,
                assignment.seg_end,
                worker_id,
                &lease.describe(),
            );

            let result = do_segment_with_retry(
                &task_id,
                assignment.seg_index,
                &url,
                &dest,
                use_parts,
                assignment.seg_start,
                assignment.actual_start,
                assignment.seg_end,
                assignment.open_ended,
                assignment.no_range,
                // 钉定租约收紧段内重试预算：失败快速上抛交给节点池切换；
                // SYS 租约保持原 5 次预算（唯一数据流，耐心自愈 == 现状）。
                if lease_pinned {
                    PINNED_NODE_MAX_RETRIES
                } else {
                    MAX_RETRIES
                },
                lease_pinned,
                lease_slow_floor_bps,
                lease.client(),
                &cancel_token,
                &conn_sensitive,
                &reconnect_hostile,
                &range_verdict,
                &event_tx,
                &total_downloaded,
                &generation_evidence,
                &planned_total,
                size_is_estimate,
                &first_validators,
                &db,
                &seg_states,
                &speed_limiter,
                &spec,
                &etag,
                &last_modified,
                &sync_gate,
                &durable_progress,
                scope,
                spawn_gen,
                direct_io,
            )
            .await;

            // 健康度回报：成功喂 EWMA（≥256KB 段），失败降权/踢除。
            // 取消不回报（非节点信号）。归还（并发额度）由 lease Drop 承担。
            match &result {
                Ok(downloaded) => nodes.report(
                    &lease,
                    (*downloaded).max(0) as u64,
                    seg_started.elapsed(),
                    Ok(()),
                ),
                Err(DownloadError::Cancelled) => {}
                Err(e) => nodes.report(&lease, 0, seg_started.elapsed(), Err(e)),
            }
            let lease_desc = lease.describe();
            drop(lease);

            match result {
                Ok(downloaded) => {
                    crate::perf_probe::record_done(assignment.seg_index, downloaded, worker_id);
                    let _ = event_tx
                        .send(WorkerEvent::Done {
                            worker_id,
                            seg_index: assignment.seg_index,
                            downloaded_bytes: downloaded,
                        })
                        .await;
                }
                Err(DownloadError::Cancelled) => {
                    // Don't report — coordinator already knows via cancel_token.
                    break;
                }
                Err(e) => {
                    // TrueSizeLarger 是【可恢复的协调级事件】而非 worker 致命错误：
                    // coordinator 就地扩容后会立刻给本 worker 重新派工，故报告后
                    // 【保活】等待下一个 assignment（coordinator 退休本 worker 或
                    // 结束时关闭 channel，recv 返回 None 自然退出）。其余错误维持
                    // 原语义：报告后退出。
                    //
                    // 多节点池的【钉定】租约上，节点可归因错误（连接失败/超时/
                    // 停滞/validator 不一致/HTTP 拒绝）翻译为 CdnNodeFailed
                    //（同为可恢复：coordinator 回收段重派，绝不升级为任务失败）。
                    // SYS 租约的错误保持原样——语义与无聚合时完全一致。
                    let e = if lease_pinned && crate::cdn::is_node_attributable(&e) {
                        log_info!(
                            "[worker {}] task {} seg {} 节点 {} 可归因失败，翻译为 CdnNodeFailed: {}",
                            worker_id,
                            task_id,
                            assignment.seg_index,
                            lease_desc,
                            e
                        );
                        DownloadError::CdnNodeFailed(format!("node {lease_desc}: {e}"))
                    } else {
                        e
                    };
                    let recoverable = matches!(
                        e,
                        DownloadError::TrueSizeLarger(_) | DownloadError::CdnNodeFailed(_)
                    );
                    let _ = event_tx
                        .send(WorkerEvent::Failed {
                            worker_id,
                            seg_index: assignment.seg_index,
                            error: e,
                        })
                        .await;
                    if !recoverable {
                        break;
                    }
                }
            }
        }
    })
}

// ---------------------------------------------------------------------------
// Segment download with retry
// ---------------------------------------------------------------------------

/// HTTP 400 Bad Request 判定。
///
/// 配额型下载端点（fnOS `multiple-download?token=`：一个 token 只允许固定次数
/// 成功 GET）对超额请求返回 400 而非 403/429。coordinator 仅在同 generation
/// 仍有其他请求在途时把 400 归入连接级拒绝走降级；且 400 绝不写入域名连接数
/// 缓存（语义宽泛，避免把坏 URL 学习成主机级降速）。
fn is_http_400(e: &DownloadError) -> bool {
    matches!(
        e,
        DownloadError::Request(req_err)
            if req_err.status() == Some(reqwest::StatusCode::BAD_REQUEST)
    )
}

/// Download a single segment with automatic retry on transient failures.
/// Returns the total `downloaded_bytes` for this segment on success.
#[allow(clippy::too_many_arguments)]
async fn do_segment_with_retry(
    task_id: &str,
    seg_idx: i32,
    url: &str,
    dest: &Path,
    use_parts: bool,
    seg_start: i64,
    mut actual_start: i64,
    mut seg_end: i64,
    open_ended: bool,
    no_range: bool,
    // 段内瞬时错误重试预算：SYS 租约 = MAX_RETRIES，钉定租约 =
    // PINNED_NODE_MAX_RETRIES（快速上抛交给节点池切换）。
    max_retries: u32,
    pinned_node: bool,
    pinned_slow_floor_bps: f64,
    client: &Client,
    cancel: &CancellationToken,
    conn_sensitive: &AtomicBool,
    reconnect_hostile: &AtomicBool,
    range_verdict: &AtomicU8,
    event_tx: &mpsc::Sender<WorkerEvent>,
    total_downloaded: &AtomicI64,
    generation_evidence: &GenerationEvidence,
    planned_total: &AtomicI64,
    size_is_estimate: bool,
    first_validators: &StdMutex<Option<(String, String)>>,
    db: &Db,
    seg_states: &Arc<StdMutex<Vec<SegmentProgressInfo>>>,
    speed_limiter: &SpeedLimiter,
    spec: &crate::downloader::RequestSpec,
    expected_etag: &str,
    expected_last_modified: &str,
    sync_gate: &FileSyncGate,
    durable_progress: &StdMutex<HashMap<i32, i64>>,
    scope: ReportScope,
    spawn_gen: i64,
    direct_io: bool,
) -> Result<i64, DownloadError> {
    let mut attempts = 0u32;
    // open-ended 首响应 Established 事件 latch：整段重试生命周期内只发一次。
    let mut open_ended_established_sent = false;

    loop {
        match do_segment(
            task_id,
            seg_idx,
            url,
            dest,
            use_parts,
            seg_start,
            actual_start,
            seg_end,
            open_ended,
            no_range,
            pinned_node,
            pinned_slow_floor_bps,
            client,
            cancel,
            conn_sensitive,
            reconnect_hostile,
            &mut open_ended_established_sent,
            range_verdict,
            event_tx,
            total_downloaded,
            generation_evidence,
            planned_total,
            size_is_estimate,
            first_validators,
            db,
            seg_states,
            speed_limiter,
            spec,
            expected_etag,
            expected_last_modified,
            sync_gate,
            durable_progress,
            scope,
            spawn_gen,
            direct_io,
        )
        .await
        {
            Ok(dl) => return Ok(dl),
            Err(DownloadError::Cancelled) => return Err(DownloadError::Cancelled),
            // 文件版本变化：重试必然拿到同样的 200（validator 永不再匹配），且旧数据
            // 已作废。立即返回，让 coordinator 走 Path B → run_download_inner 清空临时
            // 文件 + 重下新版本；绝不当瞬时错误退避重试（那会空烧退避并误入串行降级
            // 死循环，最终以误导性的"服务器拒绝所有连接"报错）。
            Err(e @ DownloadError::VersionChanged(_)) => return Err(e),
            // Range 错位：服务器回 206 却发【从 0 的全量流】（Content-Range 起点不符，
            // 如 123 盘失效签名 URL）。系统性错误——重试必然拿到同样错位响应，且已写入
            // 的数据是错位垃圾。立即返回让 coordinator 走 Path B → run_download_inner
            // 清空临时文件 + 回退单流；绝不当瞬时错误退避重试。
            Err(e @ DownloadError::RangeMisaligned(_)) => return Err(e),
            // 服务器自报真实大小明显大于规划：系统性错误（重试必然拿到同样的
            // Content-Range 分母），需要 coordinator 就地扩容（延长预分配 + 追加
            // 尾段）后重新派工。
            // 立即返回，绝不当瞬时错误退避重试（BUG-HTTP-HINT-UNDERSIZED）。
            Err(e @ DownloadError::TrueSizeLarger(_)) => return Err(e),
            // 多节点钉定租约上的线路错误/停滞/截断可归因给当前节点：不在这条
            // 慢节点上原地退避重试，立刻交给协调器换下一个上游，避免长尾拖住整单。
            Err(e) if pinned_node && crate::cdn::is_node_attributable(&e) => {
                log_info!(
                    "[segment-retry] task {} seg {} pinned node attributable failure, handoff: {}",
                    task_id,
                    seg_idx,
                    e
                );
                return Err(e);
            }
            // RangeNotSupported 的两义性处理：
            //   • 没有任何可保留进度：立即返回，让 coordinator 快速回退单流；
            //   • 已有进度（含恢复前历史进度）：按瞬时 200 重试，避免一次响应
            //     波动清掉大文件断点。
            Err(e @ DownloadError::RangeNotSupported(_))
                if total_downloaded.load(Ordering::Relaxed) == 0 =>
            {
                return Err(e);
            }
            Err(e) => {
                // 403/429 是服务器明确拒绝多连接；400 在配额型端点同样意味着
                // "这条连接不会被服务"（见 is_http_400）——重试只会空烧退避，
                // 还会拖慢 coordinator 的开放式首段吸收时机（需要在其余 worker
                // 尽快报告失败后立即扩容其预算）。跳过重试直接上报分类处置。
                if is_server_rejection(&e) || is_http_400(&e) {
                    log_info!(
                        "[segment-retry] task {} seg {} 收到服务器拒绝，跳过重试直接上报",
                        task_id,
                        seg_idx
                    );
                    return Err(e);
                }
                // no_range 段（hint 首枪 plain GET）已写入部分字节后中途断流/停滞：
                // 若 Range 裁决为不支持，重连只能带 Range（plain GET 无法从偏移
                // 续传），而带 Range 会作废配额型 token（fnOS 实测）——不重试，
                // 直接上报（fail-loud + 数据保留），把"是否重下"留给用户决策，
                // 绝不替端点烧掉可能仍有效的 token。
                if no_range
                    && actual_start > seg_start
                    && range_verdict.load(Ordering::Relaxed) == RANGE_VERDICT_UNSUPPORTED
                {
                    log_info!(
                        "[segment-retry] task {} seg {} plain 流中途断开且服务器不支持 Range，\
                         跳过带 Range 的重连直接上报",
                        task_id,
                        seg_idx
                    );
                    return Err(e);
                }
                attempts += 1;
                if attempts >= max_retries {
                    return Err(e);
                }
                // 瞬时失败必须留痕：截断/停滞/网络错误此前静默进退避，日志里
                // 只见"最后一击"（如重连撞 400），无法还原首因（断流 vs 停滞）。
                log_info!(
                    "[segment-retry] task {} seg {} 瞬时失败（第 {}/{} 次重试前）：{}",
                    task_id,
                    seg_idx,
                    attempts,
                    max_retries,
                    e
                );
                // Recover actual_start *and* seg_end from DB for partial progress.
                // seg_end may have been shrunk by a coordinator split since we started.
                if let Ok(segs) = db.load_segments(task_id).await
                    && let Some(seg) = segs.iter().find(|s| s.index == seg_idx)
                {
                    seg_end = seg.end_byte;
                    actual_start = seg_start + seg.downloaded_bytes;
                    if actual_start > seg_end {
                        // Segment completed during previous attempt.
                        return Ok(seg.downloaded_bytes);
                    }
                }
                // Full Jitter：分段重试退避加抖动（调研 §7-E）
                let delay = crate::downloader::jittered(
                    RETRY_BASE_DELAY * 2u32.saturating_pow(attempts - 1),
                );
                tokio::select! {
                    _ = cancel.cancelled() => return Err(DownloadError::Cancelled),
                    _ = tokio::time::sleep(delay) => {}
                }
            }
        }
    }
}

/// Download a single segment.  Returns `downloaded_bytes` for the segment.
///
/// The worker detects dynamic segment shrinking (from coordinator splits) by
/// reading the shared `seg_states` **before** each write.  Writes are truncated
/// at the effective boundary to prevent cross-segment data corruption.
#[allow(clippy::too_many_arguments)]
async fn do_segment(
    task_id: &str,
    seg_idx: i32,
    url: &str,
    dest: &Path,
    use_parts: bool,
    seg_start: i64,
    actual_start: i64,
    seg_end: i64,
    open_ended: bool,
    // hint 模式（Range 未经验证）的首连接：不带 Range/If-Range 的 plain GET，
    // 仅在 actual_start == 0 时生效（重试推进起点后自然回到带 Range 路径）。
    no_range: bool,
    pinned_node: bool,
    pinned_slow_floor_bps: f64,
    client: &Client,
    cancel: &CancellationToken,
    conn_sensitive: &AtomicBool,
    reconnect_hostile: &AtomicBool,
    // open-ended 首响应 Established 事件 latch（由 with_retry 持有，重试不重发）。
    open_ended_established_sent: &mut bool,
    // Range 能力裁决（RANGE_VERDICT_*）：仍为 UNKNOWN 时由本函数依据首响应
    // 裁决（206 或 `Accept-Ranges: bytes` → SUPPORTED，否则 UNSUPPORTED），
    // 并经 `event_tx` 通知 coordinator（吸收/放行 ramp）。
    range_verdict: &AtomicU8,
    event_tx: &mpsc::Sender<WorkerEvent>,
    total_downloaded: &AtomicI64,
    generation_evidence: &GenerationEvidence,
    // 当前规划总大小的共享视图（coordinator 就地扩容时更新，见 planned_total 注释）。
    planned_total: &AtomicI64,
    // `planned_total` 是否为【未经 probe 验证的估计值】（fresh hint 模式）。true 时
    // Content-Range 分母才是权威真实大小，扩容检查采零容差；见下方 size-check 注释。
    size_is_estimate: bool,
    // hint 模式跨段版本一致性基线（首个 206 的 validator latch），见
    // check_cross_segment_validators。
    first_validators: &StdMutex<Option<(String, String)>>,
    db: &Db,
    seg_states: &Arc<StdMutex<Vec<SegmentProgressInfo>>>,
    speed_limiter: &SpeedLimiter,
    spec: &crate::downloader::RequestSpec,
    expected_etag: &str,
    expected_last_modified: &str,
    sync_gate: &FileSyncGate,
    durable_progress: &StdMutex<HashMap<i32, i64>>,
    scope: ReportScope,
    spawn_gen: i64,
    direct_io: bool,
) -> Result<i64, DownloadError> {
    if actual_start > seg_end {
        // Already complete.
        return Ok(seg_end - seg_start + 1);
    }
    // 直写模式（Windows 单文件 + 对齐布局 + 磁盘探测通过）：本段起点必须是
    // DIRECT_BLOCK 整数倍（对齐布局保证；子段/短量拆段可能非对齐 → 本段退回缓冲写）。
    // 续传起点同样向下对齐到块边界，保证无缓冲写的偏移对齐（至多重下 < 1MB）。
    let direct = direct_io && !use_parts && seg_start % crate::direct_io::DIRECT_BLOCK_I64 == 0;
    let actual_start = if direct && actual_start > seg_start {
        crate::direct_io::align_down(actual_start, crate::direct_io::DIRECT_BLOCK_I64).max(seg_start)
    } else {
        actual_start
    };
    if actual_start > seg_end {
        return Ok(seg_start.max(actual_start) - seg_start);
    }

    // hint 模式首连接完全不带 Range；其余分段与 aria2 一致，只发送 Range。
    // 部分一次性签名端点会把 If-Range 视为签名外请求头并立即作废 URL，
    // 收到 403 后再重试纯 Range 已无法恢复。版本一致性由 206 响应的
    // ETag/Last-Modified 后验校验保证。
    let plain_first = no_range && actual_start == 0;
    // 多段下载始终用 GET——上游 resolve_file_info 已确保 spec.is_get_like()。
    let range = if open_ended {
        format!("bytes={actual_start}-")
    } else {
        format!("bytes={}-{}", actual_start, seg_end)
    };
    let mut req = crate::downloader::build_request(client, url, reqwest::Method::GET, spec);
    if !plain_first {
        req = req.header("Range", &range);
    }
    // 等响应头与 cancel 竞速：惩罚型/停滞服务器可能接受 TCP 连接后长时间不回
    // 响应头（client 只有 connect_timeout，响应头无超时），若不竞速，删除/取消
    // 任务会被卡在这里直到服务器开口。
    let send = req.send();
    let resp = if pinned_node {
        tokio::select! {
            _ = cancel.cancelled() => return Err(DownloadError::Cancelled),
            r = tokio::time::timeout(PINNED_RESPONSE_HEADER_TIMEOUT, send) => match r {
                Ok(Ok(resp)) => resp,
                Ok(Err(e)) => return Err(DownloadError::Request(e)),
                Err(_) => return Err(DownloadError::Other(format!(
                    "segment {seg_idx} stalled: pinned node response header timeout"
                ))),
            },
        }
    } else {
        tokio::select! {
            _ = cancel.cancelled() => return Err(DownloadError::Cancelled),
            r = send => r?,
        }
    };
    let resp = resp.error_for_status()?;

    // --- Range 能力裁决（hint 模式，每任务恰好一次）------------------------
    // 依据首个成功响应：206（服务器履行了 Range）或 200 携带
    // `Accept-Ranges: bytes`（plain GET 下服务器自述支持）→ SUPPORTED；
    // 否则 UNSUPPORTED。CAS 保证只裁决一次；事件必须在进入写循环【之前】
    // 送出——UNSUPPORTED 时 coordinator 要赶在本段预算耗尽前完成吸收合并。
    if range_verdict.load(Ordering::Relaxed) == RANGE_VERDICT_UNKNOWN {
        let supports_range = resp.status() == reqwest::StatusCode::PARTIAL_CONTENT
            || resp
                .headers()
                .get(reqwest::header::ACCEPT_RANGES)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.eq_ignore_ascii_case("bytes"));
        let verdict = if supports_range {
            RANGE_VERDICT_SUPPORTED
        } else {
            RANGE_VERDICT_UNSUPPORTED
        };
        if range_verdict
            .compare_exchange(
                RANGE_VERDICT_UNKNOWN,
                verdict,
                Ordering::Relaxed,
                Ordering::Relaxed,
            )
            .is_ok()
        {
            let _ = event_tx
                .send(WorkerEvent::RangeVerdict { supports_range })
                .await;
        }
    }

    // --- Range support verification ----------------------------------------
    // We sent a `Range: bytes=X-Y` header; the server MUST respond with 206
    // Partial Content if it honours Range requests.  A 200 OK response means
    // the server ignored the Range header and is streaming the full file from
    // byte 0 — writing that body at `actual_start` would overwrite adjacent
    // segments and silently corrupt the assembled output file.
    //
    // Observed with FnOS NAS "multiple-download?token=..." endpoints: the
    // server accepts the Range header syntactically but always replies 200 +
    // full content, making multi-segment assembly impossible.
    //
    // Fix: record the host so future tasks automatically use single-stream
    // mode (24 h TTL via the existing single-conn cache); return an error so
    // the coordinator cancels all workers for the current attempt.  On retry
    // the cached policy kicks in and the download proceeds in single-stream.
    if resp.status() != reqwest::StatusCode::PARTIAL_CONTENT {
        // Range 返回 non-206 时先依据响应 validator 区分文件版本变化与真正不支持
        // Range；不能把一次文件替换误记成整个域名 24h 单连接。
        let resp_etag = resp
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let resp_lm = resp
            .headers()
            .get(reqwest::header::LAST_MODIFIED)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let version_changed = !plain_first
            && ((!expected_etag.is_empty() && !resp_etag.is_empty() && resp_etag != expected_etag)
                || (!expected_last_modified.is_empty()
                    && !resp_lm.is_empty()
                    && resp_lm != expected_last_modified));
        // validator 变化：清空旧数据重下新版本；不污染域名连接能力缓存。
        if version_changed {
            return Err(DownloadError::VersionChanged(resp.status().to_string()));
        }

        // 开放式首段 + 从 0 起：200 全量流与我们请求的字节完全一致（服务器
        // 忽略/不支持 Range 时对 `bytes=0-` 返回整文件），直接采用——写循环按
        // 共享预算截断，行为与 206 无异。不置 conn_sensitive、不记录单连接
        // 缓存（这条流本身就是最优路径；其余 worker 的非 206 照常走信号路径）。
        let accepted_open_ended_200 =
            open_ended && actual_start == 0 && resp.status() == reqwest::StatusCode::OK;
        if !accepted_open_ended_200 {
            // 连接敏感信号：服务器对 Range 请求返回了非 206（且非版本变化）——典型于 alist
            // 代理云盘在连接压力下偶发全量响应。置位后 coordinator 衰减【主动拆分】以降低连接
            // churn，减少后续瞬时 200 的发生（保留 reactive 拆分做尾段抢救）。一次性 latch，
            // 仅首次置位打日志。
            if !conn_sensitive.swap(true, Ordering::Relaxed) {
                log_info!(
                    "[coordinator] task {} 检测到连接敏感（服务器对 Range 请求返回 {}），\
                 停止主动拆分以降低连接 churn",
                    task_id,
                    resp.status()
                );
            }
            // 历史或本轮任一成功 Range 都证明该主机具备 Range 能力；偶发 200
            // 不能把整个域名标记成单连接。
            if total_downloaded.load(Ordering::Relaxed) == 0 {
                record_single_conn_domain_persist(url, db);
            }
            return Err(DownloadError::RangeNotSupported(resp.status().to_string()));
        }
        log_info!(
            "[coordinator] task {} seg {} 开放式首段收到 200 全量流（{}），\
             从 0 起字节等价，直接采用",
            task_id,
            seg_idx,
            if plain_first {
                "hint 首连接 plain GET"
            } else {
                "服务器忽略 Range"
            }
        );
    }

    // --- Content-Range 起点对齐校验（BUG-CDN-206-BYTE0-FULLSTREAM）----------
    // 收到 206 不代表服务器真的返回了我们请求的区间。劣质 CDN（如 123 盘免费下载
    // 节点）在签名 URL 失效/超配额时，对 `Range: bytes=X-Y` 回 206 却发【从 byte 0
    // 的全量流】（Content-Range 起点为 0，或整体缺失）。若不校验，seek(actual_start)
    // 后写入的是文件开头字节 → 字节数写满区间（骗过末尾仅校验字节数量的完整性
    // 检查），但内容整体错位 → 完整大小的损坏文件（无 checksum 时无法察觉）。
    // 这里断言 Content-Range 起点 == 本段请求起点，不符则返回 RangeMisaligned，由
    // coordinator 走 Path B 回退单流（单流全量请求不带 Range，服务器"忽略 Range 返
    // 全量"的行为反而正常，能下到正确文件）。不置 conn_sensitive——这不是连接压力
    // 而是链接失效，且随后 Path B 会取消所有 worker。
    let cr_start = crate::downloader::parse_content_range_start(resp.headers());
    if crate::downloader::is_range_response_misaligned(cr_start, actual_start) {
        log_info!(
            "[coordinator] task {} seg {} Content-Range 错位：请求起点 {} 但响应起点 {:?}\
             （服务器在 206 上返回错位/从-0 的全量流），回退单流",
            task_id,
            seg_idx,
            actual_start,
            cr_start
        );
        return Err(DownloadError::RangeMisaligned(format!(
            "segment {}: requested Range start {} but response Content-Range start is {:?}",
            seg_idx, actual_start, cr_start
        )));
    }

    // --- ETag / Last-Modified consistency check -----------------------------
    // Verify that this segment's response comes from the same file version as
    // the initial probe.  A mismatch means the server updated the file while
    // we're downloading — the resulting file would be a corrupt splice of two
    // different versions.
    //
    // 版本一致性守卫【先于】下方的“真实大小 > 规划”扩容检查执行：文件在下载中途被
    // 替换应被判定为【版本变化】（fail-fast），而不是先触发一次整体扩容重下、再在
    // 陈旧 validator 上失败。（fresh hint 模式下 expected_etag 为空 → 守卫被跳过，此
    // 次序调整只影响 probe 验证过的下载。）
    //
    // Only check when the probe returned a non-empty value AND the segment
    // response also provides the header.  Many CDN edge servers strip these
    // headers on Range responses, so a missing header is not an error.
    if !expected_etag.is_empty()
        && let Some(resp_etag) = resp.headers().get(reqwest::header::ETAG)
        && let Ok(resp_etag_str) = resp_etag.to_str()
        && !resp_etag_str.is_empty()
        && resp_etag_str != expected_etag
    {
        return Err(DownloadError::Other(format!(
            "segment {}: ETag mismatch — probe=\"{}\", segment=\"{}\". \
             The file may have changed on the server during download.",
            seg_idx, expected_etag, resp_etag_str
        )));
    }
    if !expected_last_modified.is_empty()
        && let Some(resp_lm) = resp.headers().get(reqwest::header::LAST_MODIFIED)
        && let Ok(resp_lm_str) = resp_lm.to_str()
        && !resp_lm_str.is_empty()
        && resp_lm_str != expected_last_modified
    {
        return Err(DownloadError::Other(format!(
            "segment {}: Last-Modified mismatch — probe=\"{}\", segment=\"{}\". \
             The file may have changed on the server during download.",
            seg_idx, expected_last_modified, resp_lm_str
        )));
    }

    // --- hint 模式（无 probe 基线）的跨段版本一致性 latch --------------------
    // probe 被跳过时 expected_etag/expected_last_modified 均为空，上方两个守卫恒
    // 不生效——多段之间没有任何版本一致性保障：文件在下载中途被【替换】会拼出
    // 新旧混合的静默损坏文件（含就地扩容追加的尾段与前缀不同版本的情形）。这里
    // 以第一个 206 响应携带的 validator 为基线，之后所有段与之比较；漂移 →
    // VersionChanged（Path B 清空回退单流，重下新版本）。比较策略与 probe 路径
    // 一致：双方非空才比较，CDN 剥离 validator 时永不误报。
    if expected_etag.is_empty() && expected_last_modified.is_empty() {
        let resp_etag = resp
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let resp_lm = resp
            .headers()
            .get(reqwest::header::LAST_MODIFIED)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if let Err((base_etag, base_lm)) =
            check_cross_segment_validators(first_validators, resp_etag, resp_lm)
        {
            log_info!(
                "[coordinator] task {} seg {} 跨段 validator 漂移（基线 etag=\"{}\" lm=\"{}\"，\
                 本段 etag=\"{}\" lm=\"{}\"）——文件在下载中被替换，回退重下",
                task_id,
                seg_idx,
                base_etag,
                base_lm,
                resp_etag,
                resp_lm
            );
            return Err(DownloadError::VersionChanged(format!(
                "segment {seg_idx}: validators drifted across segment responses \
                 (baseline etag=\"{base_etag}\" lm=\"{base_lm}\", \
                 got etag=\"{resp_etag}\" lm=\"{resp_lm}\")"
            )));
        }

        // hint 模式无 probe 基线：`tasks.orig_etag`/`orig_last_modified` 仍是空串。
        // use_server_time 完成时靠 apply_server_mtime 读它落地文件 mtime,但多段路径
        // 没有单流那样"直接锁存实际响应"的出口(见 run_download_inner 的
        // single_result.latched_last_modified)——浏览器扩展 takeover 的大文件走多段,
        // 永远拿不到服务器时间(use_server_time 静默失效,BUG-HINT-MULTISEG-NO-MTIME)。
        // 这里把已通过跨段一致性校验的 validator 落库,供 run_download_inner 完成后
        // 回读;每段都会重复写入同一份值,幂等无害。
        if (!resp_etag.is_empty() || !resp_lm.is_empty())
            && let Err(e) = db.set_task_validator(task_id, resp_etag, resp_lm).await
        {
            log_info!(
                "[coordinator] task {} 持久化 hint 模式 validator 失败:{}(use_server_time 可能回退本地时间)",
                task_id,
                e
            );
        }
    }

    // --- 服务器自报真实总大小 > 规划总大小 → 规划偏小，继续会静默截断 -------------
    // 合法 206 的 `Content-Range: bytes X-Y/<total>` 分母是服务器【自报的真实总大小】。
    // 当它大于当前规划的 planned_total 时，规划区间 [0, planned) 只覆盖了文件前缀——
    // 典型：浏览器扩展在 <video> Range 流式播放【渐进上传中】的视频时抓到【当时的部分
    // 大小】并作为 hint 传入，hint 模式跳过 probe 把偏小 hint 当权威总大小
    // （BUG-HTTP-HINT-UNDERSIZED）。返回 TrueSizeLarger 让 coordinator【就地扩容】
    // （延长预分配 + 追加尾段，已下数据零丢弃）后重新派工，下满整文件。
    //
    // planned 必须从共享 planned_total【实时读取】：扩容后 coordinator 已更新该值，
    // 若用 worker 启动时的栈上拷贝，尾段会对同一分母反复误报、永不收敛。
    //
    // 漂移容差取决于 planned 的【来源可信度】（size_is_estimate）：
    //   • size_is_estimate=true（fresh hint 模式）：planned 只是扩展抓到的、未经
    //     probe 验证的猜测值，而 Content-Range 分母才是服务器自报的【权威真实大小】。
    //     故【零容差】——只要 true_total > planned（精确）即触发扩容。任何非零容差
    //     都会重新打开静默截断窗口（例：hint 2_985_000 vs 真实 3_000_000，缺口 15_000
    //     < 1% 容差 29_850 → 尾部 15 KB 被静默丢弃）。
    //   • size_is_estimate=false（resume/probe 路径）：planned 已被 probe/DB 校准，
    //     与磁盘上的分段边界一致。沿用 resume 端一致的 CDN 漂移容差（1%，上限 1MB），
    //     仅在真实大小【明显】更大时才触发，避免与 resume 的“trust DB segments”小漂移
    //     决策相互打架；正常多段（规划值==真实大小，分母相等）永不触发，不影响吞吐。
    // 开放式首段的 200 全量流没有 Content-Range，但其 Content-Length 就是服务器
    // 自报的真实总大小，同样参与"规划偏小"检查（hint 偏小时照常触发就地扩容）。
    let reported_total =
        crate::downloader::parse_content_range_total(resp.headers()).or_else(|| {
            if resp.status() == reqwest::StatusCode::OK {
                resp.headers()
                    .get(reqwest::header::CONTENT_LENGTH)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.parse::<i64>().ok())
                    .filter(|v| *v > 0)
            } else {
                None
            }
        });
    if let Some(true_total) = reported_total {
        let planned = planned_total.load(Ordering::Relaxed);
        let drift_tolerance = if size_is_estimate || scope.strict_total {
            0
        } else {
            (planned / 100).clamp(1, 1_048_576)
        };
        if true_total > planned + drift_tolerance {
            log_info!(
                "[coordinator] task {} seg {} 服务器自报真实大小 {} > 规划总大小 {}（漂移容差 \
                 {}，size_is_estimate={}），hint 偏小/文件增长——就地扩容下满整文件",
                task_id,
                seg_idx,
                true_total,
                planned,
                drift_tolerance,
                size_is_estimate
            );
            return Err(DownloadError::TrueSizeLarger(true_total));
        }
    }

    // Safety net: if a Range response carries Content-Encoding, the raw
    // compressed bytes cannot be spliced into the correct file offset — each
    // segment would need independent decompression but the decompressed size
    // is unpredictable, making precise byte-range assembly impossible.
    //
    // The probe phase now checks GET Range:0-0 specifically and disables
    // multi-segment when Range responses are compressed.  Reaching this point
    // with compression means the server changed behaviour between probe and
    // download (e.g. CDN edge node rotation).  This is extremely rare but we
    // must guard against it to prevent silent file corruption.
    if let Some(enc) = crate::downloader::detect_content_encoding(resp.headers()) {
        // Record the domain so that the retry (or any future task for this
        // host) automatically uses single-stream mode.
        record_single_conn_domain_persist(url, db);
        return Err(DownloadError::Other(format!(
            "segment {}: server returned Content-Encoding ({:?}) on a Range response. \
             Compressed byte ranges cannot be assembled into a valid file. \
             Please retry — the download will use single-stream mode.",
            seg_idx, enc
        )));
    }
    // 未知但存在的 Content-Encoding（如 compress）：detect 返回 None 会被当 identity
    // 原样拼接 → 损坏。同样回退单流（BUG-HTTP-UNKNOWN-ENCODING-RAW 的多段对应面）。
    if let Some(unknown) = crate::downloader::unsupported_content_encoding(resp.headers()) {
        record_single_conn_domain_persist(url, db);
        return Err(DownloadError::Other(format!(
            "segment {seg_idx}: server returned unsupported Content-Encoding '{unknown}' on a \
             Range response; cannot assemble byte ranges. Please retry in single-stream mode."
        )));
    }

    // 注：旧版本会在 segment 0 响应中提取 Content-Disposition 的"更好文件名"
    // 写入 DB 并通知 Dart UI，run_download_inner 末尾再据此 dedup + 重定向
    // dest_path。该机制已移除——新架构下文件名由 DownloadManager 在
    // do_start_task 同步段统一决策（probe 阶段读取 Content-Disposition），
    // 所有下载器内部不再变更文件名，避免与 manager 的 reserved_temp_paths
    // 协调断裂导致并发冲突（参见 PR #296 自我冲突回归 bug）。

    // open-ended 首响应已通过全部校验、即将读 body：通知 coordinator 立即
    // 放队（不必等下一个 ramp tick）。latch 保证重试路径不重发。
    // hint 模式 RangeVerdict 已在上方先发，保证 coordinator 先处理裁决。
    if open_ended && !*open_ended_established_sent {
        *open_ended_established_sent = true;
        let _ = event_tx.send(WorkerEvent::OpenEndedEstablished).await;
    }

    // 到这里响应已通过状态、Range、validator、大小与编码校验；在 body 流存活
    // 期间登记为“当前 generation 正在被服务”。403/429 只有与这份同时成功证据
    // 并存，才有资格学习域名连接上限。
    let _active_response = generation_evidence.response_started();

    let mut stream = resp.bytes_stream();

    // Windows: each segment appends sequentially to its own part file (avoids
    // NTFS valid-data-length zero-fill on scattered writes). Legacy path writes
    // straight into the preallocated single temp file.
    // 每个分段只顺序追加到自己的 part 文件，NTFS 全程看不到跨段随机写。
    // 下载结束后由 merge_part_files 以单个大缓冲顺序合并到目标文件。
    let write_path = if use_parts {
        part_file_for(dest, seg_idx)
    } else {
        dest.to_path_buf()
    };
    let mut seg_downloaded = actual_start - seg_start;
    // 本次 attempt 的起点相对段起点的已完成字节数（续传时 > 0）。
    let base_done = actual_start - seg_start;
    // 【PERF-FIX-1】目标文件标识（后台刷盘器按它区分不同任务的已发布水位）。
    let file_id = file_identity(&write_path);
    let mut sink: crate::direct_io::SegSink = if direct {
        // 直写：独立句柄（NO_BUFFERING|WRITE_THROUGH）+ 1 块 1MB 对齐缓冲；
        // 满块交给全局单线程写泵（QD=1）串行落盘并等待写穿确认，再继续读网络。
        // 数据从 actual_start（块对齐）起按块顺序写出，不经页缓存 → 不产生
        // 脏页积压、不触发系统写节流，也不会撞上 QLC 盘的队列深度悬崖。
        let w = crate::direct_io::DirectWriter::open(&write_path, actual_start as u64)?;
        crate::direct_io::SegSink::Direct(w)
    } else {
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .open(&write_path)
            .await?;
        let seg_remaining = seg_end - actual_start + 1;
        let buf_cap = buf_writer_capacity_for_segment(seg_remaining);
        let mut w = tokio::io::BufWriter::with_capacity(buf_cap, file);
        let write_offset = if use_parts {
            seg_downloaded as u64
        } else {
            actual_start as u64
        };
        w.seek(std::io::SeekFrom::Start(write_offset)).await?;
        crate::direct_io::SegSink::Buffered(w)
    };
    let mut last_db_save = Instant::now();
    // 性能探针：段级速率采样（默认关闭，零开销）。
    let seg_probe = crate::perf_probe::SegProbe::start(seg_idx, actual_start, seg_end);
    // durable_offset：仅记录【已被 fdatasync 覆盖】的偏移，供周期落库使用，以维持
    // BUG-COORD-FSYNC 不变式（"DB 偏移 <= 已持久化字节"）。异常退出/段完成路径不
    // 经此水位，直接 fsync + 落 seg_downloaded（见循环内各 break 分支及循环后收尾）。
    // pending_snap 暂存"已写入页缓存但尚未被 fsync 覆盖"的最新快照，待后续 fsync
    // 覆盖后提交，使各段落库水位仅滞后约一个落库周期。
    let mut durable_offset = seg_downloaded;
    let mut pending_snap: Option<(i64, Instant)> = None;

    // The effective end byte, which may shrink if the coordinator splits us.
    //
    // This is a *read-only mirror* of `seg_states[seg_idx].end_byte`.  The
    // coordinator owns the canonical value (see ownership contract on
    // `update_seg_state`); we re-read it before each write to honour any
    // split that happened since our last chunk.
    let mut effective_end = seg_end;

    // 性能探针：停滞检测。stalled=true 表示上一个 chunk 迟迟未到（超时分支
    // 即将返回错误），此处记录该段最后一次收到数据到停滞被发现的间隔，
    // 便于区分「服务器不吐数据」与「本地写盘卡住」。
    let mut last_chunk_at = Instant::now();
    // 钉定节点低速窗口：只累计【等待网络数据】的时间与字节（net_wait），不把
    // 写盘/页缓存阻塞的时间算进节点速率——磁盘一次写回停顿会把无辜的快速节点
    // 误判成慢节点并踢出池子，制造"下载中段换路 → 掉到 5MB/s"的假性掉速。
    let mut pinned_slow_net: Duration = Duration::ZERO;
    let mut pinned_slow_bytes = 0u64;
    // 性能探针：写路径相位计时（net/wait chunk、write、flush、sync）。
    let mut phase = crate::perf_probe::PhaseTimers::default();
    // 诊断开关：LUNATH_DL_DISCARD=1 时不真正落盘（只推进字节计数），
    // 用于判定瓶颈在【磁盘写路径】还是【引擎调度/网络】。生产路径永不开启。
    let discard_writes = std::env::var("LUNATH_DL_DISCARD").is_ok();
    // 性能探针：chunk 计数（用于算平均 chunk 大小与每 chunk 开销）。
    // 【PERF-FIX-1 对照开关】LUNATH_DL_LEGACY_FSYNC=1 时复现修复前的
    // worker 内阻塞式 fdatasync（仅用于 A/B 基准，生产路径恒为 false）。
    let legacy_blocking_fsync = std::env::var("LUNATH_DL_LEGACY_FSYNC").is_ok();

    // 标记我们是否真正抵达了段边界（写满了 [actual_start, effective_end]）。
    // 只有在 `write_len == 0`（预算耗尽）或 `write_len < bytes.len()`（截断本块
    // 命中边界）这两条 break 路径上才置为 true。若循环因 `None`（流被服务器
    // 干净地提前关闭，常见于大文件尾部的 CDN 故障）退出而此标志仍为 false，
    // 说明收到的字节少于请求的区间——必须返回 Err 触发 do_segment_with_retry
    // 的指数退避重试，而非把截断段当作成功（否则会留下内容空洞，仅被末尾的
    // 聚合检查 seg_total < effective_total_bytes 捕获，迫使整任务重启而非廉价
    // 的单段重试）。
    let mut boundary_reached = false;

    let mut body_started = Instant::now();
    loop {
        // 性能探针：本次「等网络 chunk」的起算时刻（select 分支里不能写 let）。
        let net_wait = Instant::now();
        let loop_started = net_wait;
        // 性能探针：上一轮循环体（含写盘/落库等全部开销）的耗时。
        crate::perf_probe::add_phase(
            crate::perf_probe::PhaseKind::Body,
            body_started.elapsed().as_micros() as u64,
        );
        body_started = Instant::now();
        tokio::select! {
            _ = cancel.cancelled() => {
                sink.flush().await?;
                // best-effort fdatasync：cancel 落库的偏移会被 resume 信任，掉电
                // 后页缓存丢失会致空洞。失败不掩盖 Cancelled（见 BUG-COORD-FSYNC）。
                // 直写 + 写穿模式下每次写完成即已落盘，sync_data 为空操作。
                let _ = sink.sync_data().await;
                update_seg_state(seg_states, seg_idx, seg_downloaded);
                let _ = db
                    .update_segment_progress_bounded(
                        task_id, seg_idx, seg_downloaded, seg_start, spawn_gen,
                    )
                    .await;
                return Err(DownloadError::Cancelled);
            }
            result = tokio::time::timeout(
                // 停滞容忍双档：普通流 5s（重连廉价，快速回收死连接）；吸收
                // 合并后的唯一生命线 60s（重连必被拒，对齐 aria2 --timeout）。
                if pinned_node {
                    PINNED_CHUNK_STALL_TIMEOUT
                } else if reconnect_hostile.load(Ordering::Relaxed) {
                    CHUNK_STALL_TIMEOUT_HOSTILE
                } else {
                    CHUNK_STALL_TIMEOUT
                },
                stream.next(),
            ) => {
                // Unwrap the timeout layer first.  If no chunk arrived within
                // CHUNK_STALL_TIMEOUT the TCP connection is likely dead — flush
                // partial progress and bubble up an error so do_segment_with_retry
                // can resume from a fresh connection.
                let chunk = match result {
                    Ok(c) => c,
                    Err(_) => {
                        if crate::perf_probe::enabled() {
                            let idle = last_chunk_at.elapsed().as_secs_f64();
                            let sample = crate::perf_probe::StallSample {
                                seg_index: seg_idx,
                                idle_secs: idle,
                                bytes_in_window: 0,
                            };
                            let line = sample.format();
                            log_info!("{line}");
                            crate::perf_probe::record_event(line);
                        }
                        sink.flush().await?;
                        update_seg_state(seg_states, seg_idx, seg_downloaded);
                        // 可恢复的停滞由协调器立即重派。这里不等待整盘 fdatasync：
                        // 多条流同时换路会一起排进刷盘队列，把一次换路放大成十秒级
                        // 全任务停顿。DB 只保留上一个已持久化水位，崩溃后最多重下
                        // 未落盘尾部。
                        let stall_secs = if pinned_node {
                            PINNED_CHUNK_STALL_TIMEOUT.as_secs()
                        } else if reconnect_hostile.load(Ordering::Relaxed) {
                            CHUNK_STALL_TIMEOUT_HOSTILE.as_secs()
                        } else {
                            CHUNK_STALL_TIMEOUT.as_secs()
                        };
                        return Err(DownloadError::Other(format!(
                            "segment {seg_idx} stalled: no data received for {stall_secs}s"
                        )));
                    }
                };
                match chunk {
                    Some(Ok(bytes)) => {
                        crate::perf_probe::add_chunk();
                        phase.net_us = phase.net_us.saturating_add(net_wait.elapsed().as_micros() as u64);
                        crate::perf_probe::add_phase(
                            crate::perf_probe::PhaseKind::Loop,
                            loop_started.elapsed().as_micros() as u64,
                        );
                        crate::perf_probe::add_phase(
                            crate::perf_probe::PhaseKind::Net,
                            net_wait.elapsed().as_micros() as u64,
                        );
                        last_chunk_at = Instant::now();
                        // --- Boundary check BEFORE writing ---
                        // Read the possibly-shrunk end_byte from shared state.
                        if let Ok(states) = seg_states.lock()
                            && let Some(s) = states.iter().find(|s| s.index == seg_idx) {
                                effective_end = s.end_byte;
                            }

                        // Calculate the write budget.
                        let current_pos = seg_start + seg_downloaded;
                        let budget = (effective_end - current_pos + 1).max(0) as usize;
                        let write_len = bytes.len().min(budget);

                        if write_len == 0 {
                            // Reached the (possibly shrunk) boundary — stop.
                            boundary_reached = true;
                            break;
                        }
                        if pinned_node {
                            pinned_slow_net = pinned_slow_net.saturating_add(net_wait.elapsed());
                            pinned_slow_bytes =
                                pinned_slow_bytes.saturating_add(write_len as u64);
                            if pinned_slow_net >= PINNED_SLOW_WINDOW {
                                let rate = pinned_slow_bytes as f64
                                    / pinned_slow_net.as_secs_f64();
                                let floor_bps = if pinned_slow_floor_bps.is_finite()
                                    && pinned_slow_floor_bps > 0.0
                                {
                                    pinned_slow_floor_bps
                                } else {
                                    PINNED_SLOW_FLOOR_FALLBACK_BPS
                                };
                                if rate < floor_bps {
                                    sink.flush().await?;
                                    update_seg_state(seg_states, seg_idx, seg_downloaded);
                                    // 同上：慢节点回收是热路径，只推进内存进度并立即换路；
                                    // 未 fsync 的字节不发布到恢复数据库。
                                    return Err(DownloadError::Other(format!(
                                        "segment {seg_idx} stalled: pinned node throughput {:.2}MB/s below floor",
                                        rate / 1_000_000.0
                                    )));
                                }
                                pinned_slow_net = Duration::ZERO;
                                pinned_slow_bytes = 0;
                            }
                        }

                        let write_slice = &bytes[..write_len];

                        // --- Speed limiter: write in sub-chunks as tokens allow ---
                        let mut offset = 0usize;
                        let write_started = Instant::now();
                        while offset < write_len {
                            let remaining = (write_len - offset) as u64;
                            let allowed = speed_limiter.consume(remaining).await;
                            let end = offset + allowed as usize;
                            if !discard_writes {
                                sink.write_all(&write_slice[offset..end]).await?;
                            }
                            offset = end;
                        }
                        let write_elapsed = write_started.elapsed();
                        phase.write_us = phase.write_us.saturating_add(write_elapsed.as_micros() as u64);
                        crate::perf_probe::add_phase(
                            crate::perf_probe::PhaseKind::Write,
                            write_elapsed.as_micros() as u64,
                        );
                        // 本地写盘停顿证据：单次 chunk 写入阻塞超过阈值即记事件，
                        // ramp tick 据此拒绝把吞吐下降归因于服务器（见 IO_STALL_THRESHOLD_MS）。
                        if write_elapsed.as_millis() >= IO_STALL_THRESHOLD_MS {
                            record_io_stall_event();
                        }

                        let len = write_len as i64;
                        seg_downloaded += len;
                        total_downloaded.fetch_add(len, Ordering::Relaxed);
                        seg_probe.add(write_len as u64);

                        // Only `downloaded_bytes` is written — `end_byte` is
                        // exclusively owned by the coordinator.
                        update_seg_state(seg_states, seg_idx, seg_downloaded);

                        // 边界截断：仅 flush 页缓存，DB 满段写统一走循环后完成路径
                        // （覆盖式 fdatasync → update_segment_progress_bounded），
                        // 避免「环内先写 DB、fsync 在 break 后」违反 BUG-COORD-FSYNC。
                        if write_len < bytes.len() {
                            boundary_reached = true;
                            sink.flush().await?;
                            break;
                        }


                        // --- DB persistence (periodic) ---
                        // 落库前必须保证偏移已 fdatasync 落盘：DB 记录的偏移是 resume
                        // 的信任来源，若只 flush（用户态→页缓存）就落库，掉电后该区间
                        // 在盘上仍是预分配的 0，resume 据 DB 跳过 → 永久空洞且骗过完整性
                        // 检查（BUG-COORD-FSYNC）。
                        //
                        // 但 fdatasync 刷的是【整个文件 inode】的脏页，与 fd 无关——64 段
                        // 各自每 3s fsync 是重复整盘刷写。改用 FileSyncGate 合并为全局每
                        // MIN_SYNC_GAP 至多一次 fdatasync，并仅把【已被某次 fsync 覆盖】的
                        // 偏移 durable_offset 写入 DB，严格保持上述不变式；未被覆盖的最新
                        // 快照暂存 pending_snap，待后续 fsync 覆盖后提交（滞后约一个周期）。
                        //
                        // 【PERF-FIX-1】fsync 已移出 worker 关键路径：worker 只把快照
                        // 【登记】给后台刷盘器（非阻塞），随即读取「已被 fsync 覆盖」的
                        // 已发布水位来推进 durable_offset。原先在这里 await fdatasync
                        // 会让 worker 停止读 socket（TCP 窗口耗尽 → 服务器停发），
                        // 且刷盘独占磁盘带宽 → 全部 worker 一起塌速。
                        // parts 模式：part 文件是临时文件，下载热路径【不做任何
                        // fdatasync / 后台刷盘登记 / 周期落库】。旧实现每 3s 给每个
                        // worker 的 part 登记一次后台 FlushFileBuffers，16 个文件被
                        // 串行刷盘，实测在 400–500MB 处把整机写盘和 16 条连接一起
                        // 冻住 6–30s（用户看到的"中段卡死 2~3 秒后骤降"）。分区进度
                        // 只在用户主动暂停/取消时统一 fsync + 落库（见收尾路径）；
                        // 崩溃恢复时 DB 进度保守，重下未确认部分，不会出现空洞。
                        // 单文件遗留模式仍沿用下面的 fsync 合并闸逻辑。
                        if !use_parts
                            && last_db_save.elapsed().as_secs() >= DB_SAVE_INTERVAL_SECS
                        {
                            // 直写模式：所有已提交块都经 FILE_FLAG_WRITE_THROUGH 由设备确认落盘，
                            // 不需要也不能在此 flush（会把未满块零填充封口，后续数据会错位）。
                            // durable 水位直接取「已确认字节」即可，零阻塞。
                            if sink.is_direct() {
                                let published = base_done
                                    + sink.durable_data_bytes().unwrap_or(0) as i64;
                                let prev_durable = durable_offset;
                                if published > durable_offset {
                                    durable_offset = published.min(seg_downloaded);
                                }
                                if durable_offset != prev_durable {
                                    durable_progress
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner())
                                        .insert(seg_idx, durable_offset);
                                }
                                last_db_save = Instant::now();
                                continue;
                            }
                            let flush_started = Instant::now();
                            sink.flush().await?;
                            let flush_elapsed = flush_started.elapsed();
                            phase.flush_us = phase.flush_us.saturating_add(flush_elapsed.as_micros() as u64);
                            crate::perf_probe::add_phase(
                                crate::perf_probe::PhaseKind::Flush,
                                flush_elapsed.as_micros() as u64,
                            );
                            // 本地写盘停顿证据（同写入路径）：flush 阻塞超过阈值
                            // 说明页缓存/写回已饱和，窗口吞吐下降不可归因于服务器。
                            if flush_elapsed.as_millis() >= IO_STALL_THRESHOLD_MS {
                                record_io_stall_event();
                            }
                            let snap = seg_downloaded;
                            let snap_t = Instant::now();
                            // 登记快照（非阻塞）→ 后台任务周期性 fsync 并发布水位。
                            let published = if legacy_blocking_fsync {
                                // 【PERF-FIX-1 对照开关】复现修复前的行为：
                                // worker 在写循环内直接 await 整盘 fdatasync。
                                // 仅用于 A/B 基准，生产路径恒为 false。
                                let buffered_file = sink
                                    .buffered_file()
                                    .ok_or_else(|| DownloadError::Other("buffered sink expected".into()))?;
                                let synced_start = sync_gate.sync_if_stale(buffered_file).await?;
                                if synced_start >= snap_t {
                                    snap
                                } else {
                                    durable_offset.min(snap)
                                }
                            } else {
                                sync_gate.register_snapshot(file_id, dest, snap_t, snap)
                            };
                            let prev_durable = durable_offset;
                            if published >= snap {
                                // 本次快照已被某次 fsync 覆盖 → 全部已持久化。
                                durable_offset = snap;
                                pending_snap = None;
                            } else {
                                // 尚未被覆盖：提交【已被覆盖】的那部分（可能是上一轮
                                // 挂起的快照），其余继续留作 pending_snap 待后续认领。
                                if let Some((off, _t)) = pending_snap
                                    && published >= off
                                {
                                    durable_offset = off;
                                }
                                // 水位单调推进：published 可能直接超过旧 durable。
                                if published > durable_offset {
                                    durable_offset = published;
                                }
                                pending_snap = Some((snap, snap_t));
                            }
                            // 仅在 durable 水位推进时写入汇聚表；coordinator 批量落库。
                            if durable_offset != prev_durable {
                                durable_progress
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .insert(seg_idx, durable_offset);
                            }
                            last_db_save = Instant::now();
                        }
                    }
                    Some(Err(e)) => {
                        sink.flush().await?;
                        update_seg_state(seg_states, seg_idx, seg_downloaded);
                        // 网络错误可低成本续传，绝不在错误回退路径同步等待 fsync。
                        return Err(DownloadError::Request(e));
                    }
                    None => break,
                }
            }
        }
    }

    // 段完成态落库前必须有覆盖式 fdatasync（BUG-COORD-FSYNC）：
    // coordinator 把 Completed 段视为永久完成、resume 时绝不重取——若此处不
    // 持久化，崩溃/掉电后会留下 "DB 完成但磁盘为 0" 的空洞且通过完整性检查。
    // 合并闸把尾部多段同时完成的 fsync 风暴收敛为少数几次整盘刷。
    // 放在下方 fadvise(DONTNEED) 之前，使已落盘的干净页可被安全丢弃。
    // 【PERF-FIX-2】覆盖式 fsync 走合并闸：完成者只登记快照并等待后台刷盘器
    // 覆盖，不再各自发起整盘 FlushFileBuffers。旧路径在收尾阶段产生 N 次首尾
    // 相接的整盘刷写，把链路满速的下载拖到 16.8MB/s（write 相位占 46%）——
    // 详见 SYNC_COALESCE_GAP_MS 的实测数据。
    let flush_started = Instant::now();
    sink.flush().await?;
    if flush_started.elapsed().as_millis() >= 150 {
        log_info!(
            "[dl-perf] seg{seg_idx} finish flush took {}ms",
            flush_started.elapsed().as_millis()
        );
    }
    // 完成路径的 flush 同样可能被写回饱和阻塞（BufWriter 落 OS 页缓存）。
    if flush_started.elapsed().as_millis() >= IO_STALL_THRESHOLD_MS {
        record_io_stall_event();
    }
    let snap_t = Instant::now();
    // PERF（v1.3.0）：段完成不再同步等待整盘 fdatasync。
    // 旧路径在 24/48 段同时完成时会串成一次整盘刷写，实测把所有 worker
    // 卡住 10 秒以上（速度归零，用户看到 153→0→恢复的过山车）。
    // 现在只登记「已进入页缓存」的快照，worker 立刻回池领下一段；
    // 真正的落盘由任务结束时的 finalize_file().sync_all() 统一完成。
    // 崩溃恢复只信任后台刷盘器发布过的 durable 水位（下方 DB 写只写到
    // 已发布水位），未覆盖的尾部重下，绝不会产生"DB 认为完成但盘上是 0"的空洞。
    // 这里连票据都不再登记：段完成若触发后台 fdatasync，磁盘写回会与 24 条
    // 连接抢带宽，仍会把 flush 卡住（实测 650MB 处停 8 秒）。周期落库
    // （30s）与任务结束的 sync_all 才是落盘点。
    let _ = snap_t;

    // --- Truncation / short-read detection ---------------------------------
    // 若循环并非因抵达段边界而退出（boundary_reached == false），且未被取消，
    // 则唯一的退出途径是 `None`（流被干净地提前关闭）。此时若仍未写满目标
    // 区间，说明服务器在没有错误帧的情况下截断了响应体——这是大文件尾部
    // 常见的 CDN 故障模式，会被 206 状态码与无错误的流结束所掩盖。
    //
    // 重新读取共享状态里可能已被 split 收窄的 end_byte：若 split 恰好把边界
    // 收窄到我们停下的位置，本段实际已完成，不应误报截断。
    if !boundary_reached && !cancel.is_cancelled() {
        if let Ok(states) = seg_states.lock()
            && let Some(s) = states.iter().find(|s| s.index == seg_idx)
        {
            effective_end = s.end_byte;
        }
        let next_pos = seg_start + seg_downloaded;
        if next_pos <= effective_end {
            // 先把未满块（直写：零填充到块边界）与在飞写落定：服务器提前断流
            // 也是可恢复错误，已收到的 next_pos 字节必须真实在盘上，续传才安全。
            sink.flush().await?;
            if sink.is_direct() {
                // 直写 + 写穿：flush 完成即全部已确认落盘。
                durable_offset = seg_downloaded;
            }
            // 已写到磁盘的部分进度已通过 update_seg_state / update_segment_progress
            // 在循环内持久化（见 DB_SAVE_INTERVAL_SECS 分支）。这里仅补一次落库，
            // 确保 do_segment_with_retry 以 seg_start + downloaded_bytes 续传本段，
            // 而非从头重下，也不污染 total_downloaded 计数。
            update_seg_state(seg_states, seg_idx, seg_downloaded);
            // 仅已由后台合并刷盘器确认覆盖的水位可进入恢复数据库；其余字节
            // 留在内存进度里，由重试或任务收尾统一持久化。
            if durable_offset > 0 {
                let _ = db
                    .update_segment_progress_bounded(
                        task_id,
                        seg_idx,
                        durable_offset.min(seg_downloaded),
                        seg_start,
                        spawn_gen,
                    )
                    .await;
            }
            return Err(DownloadError::Other(format!(
                "segment {} truncated: received {} bytes, expected {} (server closed stream early)",
                seg_idx,
                next_pos - actual_start,
                effective_end - actual_start + 1
            )));
        }
    }

    // Linux: posix_fadvise(FADV_DONTNEED) 通知内核释放已完成段的页缓存，
    // 防止大文件下载过程中页缓存无限增长占满内存。
    // 参考 aria2 的 readDataDropCache() 策略。
    // posix_fadvise 仅为内核提供提示，不阻塞，无需 spawn_blocking。
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::io::AsRawFd;
        if let Some(buffered_file) = sink.buffered_file() {
            let fd = buffered_file.as_raw_fd();
            unsafe {
                libc::posix_fadvise(
                    fd,
                    seg_start as libc::off_t,
                    seg_downloaded as libc::off_t,
                    libc::POSIX_FADV_DONTNEED,
                );
            }
        }
    }

    update_seg_state(seg_states, seg_idx, seg_downloaded);
    // 只落「已确认持久化」的水位；未覆盖的字节不进 DB。
    // - 缓冲写：只信任后台合并刷盘器已 fsync 覆盖的水位（sync_gate）。
    // - 直写 + 写穿：每次写由设备确认后返回，durable_data_bytes 即已落盘字节。
    // 正常完成时 finalize_file 会 sync_all + rename；异常中断时 DB 水位
    // 落后于文件，resume 会重下尾部，不会跳过。
    let durable = if let Some(written) = sink.durable_data_bytes() {
        (base_done + written as i64).min(seg_downloaded)
    } else {
        let published = sync_gate.published_offset(file_id);
        seg_downloaded.min(published.max(0))
    };
    if durable > 0 {
        let _ = db
            .update_segment_progress_bounded(task_id, seg_idx, durable, seg_start, spawn_gen)
            .await;
    }
    // 性能探针：本段相位耗时汇总（诊断用）。
    let _ = crate::perf_probe::record_phase(&phase, &format!("seg{seg_idx}"));

    Ok(seg_downloaded)
}

/// Update a single segment's `downloaded_bytes` in the shared visualization state.
///
/// **Ownership contract for `seg_states[i]`** (Single-Writer Principle):
///
/// | Field             | Writer                         | Reader                    |
/// |-------------------|--------------------------------|---------------------------|
/// | `downloaded_bytes`| **worker** (this function)     | coordinator (`sync_downloaded_from_shared`) |
/// | `end_byte`        | **coordinator** (`rebuild_seg_states` after split) | worker (boundary check) |
/// | `start_byte`      | coordinator (immutable post-split) | worker / UI               |
/// | `index`           | coordinator (immutable post-split) | worker / UI               |
///
/// Historically this function also wrote `end_byte` using the worker's locally
/// cached `effective_end`, which races with `rebuild_seg_states`: if the
/// coordinator shrinks `end_byte` to trigger a split between the worker
/// reading `effective_end` and writing it back, the worker would clobber the
/// new boundary, miss the split, and continue downloading into the child
/// segment's range — defeating the entire dynamic-split mechanism.
fn update_seg_state(
    seg_states: &Arc<StdMutex<Vec<SegmentProgressInfo>>>,
    seg_idx: i32,
    downloaded_bytes: i64,
) {
    if let Ok(mut states) = seg_states.lock()
        && let Some(s) = states.iter_mut().find(|s| s.index == seg_idx)
    {
        s.downloaded_bytes = downloaded_bytes;
        // Intentionally do NOT touch `end_byte` — it is owned by the
        // coordinator (see `rebuild_seg_states`).
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::{
        FileSyncGate, FreezeState, HINT_UNCAP_MAX, LiveSegment, MAX_SEGMENTS, MIN_SPLIT_BYTES,
        MIN_SYNC_GAP, RAMP_SOFT_PROBE_COOLDOWN_TICKS, RAMP_SOFT_PROBE_MAX_ATTEMPTS,
        RAMP_SOFT_PROBE_TASK_BUDGET, RampVerdict, SegState, TAIL_MIN_SPLIT_BYTES, all_done,
        beneficial_hint_scale, build_fresh_segments, build_seg_state_vec,
        check_cross_segment_validators, conn_cap_cache, layout_block_aligned,
        domain_conn_hint, dynamic_min_split_bytes, extract_host, find_next_pending_only,
        find_next_work, fixed_tail_rescue_min_split, freeze_verdict_next_state,
        has_other_in_flight, hint_uncap_ceiling, initial_allowed_workers, is_single_conn_domain,
        is_tail, merge_part_files, part_file_for, parts_dir_for, ramp_verdict, rebuild_seg_states,
        record_domain_conn_cap, record_domain_conn_hint, should_expand, should_shrink,
        soft_probe_eval_transition, soft_probe_ready,
        sustained_shrink_next_state, try_proactive_split, try_split_largest, validate_coverage,
    };
    use crate::downloader::{DownloadError, SegmentProgressInfo, is_server_rejection};
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex as StdMutex};

    fn make_seg(index: i32, start: i64, end: i64, downloaded: i64, state: SegState) -> LiveSegment {
        LiveSegment {
            index,
            start_byte: start,
            end_byte: end,
            downloaded_bytes: downloaded,
            state,
        }
    }

    #[tokio::test]
    async fn part_files_merge_in_range_order_and_clean_the_directory() {
        let dir = std::env::temp_dir().join(format!(
            "nx-parts-merge-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let dest = dir.join("payload.bin.fdownloading");
        std::fs::create_dir_all(parts_dir_for(&dest)).unwrap();
        // Deliberately insert in non-range order; merge must sort by start_byte.
        std::fs::write(part_file_for(&dest, 2), b"ijkl").unwrap();
        std::fs::write(part_file_for(&dest, 0), b"abcd").unwrap();
        std::fs::write(part_file_for(&dest, 1), b"efgh").unwrap();
        let mut segs = BTreeMap::new();
        segs.insert(2, make_seg(2, 8, 11, 4, SegState::Completed));
        segs.insert(0, make_seg(0, 0, 3, 4, SegState::Completed));
        segs.insert(1, make_seg(1, 4, 7, 4, SegState::Completed));
        merge_part_files(&dest, &segs, 12).await.unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"abcdefghijkl");
        assert!(!parts_dir_for(&dest).exists());
        assert_eq!(
            part_file_for(std::path::Path::new("x.fdownloading"), 7),
            std::path::PathBuf::from("x.fdownloading.parts").join("7.part")
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn fixed_tail_rescue_only_splits_late_outliers() {
        let normal = 8 * 1024 * 1024;
        let total = 1_000 * 1024 * 1024;
        let mut segs = BTreeMap::new();
        segs.insert(0, make_seg(0, 0, 12 * 1024 * 1024 - 1, 0, SegState::Active));
        segs.insert(
            1,
            make_seg(
                1,
                12 * 1024 * 1024,
                14 * 1024 * 1024 - 1,
                0,
                SegState::Active,
            ),
        );
        assert_eq!(
            fixed_tail_rescue_min_split(&segs, total * 15 / 100, total, normal),
            2 * 1024 * 1024
        );
        assert_eq!(
            fixed_tail_rescue_min_split(&segs, total * 21 / 100, total, normal),
            normal
        );
        segs.insert(
            2,
            make_seg(
                2,
                14 * 1024 * 1024,
                25 * 1024 * 1024 - 1,
                0,
                SegState::Active,
            ),
        );
        assert_eq!(
            fixed_tail_rescue_min_split(&segs, total * 15 / 100, total, normal),
            normal
        );
        segs.insert(
            3,
            make_seg(
                3,
                25 * 1024 * 1024,
                26 * 1024 * 1024 - 1,
                0,
                SegState::Active,
            ),
        );
        assert_eq!(
            fixed_tail_rescue_min_split(&segs, total * 15 / 100, total, 1024),
            1024
        );
    }

    #[test]
    fn find_work_uses_tail_rescue_for_one_lagging_connection() {
        let mut segs = BTreeMap::new();
        segs.insert(0, make_seg(0, 0, 12 * 1024 * 1024 - 1, 0, SegState::Active));
        segs.insert(
            1,
            make_seg(
                1,
                12 * 1024 * 1024,
                14 * 1024 * 1024 - 1,
                0,
                SegState::Active,
            ),
        );
        let min_split = fixed_tail_rescue_min_split(
            &segs,
            14 * 1024 * 1024,
            1_000 * 1024 * 1024,
            8 * 1024 * 1024,
        );
        assert_eq!(min_split, 2 * 1024 * 1024);
        let mut next_index = 2;
        let work = find_next_work(
            &mut segs,
            &mut next_index,
            1_000 * 1024 * 1024,
            min_split,
            MAX_SEGMENTS as usize,
            true,
        )
        .expect("the lagging large segment should be split");
        assert_eq!(work.split_parent, Some(0));
        assert_eq!(validate_coverage(&segs, 14 * 1024 * 1024), Ok(()));
    }

    // -----------------------------------------------------------------------
    // ramp_verdict（扩容评估三档判定）
    // -----------------------------------------------------------------------

    /// 扩容后吞吐显著提升 → 继续扩容。
    #[test]
    fn ramp_verdict_improved_on_clear_gain() {
        assert_eq!(
            ramp_verdict(10_000_000.0, 18_000_000.0),
            RampVerdict::Improved
        );
    }

    /// 增益不足（<= 前值 × 1.02，v1.2.0 提速阈值）→ 冻结；含持平与轻微下降。
    #[test]
    fn ramp_verdict_freeze_on_marginal_change() {
        assert_eq!(
            ramp_verdict(10_000_000.0, 10_000_000.0),
            RampVerdict::Freeze
        );
        assert_eq!(
            ramp_verdict(10_000_000.0, 10_100_000.0),
            RampVerdict::Freeze
        );
        assert_eq!(ramp_verdict(10_000_000.0, 8_000_000.0), RampVerdict::Freeze);
    }

    /// 吞吐腰斩以下 → 崩塌回滚（惩罚型限速，实测 59 MB/s -> 2 MB/s 场景）。
    #[test]
    fn ramp_verdict_collapse_on_throughput_cliff() {
        assert_eq!(
            ramp_verdict(59_109_230.0, 2_095_233.0),
            RampVerdict::Collapse
        );
    }

    /// 恰在崩塌线上（等于 前值 × COLLAPSE_FACTOR）判 Freeze——回滚只留给明确信号。
    /// LunathBox 偏差：COLLAPSE_FACTOR 由 0.5 收紧为 0.65，边界值随之移动；
    /// 断言改为以常量为基准的相对表达，避免再与具体数值耦合。
    #[test]
    fn ramp_verdict_boundary_is_freeze() {
        let pre = 10_000_000.0;
        let collapse_factor = super::RAMP_COLLAPSE_FACTOR;
        assert_eq!(
            ramp_verdict(pre, pre * collapse_factor),
            RampVerdict::Freeze
        );
        // 略低于崩塌线 → Collapse（温和比例掐流也应回滚）
        assert_eq!(
            ramp_verdict(pre, pre * (collapse_factor - 0.05)),
            RampVerdict::Collapse
        );
    }

    /// 前后同为 0（服务器停滞）→ Freeze，绝不对停滞服务器继续扩容。
    #[test]
    fn ramp_verdict_zero_throughput_freezes() {
        assert_eq!(ramp_verdict(0.0, 0.0), RampVerdict::Freeze);
    }

    // -----------------------------------------------------------------------
    // is_tail / should_shrink / should_expand（尾部自适应门控）
    // -----------------------------------------------------------------------

    const MB: i64 = 1024 * 1024;

    /// 大文件尾部场景：5.6GB @cap16，剩余 15MB → 尾部（abs 15<32MB ∧ rel 15<112MB）。
    #[test]
    fn is_tail_true_at_large_file_tail() {
        assert!(is_tail(15 * MB, 16, 5600 * MB));
    }

    /// 双阈值 AND：小/中文件中段不得判尾部，否则其真实惩罚检测会被整程禁用。
    /// 50MB@cap64，剩余 40MB：abs(40<128MB)✓ 但 rel(40 < 50/50=1MB)✗ → 非尾部。
    #[test]
    fn is_tail_false_for_small_file_midway() {
        assert!(!is_tail(40 * MB, 64, 50 * MB));
    }

    /// 巨型文件远未工作饥饿不得判尾部：100GB@cap16，剩余 2GB，abs(2GB<32MB)✗。
    #[test]
    fn is_tail_false_for_huge_file_far_from_end() {
        assert!(!is_tail(2048 * MB, 16, 102_400 * MB));
    }

    /// cap==1 的 no-op 由下游 allowed>1 / allowed<cap 守卫保证，非 is_tail 恒真：
    /// is_tail(x,1,_) 仅在 remaining 同时 <2MB 且 <total/50 时为真。
    #[test]
    fn is_tail_cap_one_is_not_always_true() {
        assert!(is_tail(512 * 1024, 1, 50 * MB));
        assert!(!is_tail(3 * MB, 1, 50 * MB));
    }

    /// 绝对阈值用严格 <：恰等于 cap×MIN_SPLIT 判非尾部，减 1 才入尾部。
    /// 阈值以常量表达，MIN_SPLIT_BYTES 调整（2MB → 1MB）后本测试自动跟随。
    #[test]
    fn is_tail_absolute_boundary_excludes_equal() {
        let abs_threshold = 16 * MIN_SPLIT_BYTES;
        assert!(!is_tail(abs_threshold, 16, 5600 * MB));
        assert!(is_tail(abs_threshold - 1, 16, 5600 * MB));
    }

    /// 中段真实惩罚（59MB/s→2MB/s、已到 cap、alive==allowed）仍应收缩。
    #[test]
    fn should_shrink_true_on_midway_penalty() {
        assert!(should_shrink(
            2_000_000.0,
            59_000_000.0,
            16,
            16,
            16,
            true,
            false
        ));
    }

    /// 扩容评估期内不收缩（留给扩容前后的直接对照，避免误判）。
    #[test]
    fn should_shrink_false_while_awaiting_eval() {
        assert!(!should_shrink(
            2_000_000.0,
            59_000_000.0,
            16,
            16,
            16,
            true,
            true
        ));
    }

    /// 未冻结且未到顶 → 收缩前置条件不满足。
    #[test]
    fn should_shrink_false_when_not_frozen_and_below_cap() {
        assert!(!should_shrink(
            2_000_000.0,
            59_000_000.0,
            8,
            16,
            8,
            false,
            false
        ));
    }

    /// alive != allowed（尾声退休 / 收缩过渡期）不收缩。
    #[test]
    fn should_shrink_false_when_alive_ne_allowed() {
        assert!(!should_shrink(
            2_000_000.0,
            59_000_000.0,
            16,
            16,
            8,
            true,
            false
        ));
    }

    /// allowed==1 到达下限不再收缩。
    #[test]
    fn should_shrink_false_at_min_allowed() {
        assert!(!should_shrink(
            2_000_000.0,
            59_000_000.0,
            1,
            1,
            1,
            true,
            false
        ));
    }

    /// 正常可扩：未冻结、无连接敏感、额度用满、未达上限、本窗口未收缩。
    #[test]
    fn should_expand_true_when_healthy() {
        assert!(should_expand(false, false, 8, 8, 16, false));
    }

    /// 本窗口发生过收缩 → 禁止同窗口 re-expand（根治震荡）。
    #[test]
    fn should_expand_false_after_shrink_same_tick() {
        assert!(!should_expand(false, false, 16, 8, 16, true));
    }

    /// 已冻结 / 连接敏感 / 已达上限 均不扩容。
    #[test]
    fn should_expand_false_on_guards() {
        assert!(!should_expand(true, false, 8, 8, 16, false));
        assert!(!should_expand(false, true, 8, 8, 16, false));
        assert!(!should_expand(false, false, 16, 16, 16, false));
    }

    // -----------------------------------------------------------------------
    // is_http_400（配额型端点连接级拒绝分类）
    // -----------------------------------------------------------------------

    /// 构造带指定 HTTP 状态码的 DownloadError::Request（与 downloader.rs 测试
    /// 的同名辅助一致：从合成响应调用 error_for_status 得到真实 reqwest::Error）。
    fn make_status_error(status: u16) -> DownloadError {
        let http_resp = ::reqwest::Response::from(
            ::http::Response::builder()
                .status(status)
                .body("")
                .unwrap_or_else(|_| {
                    panic!("failed to build http::Response with status {}", status)
                }),
        );
        let err = http_resp.error_for_status().unwrap_err();
        DownloadError::Request(err)
    }

    #[test]
    fn http_400_detected() {
        assert!(super::is_http_400(&make_status_error(400)));
    }

    #[test]
    fn http_400_is_not_server_rejection() {
        // 分类必须与 403/429 区分：400 走连接级拒绝降级（需同 generation
        // 其它在途请求佐证），但绝不写入域名连接数缓存。
        assert!(!is_server_rejection(&make_status_error(400)));
    }

    #[test]
    fn http_400_ignores_other_statuses() {
        assert!(!super::is_http_400(&make_status_error(403)));
        assert!(!super::is_http_400(&make_status_error(404)));
        assert!(!super::is_http_400(&make_status_error(500)));
    }

    #[test]
    fn http_400_ignores_non_request_errors() {
        assert!(!super::is_http_400(&DownloadError::Other(
            "400".to_string()
        )));
    }

    // -----------------------------------------------------------------------
    // check_cross_segment_validators（hint 模式跨段版本一致性 latch）
    // -----------------------------------------------------------------------

    #[test]
    fn cross_segment_validators_latch_first_then_accept_same() {
        let latch = StdMutex::new(None);
        // 第一个 206：建立基线。
        assert!(check_cross_segment_validators(&latch, "\"e1\"", "Mon, 01 Jan 2024").is_ok());
        // 后续段同版本：通过。
        assert!(check_cross_segment_validators(&latch, "\"e1\"", "Mon, 01 Jan 2024").is_ok());
    }

    #[test]
    fn cross_segment_validators_detect_etag_drift() {
        let latch = StdMutex::new(None);
        assert!(check_cross_segment_validators(&latch, "\"e1\"", "").is_ok());
        // 文件中途被替换：ETag 漂移必须报错（否则拼出新旧混合的损坏文件）。
        let err = check_cross_segment_validators(&latch, "\"e2\"", "");
        assert_eq!(err, Err(("\"e1\"".to_string(), String::new())));
    }

    #[test]
    fn cross_segment_validators_detect_last_modified_drift() {
        let latch = StdMutex::new(None);
        assert!(check_cross_segment_validators(&latch, "", "Mon, 01 Jan 2024").is_ok());
        let err = check_cross_segment_validators(&latch, "", "Tue, 02 Jan 2024");
        assert_eq!(err, Err((String::new(), "Mon, 01 Jan 2024".to_string())));
    }

    #[test]
    fn cross_segment_validators_tolerate_stripped_headers() {
        // CDN 在 206 上剥离 validator：基线为空串 → 永不比较（缺失容忍，
        // 与 probe 路径策略一致）。
        let latch = StdMutex::new(None);
        assert!(check_cross_segment_validators(&latch, "", "").is_ok());
        assert!(check_cross_segment_validators(&latch, "\"e9\"", "any").is_ok());
        // 反向：基线有值、响应剥离 → 同样容忍。
        let latch2 = StdMutex::new(None);
        assert!(check_cross_segment_validators(&latch2, "\"e1\"", "lm1").is_ok());
        assert!(check_cross_segment_validators(&latch2, "", "").is_ok());
    }

    // -----------------------------------------------------------------------
    // rebuild_seg_states (F044: single-writer contract for downloaded_bytes)
    // -----------------------------------------------------------------------

    // rebuild_seg_states 必须保留 worker 在 seg_states 里维护的 downloaded_bytes，
    // 而不是用 coordinator 内存映射里可能陈旧的值覆盖之。否则会回退活跃段进度、
    // 让 UI 短暂倒退，并向 try_split_largest 喂入过期的 split point。
    #[test]
    fn rebuild_preserves_worker_downloaded_bytes() {
        let mut segs = BTreeMap::new();
        // coordinator 映射里的 downloaded_bytes 是陈旧的低值（100）。
        segs.insert(0, make_seg(0, 0, 999, 100, SegState::Active));

        // 共享状态里 worker 已推进到更高的值（700）。
        let seg_states: Arc<StdMutex<Vec<SegmentProgressInfo>>> =
            Arc::new(StdMutex::new(vec![SegmentProgressInfo {
                index: 0,
                start_byte: 0,
                end_byte: 999,
                downloaded_bytes: 700,
            }]));

        rebuild_seg_states(&segs, &seg_states);

        let states = seg_states.lock().expect("lock not poisoned");
        let s0 = states.iter().find(|s| s.index == 0).expect("seg 0 exists");
        assert_eq!(
            s0.downloaded_bytes, 700,
            "rebuild 必须保留 worker 的较高进度，而非覆盖为 coordinator 的陈旧值"
        );
    }

    // 新生 split 子段（不在旧 seg_states 快照里）应保留来自映射的 downloaded_bytes，
    // 同时父段已存在的进度仍被保留。
    #[test]
    fn rebuild_keeps_new_split_child_and_preserves_parent() {
        let mut segs = BTreeMap::new();
        // 父段 0 被 split：end_byte 收窄到 499；映射里其 downloaded 为陈旧 100。
        segs.insert(0, make_seg(0, 0, 499, 100, SegState::Active));
        // split 出的新子段 1，downloaded_bytes 来自映射（0）。
        segs.insert(1, make_seg(1, 500, 999, 0, SegState::Pending));

        // 旧快照只有父段 0，且 worker 进度已到 300（高于映射）。
        let seg_states: Arc<StdMutex<Vec<SegmentProgressInfo>>> =
            Arc::new(StdMutex::new(vec![SegmentProgressInfo {
                index: 0,
                start_byte: 0,
                end_byte: 999,
                downloaded_bytes: 300,
            }]));

        rebuild_seg_states(&segs, &seg_states);

        let states = seg_states.lock().expect("lock not poisoned");
        let s0 = states.iter().find(|s| s.index == 0).expect("seg 0 exists");
        let s1 = states.iter().find(|s| s.index == 1).expect("seg 1 exists");
        // 父段保留 worker 进度（300），但 end_byte 取映射里收窄后的新值（499）。
        assert_eq!(s0.downloaded_bytes, 300, "父段进度应被保留");
        assert_eq!(s0.end_byte, 499, "父段 end_byte 应反映 split 收窄");
        // 新子段不在旧快照里，downloaded_bytes 取映射值（0）。
        assert_eq!(s1.downloaded_bytes, 0, "新 split 子段进度取映射值");
        assert_eq!(s1.start_byte, 500);
        assert_eq!(s1.end_byte, 999);
    }

    // build_seg_state_vec 自身仍按 map 原样构建（不涉及保留逻辑），作为基线对照。
    #[test]
    fn build_seg_state_vec_mirrors_map() {
        let mut segs = BTreeMap::new();
        segs.insert(0, make_seg(0, 0, 499, 250, SegState::Active));
        segs.insert(1, make_seg(1, 500, 999, 0, SegState::Pending));
        let v = build_seg_state_vec(&segs);
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].downloaded_bytes, 250);
        assert_eq!(v[1].downloaded_bytes, 0);
    }

    // -----------------------------------------------------------------------
    // validate_coverage
    // -----------------------------------------------------------------------

    #[test]
    fn coverage_valid_single_segment() {
        let mut segs = BTreeMap::new();
        segs.insert(0, make_seg(0, 0, 999, 0, SegState::Active));
        assert!(validate_coverage(&segs, 1000).is_ok());
    }

    #[test]
    fn coverage_valid_multi_segment() {
        let mut segs = BTreeMap::new();
        segs.insert(0, make_seg(0, 0, 499, 500, SegState::Completed));
        segs.insert(1, make_seg(1, 500, 999, 0, SegState::Active));
        assert!(validate_coverage(&segs, 1000).is_ok());
    }

    #[test]
    fn coverage_gap_detected() {
        let mut segs = BTreeMap::new();
        segs.insert(0, make_seg(0, 0, 499, 0, SegState::Active));
        // Gap: 500 is missing
        segs.insert(1, make_seg(1, 501, 999, 0, SegState::Active));
        assert!(validate_coverage(&segs, 1000).is_err());
    }

    #[test]
    fn coverage_overlap_detected() {
        let mut segs = BTreeMap::new();
        segs.insert(0, make_seg(0, 0, 500, 0, SegState::Active));
        // Overlap: both cover byte 500
        segs.insert(1, make_seg(1, 500, 999, 0, SegState::Active));
        assert!(validate_coverage(&segs, 1000).is_err());
    }

    #[test]
    fn coverage_wrong_start() {
        let mut segs = BTreeMap::new();
        segs.insert(0, make_seg(0, 1, 999, 0, SegState::Active));
        assert!(validate_coverage(&segs, 1000).is_err());
    }

    #[test]
    fn coverage_wrong_end() {
        let mut segs = BTreeMap::new();
        segs.insert(0, make_seg(0, 0, 998, 0, SegState::Active));
        assert!(validate_coverage(&segs, 1000).is_err());
    }

    #[test]
    fn coverage_empty_segments() {
        let segs = BTreeMap::new();
        assert!(validate_coverage(&segs, 1000).is_err());
    }

    // -----------------------------------------------------------------------
    // try_split_largest
    // -----------------------------------------------------------------------

    #[test]
    fn split_largest_basic() {
        let mut segs = BTreeMap::new();
        // Segment 0: 0..99MB, downloaded 10MB — remaining 90MB
        segs.insert(
            0,
            make_seg(0, 0, 100_000_000 - 1, 10_000_000, SegState::Active),
        );
        // Segment 1: 100MB..199MB, downloaded 50MB — remaining 50MB
        segs.insert(
            1,
            make_seg(
                1,
                100_000_000,
                200_000_000 - 1,
                50_000_000,
                SegState::Active,
            ),
        );

        let mut next_idx = 2;
        let result = try_split_largest(
            &mut segs,
            &mut next_idx,
            MIN_SPLIT_BYTES,
            MAX_SEGMENTS as usize,
        );
        assert!(result.is_some(), "should split the largest segment");

        let next = result.expect("already checked");
        assert_eq!(
            next.assignment.seg_index, 2,
            "new segment index should be 2"
        );
        assert_eq!(next_idx, 3);
        assert_eq!(next.split_parent, Some(0), "parent should be segment 0");

        // Original segment 0 should have a smaller end_byte now.
        let orig = segs.get(&0).expect("segment 0 exists");
        assert!(
            orig.end_byte < 100_000_000 - 1,
            "segment 0 should be shrunk"
        );

        // New segment should cover the upper half.
        let new_seg = segs.get(&2).expect("segment 2 exists");
        assert_eq!(new_seg.end_byte, 100_000_000 - 1);
        assert_eq!(new_seg.start_byte, next.assignment.seg_start);

        // Coverage must remain valid.
        assert!(
            validate_coverage(&segs, 200_000_000).is_ok(),
            "coverage must be valid after split"
        );
    }

    #[test]
    fn split_no_split_when_too_small() {
        let mut segs = BTreeMap::new();
        // 段总大小恰比 MIN_SPLIT_BYTES 小 1 字节 —— 低于拆分阈值。
        // 用常量表达，MIN_SPLIT_BYTES 调整后本测试自动跟随。
        segs.insert(0, make_seg(0, 0, MIN_SPLIT_BYTES - 2, 0, SegState::Active));

        let mut next_idx = 1;
        let result = try_split_largest(
            &mut segs,
            &mut next_idx,
            MIN_SPLIT_BYTES,
            MAX_SEGMENTS as usize,
        );
        assert!(result.is_none(), "should not split small segments");
    }

    #[test]
    fn split_respects_max_segments() {
        let mut segs = BTreeMap::new();
        for i in 0..MAX_SEGMENTS {
            segs.insert(
                i,
                make_seg(
                    i,
                    i as i64 * 10_000_000,
                    (i as i64 + 1) * 10_000_000 - 1,
                    0,
                    SegState::Active,
                ),
            );
        }
        let mut next_idx = MAX_SEGMENTS;
        let result = try_split_largest(
            &mut segs,
            &mut next_idx,
            MIN_SPLIT_BYTES,
            MAX_SEGMENTS as usize,
        );
        assert!(result.is_none(), "should not exceed MAX_SEGMENTS");
    }

    /// After Fix 1: completed segments do not count toward MAX_SEGMENTS.
    /// 63 Completed + 1 Active of 10 MB should allow a split because
    /// active_or_pending = 1 < MAX_SEGMENTS = 64.
    #[test]
    fn split_allowed_when_completed_segments_free_slots() {
        let total_bytes: i64 = 10_000_000;
        let mut segs = BTreeMap::new();
        // 63 completed segments (minimal placeholder ranges).
        for i in 0..(MAX_SEGMENTS - 1) {
            segs.insert(i, make_seg(i, i as i64, i as i64, 1, SegState::Completed));
        }
        // 1 active segment with 10 MB remaining (well above MIN_SPLIT_BYTES).
        segs.insert(
            MAX_SEGMENTS - 1,
            make_seg(MAX_SEGMENTS - 1, 0, total_bytes - 1, 0, SegState::Active),
        );
        let mut next_idx = MAX_SEGMENTS;

        // With old code: segments.len() == 64 → None (workers retired).
        // With fix: active_or_pending == 1 < 64 → should split successfully.
        let result = try_split_largest(
            &mut segs,
            &mut next_idx,
            MIN_SPLIT_BYTES,
            MAX_SEGMENTS as usize,
        );
        assert!(
            result.is_some(),
            "completed segments must not prevent splits of the remaining active segment"
        );
        // next_idx must have been incremented, confirming a new segment was created.
        assert_eq!(
            next_idx,
            MAX_SEGMENTS + 1,
            "next_idx must advance after a successful split"
        );
        // The new segment must exist in the map.
        assert!(
            segs.contains_key(&MAX_SEGMENTS),
            "new segment must be inserted into the map"
        );
        // Note: validate_coverage is intentionally omitted here because the 63
        // Completed placeholder segments use non-contiguous byte ranges (they are
        // stand-ins for "historically finished" slots, not a valid byte layout).
        // The purpose of this test is solely to verify that the active_or_pending
        // count check allows the split; byte-range integrity is covered by the
        // split_consecutive_splits_maintain_coverage and split_largest_basic tests.
    }

    /// MAX_SEGMENTS still limits truly concurrent connections:
    /// when 64 Active/Pending segments exist, no further split is allowed.
    #[test]
    fn split_blocked_when_max_active_segments_reached() {
        let mut segs = BTreeMap::new();
        for i in 0..MAX_SEGMENTS {
            segs.insert(
                i,
                make_seg(
                    i,
                    i as i64 * 1000,
                    i as i64 * 1000 + 999,
                    0,
                    SegState::Active,
                ),
            );
        }
        let mut next_idx = MAX_SEGMENTS;

        // active_or_pending == 64 >= MAX_SEGMENTS → must still return None.
        let result = try_split_largest(
            &mut segs,
            &mut next_idx,
            MIN_SPLIT_BYTES,
            MAX_SEGMENTS as usize,
        );
        assert!(
            result.is_none(),
            "must not exceed MAX_SEGMENTS active connections"
        );
    }

    #[test]
    fn split_consecutive_splits_maintain_coverage() {
        let total_bytes: i64 = 200_000_000;
        let mut segs = BTreeMap::new();
        segs.insert(0, make_seg(0, 0, total_bytes - 1, 0, SegState::Active));

        let mut next_idx = 1;

        // Perform multiple consecutive splits.
        for _ in 0..5 {
            let result = try_split_largest(
                &mut segs,
                &mut next_idx,
                MIN_SPLIT_BYTES,
                MAX_SEGMENTS as usize,
            );
            assert!(result.is_some(), "should be able to split");
            assert!(
                validate_coverage(&segs, total_bytes).is_ok(),
                "coverage must remain valid after each split"
            );
        }

        // All segments should cover exactly [0, total_bytes-1].
        let total_coverage: i64 = segs.values().map(|s| s.size()).sum();
        assert_eq!(total_coverage, total_bytes);
    }

    #[test]
    fn split_with_progress_uses_correct_midpoint() {
        let total_bytes: i64 = 100_000_000;
        let mut segs = BTreeMap::new();
        // Segment at 70% progress — remaining 30MB.
        segs.insert(
            0,
            make_seg(0, 0, total_bytes - 1, 70_000_000, SegState::Active),
        );

        let mut next_idx = 1;
        let result = try_split_largest(
            &mut segs,
            &mut next_idx,
            MIN_SPLIT_BYTES,
            MAX_SEGMENTS as usize,
        );
        assert!(result.is_some());

        let next = result.expect("checked");
        // Split should be near the midpoint of remaining [70_000_000, 99_999_999].
        // remaining = 30_000_000, midpoint = 85_000_000。
        // Windows 对齐布局（直写模式）下切分点向上对齐到 1 MB 块边界：
        // 85_000_000 -> 85_983_232 (= 82 * 1_048_576)。
        #[cfg(windows)]
        let expected_split = 85_983_232i64;
        #[cfg(not(windows))]
        let expected_split = 85_000_000i64;
        assert_eq!(next.assignment.seg_start, expected_split);
        assert_eq!(next.assignment.seg_end, 99_999_999);
        // 对齐后父段终点 + 1 仍是块整数倍（85_983_232 = 82 MB），子段终点 + 1 == 总长。
        #[cfg(windows)]
        assert_eq!(expected_split % crate::direct_io::DIRECT_BLOCK_I64, 0);

        let orig = segs.get(&0).expect("exists");
        assert_eq!(orig.end_byte, expected_split - 1);

        assert!(validate_coverage(&segs, total_bytes).is_ok());
    }

    #[test]
    fn split_does_not_split_completed_segments() {
        let mut segs = BTreeMap::new();
        segs.insert(
            0,
            make_seg(0, 0, 9_999_999, 10_000_000, SegState::Completed),
        );
        segs.insert(1, make_seg(1, 10_000_000, 19_999_999, 0, SegState::Active));
        let mut next = 2;

        let result =
            try_split_largest(&mut segs, &mut next, MIN_SPLIT_BYTES, MAX_SEGMENTS as usize);
        assert!(result.is_some());

        let next = result.expect("checked");
        // Should split segment 1 (Active), not segment 0 (Completed).
        assert_eq!(next.split_parent, Some(1));
    }

    // -----------------------------------------------------------------------
    // find_next_work
    // -----------------------------------------------------------------------

    #[test]
    fn find_work_prefers_pending() {
        let mut segs = BTreeMap::new();
        segs.insert(0, make_seg(0, 0, 50_000_000, 0, SegState::Active));
        segs.insert(
            1,
            make_seg(1, 50_000_001, 100_000_000, 0, SegState::Pending),
        );

        let mut next_idx = 2;
        let result = find_next_work(
            &mut segs,
            &mut next_idx,
            100_000_001,
            MIN_SPLIT_BYTES,
            MAX_SEGMENTS as usize,
            true,
        );
        assert!(result.is_some());
        let next = result.expect("checked");
        assert_eq!(
            next.assignment.seg_index, 1,
            "should pick the pending segment first"
        );
        assert!(
            next.split_parent.is_none(),
            "pending reuse should not have split_parent"
        );
    }

    #[test]
    fn find_work_splits_when_no_pending() {
        let mut segs = BTreeMap::new();
        segs.insert(0, make_seg(0, 0, 9_999_999, 0, SegState::Active));
        let mut next_idx = 1;

        let result = find_next_work(
            &mut segs,
            &mut next_idx,
            10_000_000,
            MIN_SPLIT_BYTES,
            MAX_SEGMENTS as usize,
            true,
        );
        assert!(result.is_some());
        let next = result.expect("checked");
        assert!(next.split_parent.is_some(), "should come from a split");
        assert_eq!(next_idx, 2, "next_index should have advanced");
    }

    #[test]
    fn find_work_returns_none_when_all_done() {
        let mut segs = BTreeMap::new();
        segs.insert(0, make_seg(0, 0, 99, 100, SegState::Completed));

        let mut next_idx = 1;
        let result = find_next_work(
            &mut segs,
            &mut next_idx,
            100,
            MIN_SPLIT_BYTES,
            MAX_SEGMENTS as usize,
            true,
        );
        assert!(result.is_none(), "no work when all completed");
    }

    // -----------------------------------------------------------------------
    // Tail micro-split (Strategy 3 in find_next_work)
    // -----------------------------------------------------------------------

    /// When a segment's remaining bytes are between TAIL_MIN_SPLIT_BYTES*2 and
    /// MIN_SPLIT_BYTES, normal split fails but tail micro-split succeeds.
    #[test]
    fn tail_microsplit_splits_below_normal_threshold() {
        let mut segs = BTreeMap::new();
        // 3 MB remaining — too small for MIN_SPLIT_BYTES (4 MB) but
        // large enough for TAIL_MIN_SPLIT_BYTES (512 KB).
        let remaining = 3 * 1024 * 1024; // 3 MB
        assert!(
            remaining < MIN_SPLIT_BYTES,
            "precondition: below normal threshold"
        );
        assert!(
            remaining >= TAIL_MIN_SPLIT_BYTES * 2,
            "precondition: above tail threshold"
        );
        segs.insert(0, make_seg(0, 0, remaining - 1, 0, SegState::Active));

        let mut next_idx = 1;

        // Normal split should fail:
        let normal = try_split_largest(
            &mut segs,
            &mut next_idx,
            MIN_SPLIT_BYTES,
            MAX_SEGMENTS as usize,
        );
        assert!(normal.is_none(), "normal split should fail for 500 KB");

        // v1.3.0：尾部微拆分已移除——低于 min_split 的剩余段不再裂解（避免
        // 收尾裂到 512 KB 的级联），本次应返回 None 并保持覆盖不变。
        let result = find_next_work(
            &mut segs,
            &mut next_idx,
            MIN_SPLIT_BYTES,
            MIN_SPLIT_BYTES,
            MAX_SEGMENTS as usize,
            true,
        );
        assert!(
            result.is_none(),
            "tail micro-split removed: no split below min_split"
        );
        assert!(
            validate_coverage(&segs, remaining).is_ok(),
            "coverage must stay valid"
        );
    }

    #[cfg(windows)]
    #[test]
    fn fresh_segments_block_aligned_for_direct_io() {
        // 生产尺寸（1010172896 = 963.38 MiB）按 64 段切分：边界全部落在 1 MB 块上，
        // 覆盖无缝隙；连续切分后仍保持对齐布局（直写模式可持续拆分/收尾）。
        let total: i64 = 1_010_172_896;
        let (segs, db) = build_fresh_segments(64, total);
        assert_eq!(db.len(), 64);
        assert!(validate_coverage(&segs, total).is_ok());
        assert!(layout_block_aligned(&segs, total));
        let mut m = segs.clone();
        for s in m.values_mut() {
            s.state = SegState::Active;
        }
        let mut next = 64;
        let cap = (MAX_SEGMENTS + 64) as usize; // 允许超过初始 64 段继续拆分
        for _ in 0..12 {
            let r = try_split_largest(&mut m, &mut next, MIN_SPLIT_BYTES, cap);
            assert!(r.is_some(), "large aligned segments must still be splittable");
            assert!(layout_block_aligned(&m, total), "split must keep 1MB-aligned layout");
            assert!(validate_coverage(&m, total).is_ok(), "coverage must stay exact");
        }
        // 全部段长均为 1 MB 整数倍，除最后一段（end == total - 1）外终点 + 1 对齐。
        let blk = crate::direct_io::DIRECT_BLOCK_I64;
        for s in m.values() {
            assert_eq!(s.start_byte % blk, 0);
            assert!((s.end_byte + 1 == total) || ((s.end_byte + 1) % blk == 0));
            assert!(s.size() > 0);
        }
    }

    /// Segments smaller than 2× TAIL_MIN_SPLIT_BYTES cannot be micro-split.
    #[test]
    fn tail_microsplit_respects_minimum() {
        let mut segs = BTreeMap::new();
        // 300 KB remaining < TAIL_MIN_SPLIT_BYTES (512 KB)：不得再拆。
        let remaining = 300 * 1024; // 300 KB
        segs.insert(0, make_seg(0, 0, remaining - 1, 0, SegState::Active));

        let mut next_idx = 1;
        let result = find_next_work(
            &mut segs,
            &mut next_idx,
            remaining,
            MIN_SPLIT_BYTES,
            MAX_SEGMENTS as usize,
            true,
        );
        assert!(
            result.is_none(),
            "should not split segment smaller than TAIL_MIN_SPLIT_BYTES"
        );
    }

    /// Tail micro-split does not trigger when min_split is already at
    /// TAIL_MIN_SPLIT_BYTES (guard: min_split > TAIL_MIN_SPLIT_BYTES).
    #[test]
    fn tail_microsplit_no_infinite_retry() {
        let mut segs = BTreeMap::new();
        // 800 KB remaining, min_split already at TAIL_MIN_SPLIT_BYTES (512 KB)。
        let remaining = 800 * 1024;
        segs.insert(0, make_seg(0, 0, remaining - 1, 0, SegState::Active));

        let mut next_idx = 1;
        // When min_split == TAIL_MIN_SPLIT_BYTES, Strategy 3 should not retry.
        let result = find_next_work(
            &mut segs,
            &mut next_idx,
            remaining,
            TAIL_MIN_SPLIT_BYTES,
            MAX_SEGMENTS as usize,
            true,
        );
        // 100KB >= 64KB so try_split_largest(TAIL, MAX_SEGMENTS as usize) succeeds, but we're testing
        // that when called with TAIL_MIN_SPLIT_BYTES directly, Strategy 2
        // handles it (not Strategy 3 infinite loop).
        // Strategy 2: try_split_largest(segs, next, 64KB, MAX_SEGMENTS as usize) with 100KB remaining → succeeds.
        assert!(
            result.is_some(),
            "Strategy 2 itself should handle TAIL_MIN_SPLIT_BYTES"
        );
    }

    /// dynamic_min_split_bytes 按「单连接 0.5 秒的下载量」定阈值。
    #[test]
    fn dynamic_min_split_at_boundaries() {
        // 慢速：2 MB/s ÷ 4 = 0.5 MB/s → 0.25 MB，钳到下限 512 KB
        assert_eq!(
            dynamic_min_split_bytes(2.0 * 1024.0 * 1024.0, 4),
            512 * 1024
        );
        // 中速：10 MiB/s ÷ 8 = 1.25 MiB/s → 640 KiB
        assert_eq!(
            dynamic_min_split_bytes(10.0 * 1024.0 * 1024.0, 8),
            640 * 1024
        );
        // 高速：160 MiB/s ÷ 24 ≈ 6.67 MiB/s → ≈3.33 MiB
        let hi = dynamic_min_split_bytes(160.0 * 1024.0 * 1024.0, 24);
        assert!(
            (3 * 1024 * 1024..=3500 * 1024).contains(&hi),
            "unexpected high-speed threshold {hi}"
        );
        // 超过上限时钳到 MIN_SPLIT_BYTES（4 MB）
        assert_eq!(
            dynamic_min_split_bytes(500.0 * 1024.0 * 1024.0, 1),
            MIN_SPLIT_BYTES
        );
        // 吞吐未知（0）时用默认阈值
        assert_eq!(dynamic_min_split_bytes(0.0, 24), MIN_SPLIT_BYTES);
    }

    /// Tail micro-split maintains full byte coverage after splitting.
    #[test]
    fn tail_microsplit_maintains_coverage() {
        let total: i64 = 10 * 1024 * 1024; // 10 MB
        let mut segs = BTreeMap::new();
        // Two segments: seg0 completed, seg1 active with 2 MB remaining
        // (>= 2 × TAIL_MIN_SPLIT_BYTES，可触发尾部微拆分)。
        let seg1_start = total - 2 * 1024 * 1024;
        segs.insert(
            0,
            make_seg(0, 0, seg1_start - 1, seg1_start, SegState::Completed),
        );
        segs.insert(1, make_seg(1, seg1_start, total - 1, 0, SegState::Active));
        assert!(validate_coverage(&segs, total).is_ok(), "precondition");

        let mut next_idx = 2;
        let result = find_next_work(
            &mut segs,
            &mut next_idx,
            MIN_SPLIT_BYTES,
            MIN_SPLIT_BYTES,
            MAX_SEGMENTS as usize,
            true,
        );
        assert!(result.is_none(), "tail micro-split removed");
        assert!(
            validate_coverage(&segs, total).is_ok(),
            "coverage must remain valid"
        );
        // 不再产生第三个分段。
        assert_eq!(segs.len(), 2);
    }

    // -----------------------------------------------------------------------
    // try_proactive_split
    // -----------------------------------------------------------------------

    #[test]
    fn proactive_split_skips_when_pending_exists() {
        let mut segs = BTreeMap::new();
        segs.insert(0, make_seg(0, 0, 49_999_999, 0, SegState::Active));
        segs.insert(1, make_seg(1, 50_000_000, 99_999_999, 0, SegState::Pending));

        let mut next_idx = 2;
        assert!(
            try_proactive_split(
                &mut segs,
                &mut next_idx,
                MIN_SPLIT_BYTES,
                MAX_SEGMENTS as usize
            )
            .is_none(),
            "should not proactively split when Pending segments exist"
        );
    }

    #[test]
    fn proactive_split_creates_pending() {
        let mut segs = BTreeMap::new();
        segs.insert(0, make_seg(0, 0, 19_999_999, 0, SegState::Active));
        let mut next = 1;

        let result =
            try_proactive_split(&mut segs, &mut next, MIN_SPLIT_BYTES, MAX_SEGMENTS as usize);
        assert!(result.is_some(), "proactive split should succeed");

        // New segment should be Pending.
        let new_seg = segs.get(&1).expect("new segment exists");
        assert_eq!(new_seg.state, SegState::Pending);
        assert!(validate_coverage(&segs, 20_000_000).is_ok());
    }

    // -----------------------------------------------------------------------
    // all_done
    // -----------------------------------------------------------------------

    #[test]
    fn all_done_true_when_all_completed() {
        let mut segs = BTreeMap::new();
        segs.insert(0, make_seg(0, 0, 99, 100, SegState::Completed));
        segs.insert(1, make_seg(1, 100, 199, 100, SegState::Completed));
        assert!(all_done(&segs));
    }

    #[test]
    fn all_done_false_when_active() {
        let mut segs = BTreeMap::new();
        segs.insert(0, make_seg(0, 0, 99, 100, SegState::Completed));
        segs.insert(1, make_seg(1, 100, 199, 50, SegState::Active));
        assert!(!all_done(&segs));
    }

    #[test]
    fn all_done_false_when_pending() {
        let mut segs = BTreeMap::new();
        segs.insert(0, make_seg(0, 0, 99, 100, SegState::Completed));
        segs.insert(1, make_seg(1, 100, 199, 0, SegState::Pending));
        assert!(!all_done(&segs));
    }

    #[test]
    fn completed_segments_do_not_prove_current_connection_success() {
        let mut segs = BTreeMap::new();
        segs.insert(0, make_seg(0, 0, 99, 100, SegState::Completed));
        segs.insert(1, make_seg(1, 100, 199, 0, SegState::Active));

        assert!(
            !has_other_in_flight(&segs, 1),
            "恢复前完成的段不能把当前 URL 的 403 误判为并发限制"
        );

        segs.insert(2, make_seg(2, 200, 299, 0, SegState::Active));
        assert!(
            has_other_in_flight(&segs, 1),
            "同 generation 的其它在途请求应允许当前任务自适应降级"
        );
    }

    // -----------------------------------------------------------------------
    // LiveSegment methods
    // -----------------------------------------------------------------------

    #[test]
    fn segment_size_and_remaining() {
        let seg = make_seg(0, 100, 199, 50, SegState::Active);
        assert_eq!(seg.size(), 100);
        assert_eq!(seg.remaining(), 50);
        assert!(!seg.is_complete());
    }

    #[test]
    fn segment_complete() {
        let seg = make_seg(0, 0, 99, 100, SegState::Completed);
        assert!(seg.is_complete());
        assert_eq!(seg.remaining(), 0);
    }

    // -----------------------------------------------------------------------
    // find_next_pending_only（串行模式专用）
    // -----------------------------------------------------------------------

    #[test]
    fn pending_only_returns_pending_segment() {
        let mut segs = BTreeMap::new();
        segs.insert(0, make_seg(0, 0, 99, 100, SegState::Completed));
        segs.insert(1, make_seg(1, 100, 199, 0, SegState::Pending));
        segs.insert(2, make_seg(2, 200, 299, 0, SegState::Pending));

        let result = find_next_pending_only(&mut segs);
        assert!(result.is_some());
        let next = result.unwrap();
        assert_eq!(next.assignment.seg_index, 1);
        assert!(next.split_parent.is_none(), "串行模式不应产生拆分");
        // 分段应被标记为 Active
        assert_eq!(segs.get(&1).unwrap().state, SegState::Active);
    }

    #[test]
    fn pending_only_returns_none_when_no_pending() {
        let mut segs = BTreeMap::new();
        segs.insert(0, make_seg(0, 0, 99, 100, SegState::Completed));
        segs.insert(1, make_seg(1, 100, 199, 50, SegState::Active));

        let result = find_next_pending_only(&mut segs);
        assert!(result.is_none(), "没有 Pending 分段时应返回 None");
    }

    #[test]
    fn pending_only_never_splits() {
        // 即使有很大的 Active 分段，串行模式也不应拆分
        let mut segs = BTreeMap::new();
        segs.insert(0, make_seg(0, 0, 99_999_999, 1_000_000, SegState::Active));

        let result = find_next_pending_only(&mut segs);
        assert!(result.is_none(), "串行模式不应拆分 Active 分段");
        assert_eq!(segs.len(), 1, "分段数量不应增加");
    }

    #[test]
    fn pending_only_resumes_partial_progress() {
        let mut segs = BTreeMap::new();
        segs.insert(0, make_seg(0, 0, 999, 500, SegState::Pending));

        let result = find_next_pending_only(&mut segs);
        assert!(result.is_some());
        let next = result.unwrap();
        assert_eq!(next.assignment.seg_start, 0);
        assert_eq!(next.assignment.actual_start, 500, "应从已下载位置续传");
        assert_eq!(next.assignment.seg_end, 999);
    }

    // -----------------------------------------------------------------------
    // is_server_rejection
    // -----------------------------------------------------------------------

    #[test]
    fn server_rejection_ignores_non_request_errors() {
        // Other、Cancelled、Io 等非 Request 类型的错误不应被判定为服务器拒绝
        assert!(!is_server_rejection(&DownloadError::Other(
            "some error".to_string()
        )));
        assert!(!is_server_rejection(&DownloadError::Cancelled));
        assert!(!is_server_rejection(&DownloadError::Other(
            "403 forbidden".to_string()
        )));
    }

    /// 编译时验证 is_server_rejection 可以接受 DownloadError::Request 变体。
    /// 构造真实的 reqwest::Error(403/429) 需要 `http` crate，此处仅验证类型兼容性。
    #[test]
    fn server_rejection_accepts_request_variant() {
        // 不实际发起 HTTP 请求，仅验证代码路径可编译。
        if false {
            let client = reqwest::Client::new();
            let _fut = async {
                let resp = client.get("http://x").send().await.unwrap();
                let err = resp.error_for_status().unwrap_err();
                let dl_err = DownloadError::Request(err);
                let _ = is_server_rejection(&dl_err);
            };
        }
    }

    // -----------------------------------------------------------------------
    // 域名缓存（extract_host / record / is_single_conn）
    // -----------------------------------------------------------------------

    #[test]
    fn extract_host_basic() {
        assert_eq!(
            extract_host("https://example.com/file.zip"),
            Some("example.com".to_string())
        );
    }

    #[test]
    fn extract_host_with_port() {
        assert_eq!(
            extract_host("https://example.com:8443/file.zip"),
            Some("example.com:8443".to_string())
        );
    }

    #[test]
    fn extract_host_invalid_url() {
        assert_eq!(extract_host("not a url"), None);
    }

    #[test]
    fn single_conn_domain_record_and_check() {
        let url = "http://single-conn-test-record.example.com/file";
        let domain = "single-conn-test-record.example.com";

        // 预清理：确保本测试域名在全局缓存中不存在（防止并行/重试干扰）
        if let Ok(mut cache) = conn_cap_cache().lock() {
            cache.remove(domain);
        }

        assert!(!is_single_conn_domain(url), "记录前不应命中缓存");

        record_domain_conn_cap(url, 1);
        assert!(is_single_conn_domain(url), "记录后应命中缓存");

        // 同域名不同路径也应命中
        assert!(
            is_single_conn_domain("http://single-conn-test-record.example.com/other.zip"),
            "同域名不同路径应命中缓存"
        );

        // 不同域名不应命中
        assert!(
            !is_single_conn_domain("http://single-conn-test-record-other.example.com/file"),
            "不同域名不应命中缓存"
        );

        // 清理：从缓存中移除测试数据
        if let Ok(mut cache) = conn_cap_cache().lock() {
            cache.remove(domain);
        }
    }

    #[test]
    fn single_conn_domain_different_ports_are_separate() {
        let url_a = "http://single-conn-test-ports-a.example.com:8080/file";
        let url_b = "http://single-conn-test-ports-b.example.com:9090/file";
        let domain_a = "single-conn-test-ports-a.example.com:8080";
        let domain_b = "single-conn-test-ports-b.example.com:9090";

        // 预清理：确保两个测试域名在全局缓存中不存在
        if let Ok(mut cache) = conn_cap_cache().lock() {
            cache.remove(domain_a);
            cache.remove(domain_b);
        }

        record_domain_conn_cap(url_a, 1);
        assert!(is_single_conn_domain(url_a), "记录后 url_a 应命中缓存");
        // 不同域名（含不同端口）不应命中
        assert!(
            !is_single_conn_domain(url_b),
            "不同端口/域名应视为不同服务器"
        );

        // 清理
        if let Ok(mut cache) = conn_cap_cache().lock() {
            cache.remove(domain_a);
            cache.remove(domain_b);
        }
    }

    #[test]
    fn domain_conn_cap_records_and_keeps_minimum() {
        use super::{domain_conn_cap, record_domain_conn_cap};
        let url = "http://conn-cap-test-min.example.com/file";
        let domain = "conn-cap-test-min.example.com";

        // 预清理：确保本测试域名在全局缓存中不存在
        if let Ok(mut cache) = conn_cap_cache().lock() {
            cache.remove(domain);
        }

        assert_eq!(domain_conn_cap(url), None, "记录前不应命中缓存");

        // 记录上限 8：命中 cap 缓存但不是单连接
        record_domain_conn_cap(url, 8);
        assert_eq!(domain_conn_cap(url), Some(8));
        assert!(!is_single_conn_domain(url), "cap>1 不应视为单连接");

        // 更低的观察优先：先 8 后 4 → 4；再记 16 不得回涨
        record_domain_conn_cap(url, 4);
        assert_eq!(domain_conn_cap(url), Some(4));
        record_domain_conn_cap(url, 16);
        assert_eq!(
            domain_conn_cap(url),
            Some(4),
            "更高的 cap 不应覆盖更低的观察"
        );

        // cap 下限钳制到 1；cap==1 即单连接语义
        record_domain_conn_cap(url, 0);
        assert_eq!(domain_conn_cap(url), Some(1));
        assert!(is_single_conn_domain(url), "cap==1 即单连接");

        // 清理
        if let Ok(mut cache) = conn_cap_cache().lock() {
            cache.remove(domain);
        }
    }

    #[test]
    fn conn_caps_serialize_parse_roundtrip() {
        use super::{ConnPolicyEntry, parse_conn_caps, serialize_conn_caps};
        let mut map = std::collections::HashMap::new();
        map.insert(
            "a.example.com".to_string(),
            ConnPolicyEntry {
                cap: 4,
                cap_ts: 1000,
                hint: 0,
                hint_ts: 0,
            },
        );
        map.insert(
            "b.example.com:8443".to_string(),
            ConnPolicyEntry {
                cap: 1,
                cap_ts: 2000,
                hint: 12,
                hint_ts: 2100,
            },
        );

        let raw = serialize_conn_caps(&map);
        assert!(raw.starts_with("v3\n"), "首行必须是版本标记");
        assert_eq!(parse_conn_caps(&raw), map, "roundtrip 必须无损");
    }

    #[test]
    fn conn_caps_unknown_version_discarded_entirely() {
        use super::parse_conn_caps;
        // 旧版本（含产生过误降级记录的 v2）/未来版本/无版本头整体丢弃，
        // 绝不跨版本猜测字段含义。
        assert!(parse_conn_caps("v1\na.example.com\t4\t1000").is_empty());
        assert!(
            parse_conn_caps("v2\na.example.com\t1\t1000\t0\t0").is_empty(),
            "旧策略写出的单连接缓存必须失效并重新学习"
        );
        assert!(parse_conn_caps("v4\na.example.com\t4\t1000\t8\t1000").is_empty());
        assert!(parse_conn_caps("a.example.com\t4\t1000\t0\t0").is_empty());
        assert!(parse_conn_caps("").is_empty());
    }

    #[test]
    fn conn_caps_malformed_lines_skipped_within_version() {
        use super::{ConnPolicyEntry, parse_conn_caps};
        let raw = "v3\nok.example.com\t4\t1000\t8\t1500\n\
                   缺字段\t4\t1\nbad-cap.example.com\tx\t1\t0\t0\n\
                   neg.example.com\t-1\t1\t0\t0\nempty.example.com\t0\t0\t0\t0";
        let map = parse_conn_caps(raw);
        assert_eq!(map.len(), 1, "畸形/非法行应被跳过");
        assert_eq!(
            map.get("ok.example.com"),
            Some(&ConnPolicyEntry {
                cap: 4,
                cap_ts: 1000,
                hint: 8,
                hint_ts: 1500,
            })
        );
    }

    #[test]
    fn conn_cap_learning_requires_concurrent_validated_response() {
        use super::GenerationEvidence;

        let evidence = GenerationEvidence::default();
        assert!(
            !evidence.can_learn_conn_cap(true),
            "仅收到 403/429、没有当前成功响应时不得学习域名连接上限"
        );

        {
            let _active = evidence.response_started();
            assert!(
                evidence.can_learn_conn_cap(true),
                "拒绝与另一个已验证响应同时存在时才构成连接压力证据"
            );
            assert!(
                !evidence.can_learn_conn_cap(false),
                "非 403/429 错误不得写入连接上限"
            );
        }

        assert!(
            !evidence.can_learn_conn_cap(true),
            "成功响应结束后不能用旧证据污染后续 URL"
        );
    }

    #[tokio::test]
    async fn conn_caps_persist_and_reload_roundtrip() {
        use super::{
            CONN_CAP_CONFIG_KEY, ConnPolicyEntry, domain_conn_cap, load_domain_conn_caps,
            now_unix_secs, serialize_conn_caps,
        };
        let dir = std::env::temp_dir().join(format!("fluxdown_connp_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let db = crate::db::Db::open(&dir).await.expect("open db");

        let fresh_host = "persist-fresh.example.com";
        let stale_host = "persist-stale.example.com";
        let mixed_host = "persist-mixed.example.com";
        // 预清理全局缓存
        if let Ok(mut cache) = conn_cap_cache().lock() {
            cache.remove(fresh_host);
            cache.remove(stale_host);
            cache.remove(mixed_host);
        }

        // 三种条目：全新鲜 / 全过期（25h 前）/ cap 过期但 hint 新鲜
        let now = now_unix_secs();
        let mut map = std::collections::HashMap::new();
        map.insert(
            fresh_host.to_string(),
            ConnPolicyEntry {
                cap: 4,
                cap_ts: now,
                hint: 3,
                hint_ts: now,
            },
        );
        map.insert(
            stale_host.to_string(),
            ConnPolicyEntry {
                cap: 1,
                cap_ts: now - 25 * 3600,
                hint: 8,
                hint_ts: now - 25 * 3600,
            },
        );
        map.insert(
            mixed_host.to_string(),
            ConnPolicyEntry {
                cap: 2,
                cap_ts: now - 25 * 3600,
                hint: 16,
                hint_ts: now,
            },
        );
        db.set_config(CONN_CAP_CONFIG_KEY, &serialize_conn_caps(&map))
            .await
            .expect("set_config");

        load_domain_conn_caps(&db).await;

        let fresh_url = format!("http://{fresh_host}/f");
        assert_eq!(
            domain_conn_cap(&fresh_url),
            Some(4),
            "新鲜 cap 应跨重启恢复"
        );
        assert_eq!(
            domain_conn_hint(&fresh_url),
            Some(3),
            "新鲜 hint 应跨重启恢复（3 < cap=4，钳制不生效）"
        );
        let stale_url = format!("http://{stale_host}/f");
        assert_eq!(
            domain_conn_cap(&stale_url),
            None,
            "全过期条目在加载时应被丢弃"
        );
        assert_eq!(domain_conn_hint(&stale_url), None);
        let mixed_url = format!("http://{mixed_host}/f");
        assert_eq!(domain_conn_cap(&mixed_url), None, "过期 cap 面应被独立丢弃");
        assert_eq!(
            domain_conn_hint(&mixed_url),
            Some(16),
            "hint 面新鲜时应独立于过期 cap 面存活"
        );

        // 清理
        if let Ok(mut cache) = conn_cap_cache().lock() {
            cache.remove(fresh_host);
            cache.remove(stale_host);
            cache.remove(mixed_host);
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn fresh_part_merge_reuses_preallocated_destination_tail() {
        let dir = std::env::temp_dir().join(format!(
            "nx-parts-reuse-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(parts_dir_for(&dir.join("f.fdownloading"))).unwrap();
        let dest = dir.join("f.fdownloading");
        // Segment 0 is already in destination; tail is preallocated zero padding.
        std::fs::write(&dest, b"abcd00000000").unwrap();
        std::fs::write(part_file_for(&dest, 1), b"efgh").unwrap();
        std::fs::write(part_file_for(&dest, 2), b"ijkl").unwrap();
        let mut segs = BTreeMap::new();
        segs.insert(0, make_seg(0, 0, 3, 4, SegState::Completed));
        segs.insert(1, make_seg(1, 4, 7, 4, SegState::Completed));
        segs.insert(2, make_seg(2, 8, 11, 4, SegState::Completed));
        merge_part_files(&dest, &segs, 12).await.unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"abcdefghijkl");
        assert!(!parts_dir_for(&dest).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn legacy_v2_single_connection_cap_is_ignored_on_engine_start() {
        use super::{CONN_CAP_CONFIG_KEY, domain_conn_cap, load_domain_conn_caps, now_unix_secs};

        let dir = std::env::temp_dir().join(format!("fluxdown_connv2_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let db = crate::db::Db::open(&dir).await.expect("open db");
        let host = format!("legacy-v2-{}.example.com", uuid::Uuid::new_v4());
        let url = format!("https://{host}/signed?token=expired");
        if let Ok(mut cache) = conn_cap_cache().lock() {
            cache.remove(&host);
        }

        db.set_config(
            CONN_CAP_CONFIG_KEY,
            &format!("v2\n{host}\t1\t{}\t0\t0", now_unix_secs()),
        )
        .await
        .expect("seed legacy cap");

        load_domain_conn_caps(&db).await;
        assert_eq!(
            domain_conn_cap(&url),
            None,
            "旧实现由失效签名 URL 写出的 24h 单连接限制不得继续生效"
        );

        if let Ok(mut cache) = conn_cap_cache().lock() {
            cache.remove(&host);
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn domain_conn_hint_take_higher_and_clamped_by_cap() {
        use super::domain_conn_cap;
        let url = "http://conn-hint-test.example.com/file";
        let domain = "conn-hint-test.example.com";
        if let Ok(mut cache) = conn_cap_cache().lock() {
            cache.remove(domain);
        }

        assert_eq!(domain_conn_hint(url), None, "记录前不应命中");

        // 取更高合并：8 → 4 不回落 → 16 覆盖
        record_domain_conn_hint(url, 8);
        assert_eq!(domain_conn_hint(url), Some(8));
        record_domain_conn_hint(url, 4);
        assert_eq!(
            domain_conn_hint(url),
            Some(8),
            "更低的 hint 不应覆盖更高观察"
        );
        record_domain_conn_hint(url, 16);
        assert_eq!(domain_conn_hint(url), Some(16));

        // 负面 cap 恒压制正面 hint（读取侧钳制，双面记录均保留）
        record_domain_conn_cap(url, 6);
        assert_eq!(domain_conn_hint(url), Some(6), "hint 必须被未过期 cap 钳制");
        assert_eq!(domain_conn_cap(url), Some(6));

        if let Ok(mut cache) = conn_cap_cache().lock() {
            cache.remove(domain);
        }
    }

    #[test]
    fn conn_policy_faces_expire_independently() {
        use super::{ConnPolicyEntry, domain_conn_cap, now_unix_secs};
        let url = "http://conn-face-ttl-test.example.com/file";
        let domain = "conn-face-ttl-test.example.com";
        let now = now_unix_secs();
        if let Ok(mut cache) = conn_cap_cache().lock() {
            // cap 已过期（25h 前）、hint 新鲜
            cache.insert(
                domain.to_string(),
                ConnPolicyEntry {
                    cap: 2,
                    cap_ts: now - 25 * 3600,
                    hint: 8,
                    hint_ts: now,
                },
            );
        }
        assert_eq!(domain_conn_cap(url), None, "过期 cap 面不可读");
        assert_eq!(
            domain_conn_hint(url),
            Some(8),
            "新鲜 hint 面不受过期 cap 面牵连（且无钳制）"
        );

        if let Ok(mut cache) = conn_cap_cache().lock() {
            cache.remove(domain);
        }
    }

    #[test]
    fn initial_allowed_workers_hint_semantics() {
        use super::RAMP_INITIAL_WORKERS;
        // 无提示 → 按默认起步（cap 足够大时就是这个常量）
        assert_eq!(initial_allowed_workers(16, None), RAMP_INITIAL_WORKERS);
        // 提示直接抬起点，但绝不越过 worker_cap
        assert_eq!(initial_allowed_workers(16, Some(16)), 16);
        assert_eq!(initial_allowed_workers(8, Some(16)), 8);
        // 不高于默认起步的提示不生效（无信息量）
        assert_eq!(initial_allowed_workers(96, Some(1)), RAMP_INITIAL_WORKERS);
        assert_eq!(initial_allowed_workers(96, Some(2)), RAMP_INITIAL_WORKERS);
        // 单连接 cap 恒压制
        assert_eq!(initial_allowed_workers(1, Some(16)), 1);
    }

    // -----------------------------------------------------------------------
    // FileSyncGate（fdatasync 合并闸）
    // -----------------------------------------------------------------------

    /// 在系统临时目录创建一个内容非空、可读写的临时文件，返回其路径与已打开的
    /// `tokio::fs::File` 句柄。调用方负责在测试结束时
    /// `let _ = std::fs::remove_file(&path);` 清理（失败无需 panic）。
    async fn open_sync_gate_test_file() -> (std::path::PathBuf, tokio::fs::File) {
        let path = std::env::temp_dir().join(format!("fdgate-{}", uuid::Uuid::new_v4()));
        std::fs::write(&path, b"fluxdown-file-sync-gate-test").expect("write temp file content");
        let file = tokio::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .await
            .expect("open temp file for FileSyncGate test");
        (path, file)
    }

    // 合并闸的核心契约：MIN_SYNC_GAP 窗口内的重复调用必须复用同一次【已完成】
    // fsync 的起始时刻，绝不重复触发整盘 fdatasync。若合并逻辑失效（例如
    // `syncing`/`last_completed_start` 判据被改坏、或误把窗口判定为“已过期”），
    // 本测试会观察到两次不同的 Instant 而失败——这正是 BUG-COORD-FSYNC 想避免的
    // “N 段各自整盘刷写”退化路径。
    #[tokio::test]
    async fn coalesce_within_gap_reuses_same_sync() {
        let (path, file) = open_sync_gate_test_file().await;
        let gate = FileSyncGate::new();

        let s1 = gate
            .sync_if_stale(&file)
            .await
            .expect("first sync_if_stale should succeed");
        let s2 = gate
            .sync_if_stale(&file)
            .await
            .expect("second sync_if_stale should succeed");

        assert_eq!(
            s1, s2,
            "MIN_SYNC_GAP 内的第二次调用必须复用第一次已完成 fsync 的起始时刻；\
             若返回了不同的 Instant，说明合并逻辑失效，退化成了每次都重新 fdatasync"
        );

        let _ = std::fs::remove_file(&path);
    }

    // gap 之外必须真正触发新一轮 fsync：验证“新鲜度”判据没有被写反（例如
    // `elapsed() < MIN_SYNC_GAP` 误写成恒真或恒假）。防两类回归：数据长期得不到
    // 刷新（S 永不前进），或合并彻底失效。用真实 sleep 而非 tokio 暂停时钟，
    // 因为 sync_data() 经 spawn_blocking 落到真实阻塞 IO 线程池，与虚拟时钟
    // 交互不可靠。
    #[tokio::test]
    async fn fresh_sync_after_gap_advances() {
        let (path, file) = open_sync_gate_test_file().await;
        let gate = FileSyncGate::new();

        let s1 = gate
            .sync_if_stale(&file)
            .await
            .expect("first sync_if_stale should succeed");

        // 略大于 MIN_SYNC_GAP，确保确定性地跨过闸门的新鲜度窗口。
        tokio::time::sleep(MIN_SYNC_GAP + std::time::Duration::from_millis(100)).await;

        let s2 = gate
            .sync_if_stale(&file)
            .await
            .expect("second sync_if_stale after gap should succeed");

        assert!(
            s2 > s1,
            "超过 MIN_SYNC_GAP 后必须触发一次新的 fdatasync，其起始时刻应严格晚于上一次；\
             s2 <= s1 意味着 gap 判据失效（要么从不刷新，要么被误判为仍然新鲜）"
        );

        let _ = std::fs::remove_file(&path);
    }

    // 并发突发场景：多个 worker 同时对同一 gate 发起 sync_if_stale，必须全部
    // 无 panic/无死锁地成功返回，且被合并为极少数几次真实 fsync（理想 1 次）。
    // 用共享的同一个 `Arc<tokio::fs::File>` 句柄模拟多段 worker 共享同一文件
    // fd 的真实场景。防两类回归：
    // 1) notify 的 TOCTOU（通知先于等待者注册而丢失）导致等待者永久阻塞、
    //    整个测试挂死；
    // 2) 合并逻辑失效，导致 N 个并发调用各自触发一次整盘 fsync（起始时刻
    //    彼此不同，distinct 数会显著大于 1~2）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_callers_coalesce_and_complete() {
        let (path, file) = open_sync_gate_test_file().await;
        let gate = FileSyncGate::new();
        let file = Arc::new(file);

        const N: usize = 16;
        let mut handles = Vec::with_capacity(N);
        for _ in 0..N {
            let gate = gate.clone();
            let file = Arc::clone(&file);
            handles.push(tokio::spawn(async move { gate.sync_if_stale(&file).await }));
        }

        let mut starts = Vec::with_capacity(N);
        for h in handles {
            // join 失败（子任务 panic 或被取消）本身就是需要暴露的回归，
            // 不能被吞掉，否则死锁会被误判为“测试通过”。
            let joined = h
                .await
                .expect("sync_if_stale task must not panic or be cancelled");
            starts.push(joined.expect("sync_if_stale must not return an I/O error"));
        }

        let distinct: std::collections::BTreeSet<std::time::Instant> = starts.into_iter().collect();
        assert!(
            distinct.len() <= 2,
            "{N} 个并发调用应被合并为至多 2 次真实 fsync（理想 1 次），\
             实际观察到 {} 种不同起始时刻，说明合并逻辑失效或退化为逐一 fsync",
            distinct.len()
        );

        let _ = std::fs::remove_file(&path);
    }

    // -----------------------------------------------------------------------
    // FileSyncGate::sync_covering（覆盖式 fdatasync）
    // -----------------------------------------------------------------------

    /// 返回值恒 ≥ snap_t：多次调用、穿插写入后仍成立。
    #[tokio::test]
    async fn sync_covering_returns_start_ge_snap_t() {
        use tokio::io::AsyncWriteExt;
        let (path, mut file) = open_sync_gate_test_file().await;
        let gate = FileSyncGate::new();

        for i in 0..3u8 {
            file.write_all(&[i]).await.expect("write");
            file.flush().await.expect("flush");
            let snap_t = std::time::Instant::now();
            let s = gate
                .sync_covering(&file, snap_t)
                .await
                .expect("sync_covering");
            assert!(
                s >= snap_t,
                "覆盖式 fsync 起始时刻必须 ≥ snap_t；s={s:?} snap_t={snap_t:?}"
            );
        }

        let _ = std::fs::remove_file(&path);
    }

    /// 新鲜覆盖复用：T0 sync 后以 snap_t < T0 调用返回同一 T0。
    #[tokio::test]
    async fn sync_covering_reuses_completed_start_when_fresh() {
        let (path, file) = open_sync_gate_test_file().await;
        let gate = FileSyncGate::new();

        let before = std::time::Instant::now();
        let t0 = gate
            .sync_covering(&file, before)
            .await
            .expect("first covering sync");

        // snap_t 取在 T0 之前 → 已有覆盖，必须复用 T0，不触发新 fsync。
        let s = gate
            .sync_covering(&file, before)
            .await
            .expect("reuse covering sync");
        assert_eq!(
            s, t0,
            "snap_t ≤ last_completed_start 时必须复用同一起始时刻"
        );

        let _ = std::fs::remove_file(&path);
    }

    /// 过期强制：snap_t > last S 时必产生新 S ≥ snap_t（不受 MIN_SYNC_GAP 阻挡）。
    #[tokio::test]
    async fn sync_covering_forces_new_sync_ignoring_min_gap() {
        let (path, file) = open_sync_gate_test_file().await;
        let gate = FileSyncGate::new();

        let before = std::time::Instant::now();
        let s1 = gate
            .sync_covering(&file, before)
            .await
            .expect("first covering sync");

        // 仍在 MIN_SYNC_GAP 内；sync_if_stale 会复用，但 covering 必须以更新的
        // snap_t 强制推进。
        let snap_t = std::time::Instant::now();
        assert!(snap_t > s1, "测试前提：snap_t 必须严格晚于 s1");
        let s2 = gate
            .sync_covering(&file, snap_t)
            .await
            .expect("forced covering sync");
        assert!(
            s2 >= snap_t && s2 > s1,
            "snap_t > last S 时必须无视 MIN_SYNC_GAP 产生新的覆盖 fsync；\
             s1={s1:?} s2={s2:?} snap_t={snap_t:?}"
        );

        let _ = std::fs::remove_file(&path);
    }

    // -----------------------------------------------------------------------
    // hint_uncap_ceiling（hint 解封天花板）
    // -----------------------------------------------------------------------

    #[test]
    fn hint_uncap_ceiling_table() {
        // allow=false → base
        assert_eq!(hint_uncap_ceiling(false, None, Some(16), 16), 16);
        // 负面 cap 存在 → base（含单连接）
        assert_eq!(hint_uncap_ceiling(true, Some(1), Some(16), 16), 16);
        assert_eq!(hint_uncap_ceiling(true, Some(8), Some(16), 16), 16);
        // hint None → base
        assert_eq!(hint_uncap_ceiling(true, None, None, 16), 16);
        // hint=16, base=16 → 32
        assert_eq!(hint_uncap_ceiling(true, None, Some(16), 16), 32);
        // hint=40, base=16 → ×2=80 被 HINT_UNCAP_MAX（自动档上限 64）钳住
        assert_eq!(hint_uncap_ceiling(true, None, Some(40), 16), 64);
        assert_eq!(HINT_UNCAP_MAX, 64);
        // hint=4, base=16 → ×2=8 < base → 保持 16
        assert_eq!(hint_uncap_ceiling(true, None, Some(4), 16), 16);
    }

    // -----------------------------------------------------------------------
    // 软冻结试探就绪 / 转移（结构上无域名缓存写入分支）
    // -----------------------------------------------------------------------

    #[test]
    fn soft_probe_ready_guards() {
        let soft = FreezeState::Soft {
            ticks_waited: RAMP_SOFT_PROBE_COOLDOWN_TICKS,
            cooldown: RAMP_SOFT_PROBE_COOLDOWN_TICKS,
            attempts: 0,
        };
        // 健康路径就绪
        assert!(soft_probe_ready(
            soft, false, true, false, false, 0, 8, 8, 16, 0
        ));
        // tail 短路
        assert!(!soft_probe_ready(
            soft, true, true, false, false, 0, 8, 8, 16, 0
        ));
        // Active 不试探
        assert!(!soft_probe_ready(
            FreezeState::Active,
            false,
            true,
            false,
            false,
            0,
            8,
            8,
            16,
            0
        ));
        // Hard 不试探
        assert!(!soft_probe_ready(
            FreezeState::Hard,
            false,
            true,
            false,
            false,
            0,
            8,
            8,
            16,
            0
        ));
        // 冷却未到
        let cooling = FreezeState::Soft {
            ticks_waited: 3,
            cooldown: RAMP_SOFT_PROBE_COOLDOWN_TICKS,
            attempts: 0,
        };
        assert!(!soft_probe_ready(
            cooling, false, true, false, false, 0, 8, 8, 16, 0
        ));
        // 任务预算耗尽
        assert!(!soft_probe_ready(
            soft,
            false,
            true,
            false,
            false,
            0,
            8,
            8,
            16,
            RAMP_SOFT_PROBE_TASK_BUDGET
        ));
        // attempts 已达上限
        let exhausted = FreezeState::Soft {
            ticks_waited: RAMP_SOFT_PROBE_COOLDOWN_TICKS,
            cooldown: RAMP_SOFT_PROBE_COOLDOWN_TICKS,
            attempts: RAMP_SOFT_PROBE_MAX_ATTEMPTS,
        };
        assert!(!soft_probe_ready(
            exhausted, false, true, false, false, 0, 8, 8, 16, 0
        ));
    }

    /// 噪声谷：一次 Freeze → 冷却后 +1 Improved → 恢复 Active。
    /// 转移函数不含写缓存分支——试探失败零域名缓存写入由结构保证。
    #[test]
    fn soft_probe_noise_valley_recovers() {
        let (s1, rb1) =
            soft_probe_eval_transition(RampVerdict::Freeze, 0, RAMP_SOFT_PROBE_COOLDOWN_TICKS);
        assert!(rb1);
        assert_eq!(
            s1,
            FreezeState::Soft {
                ticks_waited: 0,
                cooldown: RAMP_SOFT_PROBE_COOLDOWN_TICKS * 2,
                attempts: 1,
            }
        );
        let (s2, rb2) = soft_probe_eval_transition(
            RampVerdict::Improved,
            1,
            RAMP_SOFT_PROBE_COOLDOWN_TICKS * 2,
        );
        assert!(!rb2);
        assert_eq!(s2, FreezeState::Active);
    }

    /// 持续劣化：两次试探 Freeze → Hard。
    #[test]
    fn soft_probe_two_failures_go_hard() {
        let (s1, _) =
            soft_probe_eval_transition(RampVerdict::Freeze, 0, RAMP_SOFT_PROBE_COOLDOWN_TICKS);
        match s1 {
            FreezeState::Soft {
                attempts, cooldown, ..
            } => {
                let (s2, rb2) = soft_probe_eval_transition(RampVerdict::Freeze, attempts, cooldown);
                assert!(rb2);
                assert_eq!(s2, FreezeState::Hard);
            }
            other => panic!("expected Soft after first freeze, got {other:?}"),
        }
    }

    /// 试探窗 Collapse → Hard（不写域名缓存，转移函数无副作用）。
    #[test]
    fn soft_probe_collapse_goes_hard_no_cache() {
        let (s, rb) =
            soft_probe_eval_transition(RampVerdict::Collapse, 0, RAMP_SOFT_PROBE_COOLDOWN_TICKS);
        assert!(rb);
        assert_eq!(s, FreezeState::Hard);
    }

    /// 任务软试探预算耗尽后 Freeze verdict 直接 Hard。
    #[test]
    fn freeze_verdict_budget_exhausted_hard() {
        assert_eq!(
            freeze_verdict_next_state(RAMP_SOFT_PROBE_TASK_BUDGET),
            FreezeState::Hard
        );
        assert_eq!(
            freeze_verdict_next_state(0),
            FreezeState::Soft {
                ticks_waited: 0,
                cooldown: RAMP_SOFT_PROBE_COOLDOWN_TICKS,
                attempts: 0,
            }
        );
    }
    /// Active 在持续劣化后必须先冷却，不能下一 tick 立即 32 → 64 抖回去。
    #[test]
    fn sustained_shrink_cools_active_before_reexpand() {
        let next = sustained_shrink_next_state(FreezeState::Active, 0);
        assert_eq!(
            next,
            FreezeState::Soft {
                ticks_waited: 0,
                cooldown: RAMP_SOFT_PROBE_COOLDOWN_TICKS,
                attempts: 0,
            }
        );
        assert!(!should_expand(
            !matches!(next, FreezeState::Active),
            false,
            32,
            32,
            64,
            false
        ));
    }

    /// 冷却期间继续劣化或任务试探预算耗尽时永久停扩，避免连接风暴反复出现。
    #[test]
    fn sustained_shrink_escalates_unhealthy_or_exhausted_state() {
        let soft = FreezeState::Soft {
            ticks_waited: 0,
            cooldown: RAMP_SOFT_PROBE_COOLDOWN_TICKS,
            attempts: 0,
        };
        assert_eq!(sustained_shrink_next_state(soft, 0), FreezeState::Hard);
        assert_eq!(
            sustained_shrink_next_state(FreezeState::Active, RAMP_SOFT_PROBE_TASK_BUDGET),
            FreezeState::Hard
        );
    }

    // -----------------------------------------------------------------------
    // beneficial_hint_scale
    // -----------------------------------------------------------------------

    #[test]
    fn beneficial_hint_scale_min_convergence() {
        assert_eq!(beneficial_hint_scale(16, 8), 8);
        assert_eq!(beneficial_hint_scale(8, 16), 8);
        assert_eq!(beneficial_hint_scale(12, 12), 12);
        assert_eq!(beneficial_hint_scale(0, 8), 0);
    }
}

#[cfg(test)]
mod v120_speed_regression {
    use super::{
        RAMP_IMPROVE_FACTOR, RAMP_INITIAL_WORKERS, RAMP_PEAK_DECAY, RAMP_SHRINK_STRIKES,
        RampVerdict, ramp_verdict,
    };

    #[test]
    fn v120_initial_workers_are_full_bandwidth_ready() {
        assert_eq!(RAMP_INITIAL_WORKERS, 16);
    }

    #[test]
    fn v120_noise_immunity_thresholds() {
        // 2026-11-19 再调整：扩容门限不得高于 1.08——满速链路下 32→64 的
        // 真实增益约 6%（149→158），1.12 的门会把它判成"无增益"永久冻在
        // 94% 满速（用户投诉）。防噪声交给 shrink 三窗、collapse 双窗证据
        // 与域名 cap 记忆，不再靠抬门限。
        assert!(RAMP_IMPROVE_FACTOR <= 1.08);
        assert!(RAMP_SHRINK_STRIKES >= 3);
        assert!(RAMP_PEAK_DECAY >= 0.997);
        // 典型 100→40 MB/s 降速仍判 Collapse（真惩罚不让漏）；
        // 100→80 MB/s 的普通抖动只判 Freeze，不回滚。
        assert_eq!(ramp_verdict(100.0, 40.0), RampVerdict::Collapse);
        assert_eq!(ramp_verdict(100.0, 80.0), RampVerdict::Freeze);
        // 149→158（+6%）必须判 Improved：满速最后几 MB 属于要拿到的增益
        assert_eq!(ramp_verdict(149.0, 158.0), RampVerdict::Improved);
    }
}
