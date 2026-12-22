//! CDN 节点池 —— 同一资源的多个 DNS 上游，按实测吞吐租借与熔断。
//!
//! 原点对 Range 请求返回 206 后，宿主层为每个解析出的 IPv4 建立钉定客户端
//! （保留域名 SNI / 证书校验 / 请求头 / 代理语义）。本模块只负责：
//! - 启动时并发读取一小段 Range 做候选节点排序；
//! - 给段派工优先分配当前最健康的上游；
//! - 用段级吞吐 EWMA 更新节点权重，连接/截断/停滞错误快速冷却并切换节点；
//! - 全部节点不可用时退回调用方提供的系统 DNS 客户端，保持原单节点语义。
//!
//! 注意：只有宿主层确认本任务走直连时才创建多节点池。代理路径继续使用
//! [`NodePool::single`]，绝不通过 DNS 钉定绕过用户配置的代理。

use std::net::IpAddr;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use futures_util::future::join_all;
use futures_util::{stream, StreamExt};
use reqwest::Client;
use tokio_util::sync::CancellationToken;

use crate::downloader::{DownloadError, RequestSpec};
use crate::logger::log_info;

/// 单节点探测读取的字节数。只用于区分快慢线路，不占最终文件内容。
const PROBE_BYTES: u64 = 64 * 1024;
/// 单个节点探测总超时（含 TCP / TLS 与读取）。
const PROBE_TIMEOUT: Duration = Duration::from_millis(800);
/// 探测并发上限：避免几十个 TLS 握手和探测流同时把本地出口挤满，
/// 否则短探针测到的是拥塞而不是节点本身的速度。
const PROBE_CONCURRENCY: usize = 20;
/// 只需收集最先完成的 8 个探针即可选出头部节点；慢节点不必等满 800ms。
const PROBE_SUCCESS_TARGET: usize = 8;
const STAGE2_CANDIDATES: usize = 4;
/// 第二阶段对头部候选各开 4 条并发流、每流 512 KiB，直接测“并发承载”。
/// 只看单流 1 MiB 会漏掉首包快、并发后骤降的缓存节点。
const STAGE2_STREAMS: usize = 4;
const STAGE2_STREAM_BYTES: u64 = 512 * 1024;
const STAGE2_OFFSET: u64 = 4 * 1024 * 1024;
const STAGE2_TIMEOUT: Duration = Duration::from_millis(1200);
/// 同一时刻优先参与流量分配的快节点数。实测两个本地快节点可与单节点
/// 26~40 连接一样吃满链路，同时避免把冷门远端节点拖到任务尾部。
const LIVE_NODE_SLOTS: usize = 2;
/// 第二候选至少达到第一候选探测权重的 45% 才参与分流；否则宁可让全部
/// 连接走唯一快节点，也不把半个任务交给明显慢的公共节点。
const SECONDARY_NODE_MIN_RATIO: f64 = 0.45;
/// 尚未产生成功段样本的探测节点在排名时打折，避免一次很短的探测把已经
/// 稳定承载多条连接的节点挤掉；节点首次成功后立即恢复全额权重。
/// 注意探测权重与成功回报的 EWMA 已统一到「单条连接 MB/s」量纲（阶段二
/// 四流聚合速率除以流数），这里的折扣只需很小即可（0.85），过大的折扣会
/// 让故障切换后本该顶上来的冷备份节点被 45% 比例门限误杀，导致全部连接
/// 退回单节点。
const COLD_NODE_DISCOUNT: f64 = 0.85;
/// 失败节点首次冷却时长；连续失败线性放大并封顶。
/// 12s：实测同类边缘节点退化持续 10~20s，20s 起步会让可用备份节点晚 8s
/// 才接管（期间整任务近乎停摆）；退化的节点连续失败会把冷却乘性放大。
const FAIL_COOLDOWN: Duration = Duration::from_secs(12);
const MAX_COOLDOWN_MULTIPLIER: u32 = 4;
/// 只有足够大的成功段才更新吞吐权重，避免 tiny tail 段产生噪声。
const MIN_RATE_SAMPLE_BYTES: u64 = 256 * 1024;

struct NodeSlot {
    ip: IpAddr,
    client: Client,
    /// 单流吞吐 EWMA（字节/秒，按「每条连接」归一）。初始值是阶段二探测的
    /// 单流等效速率（4 流聚合 / 4），与成功回报的观测值同量纲。
    weight_bps: f64,
    /// 启动探测得到的单流速率基线（字节/秒），之后不再变化；用于给每条
    /// 租约设定与之匹配的「异常低速」判定下限，避免把慢链路整池误杀。
    probe_stream_bps: f64,
    /// 是否已有成功段样本。冷节点排名会打折。
    proven: bool,
    fail_streak: u32,
    active: usize,
    cooldown_until: Option<Instant>,
    bytes_done: u64,
}

/// 两个节点是否属于同一 /24（IPv4）——同网段的上游常是同一台边缘机，
/// 会同时限速/断流，不能作为彼此的高可用备份。
fn same_subnet(a: IpAddr, b: IpAddr) -> bool {
    match (a, b) {
        (IpAddr::V4(x), IpAddr::V4(y)) => {
            let (x, y) = (x.octets(), y.octets());
            x[0] == y[0] && x[1] == y[1] && x[2] == y[2]
        }
        (IpAddr::V6(x), IpAddr::V6(y)) => x.segments()[..6] == y.segments()[..6],
        _ => false,
    }
}

impl NodeSlot {
    fn healthy(&self, now: Instant) -> bool {
        self.cooldown_until.is_none_or(|until| now >= until)
    }

    fn rank_weight(&self) -> f64 {
        if self.proven {
            self.weight_bps.max(1.0)
        } else {
            (self.weight_bps * COLD_NODE_DISCOUNT).max(1.0)
        }
    }
}

struct PoolState {
    fallback: Client,
    nodes: Vec<NodeSlot>,
}

/// 多节点池；`nodes` 为空时即为单节点退化池（系统 DNS 客户端）。
pub struct NodePool {
    state: Arc<StdMutex<PoolState>>,
}

/// 一次段派工的节点租约。Drop 时归还该节点的并发槽位。
pub struct NodeLease {
    state: Arc<StdMutex<PoolState>>,
    client: Client,
    ip: Option<IpAddr>,
    index: Option<usize>,
    /// 本租约借出瞬间该节点的并发流数；成功回报时用它把“单流速率”
    /// 还原为节点聚合承载能力，避免把多流共享误判成节点退化。
    active_slots: usize,
    /// 本租约的「节点异常低速」判定下限（字节/秒），由节点探测单流速率导出。
    slow_floor_bps: f64,
}

impl NodeLease {
    pub fn client(&self) -> &Client {
        &self.client
    }

    /// 是否钉定节点（非 SYS）。钉定租约的错误可由协调器归因并重派。
    pub fn is_pinned(&self) -> bool {
        self.ip.is_some()
    }

    /// 诊断用节点描述。
    pub fn describe(&self) -> String {
        match self.ip {
            Some(ip) => ip.to_string(),
            None => "SYS".to_string(),
        }
    }

    /// 该租约上判定「节点异常低速」的速率下限（字节/秒）。
    /// 取节点探测单流速率的 25%，限制在 [0.5, 2.0] MB/s：健康节点单流在
    /// 10MB/s 量级（下限 2MB/s），慢链路按比例缩小下限，避免整池误判。
    pub fn slow_floor_bps(&self) -> f64 {
        self.slow_floor_bps
    }
}

/// 由节点探测单流速率导出异常低速下限。
fn derive_slow_floor(probe_stream_bps: f64) -> f64 {
    (probe_stream_bps * 0.25).clamp(500_000.0, 2_000_000.0)
}

impl Drop for NodeLease {
    fn drop(&mut self) {
        let Some(index) = self.index else {
            return;
        };
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(slot) = state.nodes.get_mut(index) {
            slot.active = slot.active.saturating_sub(1);
        }
    }
}

/// 探测全部候选上游，并构造多节点池。任何异常都安全退回单节点。
async fn probe_and_build_impl(
    fallback: Client,
    candidates: Vec<(IpAddr, Client)>,
    url: &str,
    spec: &RequestSpec,
    cancel: &CancellationToken,
) -> Arc<NodePool> {
    if candidates.len() < 2 || cancel.is_cancelled() {
        return NodePool::single(fallback);
    }

    let mut results: Vec<_> = stream::iter(candidates.into_iter().map(|(ip, client)| {
        let url = url.to_string();
        let spec = spec.clone();
        let cancel = cancel.clone();
        async move {
            let result = probe_node_range(
                &client,
                &url,
                &spec,
                &cancel,
                0,
                PROBE_BYTES,
                PROBE_TIMEOUT,
            )
            .await;
            (ip, client, result)
        }
    }))
    .buffer_unordered(PROBE_CONCURRENCY)
    .take(PROBE_SUCCESS_TARGET)
    .collect()
    .await;
    if cancel.is_cancelled() {
        return NodePool::single(fallback);
    }

    let mut nodes = Vec::with_capacity(results.len());
    let mut failures = 0usize;
    for (ip, client, result) in results.drain(..) {
        match result {
            Ok(rate_bps) if rate_bps.is_finite() && rate_bps > 0.0 => {
                nodes.push(NodeSlot {
                    ip,
                    client,
                    weight_bps: rate_bps,
                    probe_stream_bps: rate_bps,
                    proven: false,
                    fail_streak: 0,
                    active: 0,
                    cooldown_until: None,
                    bytes_done: 0,
                });
            }
            Ok(_) => failures += 1,
            Err(reason) => {
                failures += 1;
                log_info!("[cdn-pool] probe failed {}: {}", ip, reason);
            }
        }
    }
    if nodes.len() < 2 {
        log_info!(
            "[cdn-pool] probe kept {}/{} nodes; fallback to SYS",
            nodes.len(),
            failures + nodes.len()
        );
        return NodePool::single(fallback);
    }
    nodes.sort_by(|a, b| b.weight_bps.total_cmp(&a.weight_bps));
    // 第二轮让前 4 个候选各开 4 条并发流（合计 16 条，等同正式下载首波），
    // 按并发聚合吞吐选出真正能承载多连接的两个节点。
    nodes.truncate(STAGE2_CANDIDATES);
    let stage2_results: Vec<(NodeSlot, Result<f64, String>)> =
        join_all(nodes.into_iter().map(|slot| {
            let client = slot.client.clone();
            let url = url.to_string();
            let cancel = cancel.clone();
            async move {
                let started = Instant::now();
                let streams = join_all((0..STAGE2_STREAMS).map(|stream_idx| {
                    let client = client.clone();
                    let url = url.clone();
                    let cancel = cancel.clone();
                    let start =
                        STAGE2_OFFSET + stream_idx as u64 * STAGE2_STREAM_BYTES;
                    async move {
                        probe_node_range(
                            &client,
                            &url,
                            &spec,
                            &cancel,
                            start,
                            STAGE2_STREAM_BYTES,
                            STAGE2_TIMEOUT,
                        )
                        .await
                    }
                }))
                .await;
                let result = match streams.into_iter().collect::<Result<Vec<_>, _>>() {
                    Ok(_) => Ok((STAGE2_STREAMS as u64 * STAGE2_STREAM_BYTES) as f64
                        / started.elapsed().as_secs_f64().max(0.001)),
                    Err(e) => Err(e),
                };
                (slot, result)
            }
        }))
        .await;
    let mut verified = Vec::with_capacity(STAGE2_CANDIDATES);
    for (mut slot, result) in stage2_results {
        match result {
            Ok(rate) if rate.is_finite() && rate > 0.0 => {
                // 阶段二测的是 4 条并发流的聚合速率。统一折算成「单流等效
                // 速率」后再写入权重，与之后 report() 的单流观测 EWMA 同量纲；
                // 否则热节点权重（聚合×活跃流数）与冷节点（探测值）差一个
                // 数量级，故障切换时冷备份会被比例门限误杀。
                let per_stream = rate / STAGE2_STREAMS as f64;
                slot.weight_bps = per_stream;
                slot.probe_stream_bps = per_stream;
                verified.push(slot);
            }
            Err(reason) => {
                log_info!("[cdn-pool] stage2 failed {}: {}", slot.ip, reason);
            }
            Ok(_) => {}
        }
    }
    let mut nodes = verified;
    if nodes.len() < 2 {
        return NodePool::single(fallback);
    }
    nodes.sort_by(|a, b| b.weight_bps.total_cmp(&a.weight_bps));
    // 只保留探测权重达到头部 45% 的候选；弱节点留作全灭兜底没有意义，
    // 让它们进入轮换反而会制造尾段。
    let admission_floor = nodes[0].weight_bps * SECONDARY_NODE_MIN_RATIO;
    nodes.retain(|n| n.weight_bps >= admission_floor);
    if nodes.len() < 2 {
        return NodePool::single(fallback);
    }
    let top: Vec<String> = nodes
        .iter()
        .take(6)
        .map(|n| format!("{}:{:.1}MB/s(单流)", n.ip, n.weight_bps / 1_000_000.0))
        .collect();
    log_info!(
        "[cdn-pool] ready nodes={} probe_fail={} top=[{}]",
        nodes.len(),
        failures,
        top.join(", ")
    );
    Arc::new(NodePool {
        state: Arc::new(StdMutex::new(PoolState {
            fallback,
            nodes,
        })),
    })
}

async fn probe_node_range(
    client: &Client,
    url: &str,
    spec: &RequestSpec,
    cancel: &CancellationToken,
    start: u64,
    length: u64,
    timeout_limit: Duration,
) -> Result<f64, String> {
    let started = Instant::now();
    let req = crate::downloader::build_request(client, url, reqwest::Method::GET, spec)
        .header("Range", format!("bytes={start}-{}", start + length - 1));
    let resp = tokio::select! {
        _ = cancel.cancelled() => return Err("cancelled".to_string()),
        timeout = tokio::time::timeout(timeout_limit, req.send()) => {
            match timeout {
                Ok(Ok(resp)) => resp,
                Ok(Err(e)) => return Err(e.to_string()),
                Err(_) => return Err("probe header timeout".to_string()),
            }
        }
    };
    if resp.status() != reqwest::StatusCode::PARTIAL_CONTENT {
        return Err(format!("probe HTTP {}", resp.status().as_u16()));
    }
    let mut stream = resp.bytes_stream();
    let mut bytes = 0u64;
    loop {
        let next = tokio::select! {
            _ = cancel.cancelled() => return Err("cancelled".to_string()),
            timeout = tokio::time::timeout(timeout_limit, stream.next()) => {
                match timeout {
                    Ok(Some(Ok(chunk))) => Some(chunk),
                    Ok(Some(Err(e))) => return Err(e.to_string()),
                    Ok(None) => None,
                    Err(_) => return Err("probe body timeout".to_string()),
                }
            }
        };
        let Some(chunk) = next else {
            break;
        };
        bytes = bytes.saturating_add(chunk.len() as u64);
        if bytes > length * 2 {
            return Err("probe body exceeded requested range".to_string());
        }
    }
    if bytes != length {
        return Err(format!("probe short body {bytes}/{length}"));
    }
    let elapsed = started.elapsed().as_secs_f64().max(0.001);
    Ok(bytes as f64 / elapsed)
}

impl NodePool {
    /// 从已有探测权重直接构造节点池（用于进程内复用最近 5 分钟的排名）。
    pub fn from_scored(
        fallback: Client,
        candidates: Vec<(IpAddr, Client, f64)>,
    ) -> Arc<Self> {
        let mut scored: Vec<(IpAddr, Client, f64)> = candidates
            .into_iter()
            .filter(|(_, _, weight)| weight.is_finite() && *weight > 0.0)
            .collect();
        if scored.len() < 2 {
            return Self::single(fallback);
        }
        scored.sort_by(|a, b| b.2.total_cmp(&a.2));
        scored.truncate(8);
        let nodes: Vec<NodeSlot> = scored
            .into_iter()
            .map(|(ip, client, weight)| NodeSlot {
                ip,
                client,
                weight_bps: weight,
                probe_stream_bps: weight,
                proven: false,
                fail_streak: 0,
                active: 0,
                cooldown_until: None,
                bytes_done: 0,
            })
            .collect();
        if nodes.len() < 2 {
            return Self::single(fallback);
        }
        Arc::new(Self {
            state: Arc::new(StdMutex::new(PoolState { fallback, nodes })),
        })
    }

    /// 返回可按探测权重缓存的节点排名快照。
    pub fn ranked_nodes(&self) -> Vec<(IpAddr, f64)> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut ranked: Vec<(IpAddr, f64)> = state
            .nodes
            .iter()
            .map(|slot| (slot.ip, slot.weight_bps))
            .collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
        ranked
    }

    /// 探测全部候选上游并构造多节点池；异常时返回单节点退化池。
    pub async fn probe_and_build(
        fallback: Client,
        candidates: Vec<(IpAddr, Client)>,
        url: &str,
        spec: &RequestSpec,
        cancel: &CancellationToken,
    ) -> Arc<Self> {
        probe_and_build_impl(fallback, candidates, url, spec, cancel).await
    }

    /// 单节点退化：包裹现有任务 client，无钉定，行为与原实现一致。
    pub fn single(client: Client) -> Arc<Self> {
        Arc::new(Self {
            state: Arc::new(StdMutex::new(PoolState {
                fallback: client,
                nodes: Vec::new(),
            })),
        })
    }

    /// 是否多节点池。
    pub fn is_multi(&self) -> bool {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.nodes.len() >= 2
    }

    /// 租借一个节点。在健康节点里先选排名第一的节点，再优先选一个【不同
    /// /24 网段】的次强节点组成活跃槽位（同网段两台边缘常同时退化/限速，
    /// 实测同 /24 双节点在 700MB 后双双跌到 <1MB/s），只有缺少跨网段候选
    /// 时才退回同网段第二名。全部不可用则返回 SYS 回退租约。
    pub fn lease(self: &Arc<Self>) -> NodeLease {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.nodes.is_empty() {
            let client = state.fallback.clone();
            return NodeLease {
                state: self.state.clone(),
                client,
                ip: None,
                index: None,
                active_slots: 0,
                slow_floor_bps: 0.0,
            };
        }

        let now = Instant::now();
        let mut contenders: Vec<(usize, f64)> = state
            .nodes
            .iter()
            .enumerate()
            .filter(|(_, slot)| slot.healthy(now))
            .map(|(idx, slot)| (idx, slot.rank_weight()))
            .collect();
        contenders.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

        // 活跃槽位挑选：头部节点 + 跨网段备份优先。
        let mut live: Vec<(usize, f64)> = Vec::with_capacity(LIVE_NODE_SLOTS);
        if let Some(&first) = contenders.first() {
            let top_weight = first.1;
            let floor = top_weight * SECONDARY_NODE_MIN_RATIO;
            live.push(first);
            while live.len() < LIVE_NODE_SLOTS {
                // 先尝试跨网段且过门限的候选；没有再接受同网段过门限的候选。
                let diverse = contenders.iter().copied().find(|(idx, w)| {
                    !live.iter().any(|(l, _)| l == idx)
                        && *w >= floor
                        && live
                            .iter()
                            .all(|(l, _)| !same_subnet(state.nodes[*l].ip, state.nodes[*idx].ip))
                });
                let pick = diverse.or_else(|| {
                    contenders
                        .iter()
                        .copied()
                        .find(|(idx, w)| !live.iter().any(|(l, _)| l == idx) && *w >= floor)
                });
                match pick {
                    Some((idx, w)) => live.push((idx, w)),
                    None => break,
                }
            }
        }

        // 16 条连接在两个活跃节点上按 8/8 交替，实测稳态 157~159 MB/s。
        // 探针权重只负责选出健康的头部节点，不再按权重比例把连接偏斜成
        // 10:6：既浪费另一节点的并发承载，也让高权重节点先进入长连接限速区。
        // 活跃连接数相同才用权重决胜。
        let chosen = live
            .into_iter()
            .min_by(|(ia, wa), (ib, wb)| {
                let active_a = state.nodes[*ia].active;
                let active_b = state.nodes[*ib].active;
                active_a
                    .cmp(&active_b)
                    .then_with(|| wb.total_cmp(wa))
                    .then_with(|| ia.cmp(ib))
            })
            .map(|(idx, _)| idx);

        let Some(index) = chosen else {
            let client = state.fallback.clone();
            return NodeLease {
                state: self.state.clone(),
                client,
                ip: None,
                index: None,
                active_slots: 0,
                slow_floor_bps: 0.0,
            };
        };
        let slot = &mut state.nodes[index];
        slot.active = slot.active.saturating_add(1);
        let active_slots = slot.active;
        let client = slot.client.clone();
        let ip = Some(slot.ip);
        let slow_floor_bps = derive_slow_floor(slot.probe_stream_bps);
        NodeLease {
            state: self.state.clone(),
            client,
            ip,
            index: Some(index),
            active_slots,
            slow_floor_bps,
        }
    }

    /// 段级健康度回报：成功更新单流 EWMA；失败降权并短期熔断该节点。
    pub fn report(
        &self,
        lease: &NodeLease,
        bytes: u64,
        elapsed: Duration,
        outcome: Result<(), &DownloadError>,
    ) {
        let Some(index) = lease.index else {
            return;
        };
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(slot) = state.nodes.get_mut(index) else {
            return;
        };
        match outcome {
            Ok(()) => {
                slot.fail_streak = 0;
                slot.cooldown_until = None;
                slot.bytes_done = slot.bytes_done.saturating_add(bytes);
                if bytes >= MIN_RATE_SAMPLE_BYTES && !elapsed.is_zero() {
                    // 单流实测速率（字节/秒）。权重统一在「单流」量纲上比较，
                    // 不再乘 active_slots：节点上并发流越多、单流速率自然越低，
                    // 乘回去会让权重随并发数剧烈跳动且与冷节点探测值不可比。
                    let observed_stream = bytes as f64 / elapsed.as_secs_f64();
                    if observed_stream.is_finite() && observed_stream > 0.0 {
                        // 首样本更多采信刚观察到的真实段吞吐；之后平滑，避免
                        // 单段长尾或一次缓存命中让权重剧烈跳动。
                        let keep = if slot.proven { 0.55 } else { 0.35 };
                        slot.weight_bps = keep * slot.weight_bps + (1.0 - keep) * observed_stream;
                        slot.proven = true;
                    }
                }
            }
            Err(e) => {
                slot.fail_streak = slot.fail_streak.saturating_add(1);
                slot.proven = true;
                slot.weight_bps = (slot.weight_bps
                    * if slot.fail_streak == 1 { 0.55 } else { 0.25 })
                .max(1.0);
                // 单条连接偶发低速不等于整节点坏；先降权观察，第二次可归因
                // 失败才熔断，防止一个慢流把仍在满速工作的节点整批踢掉。
                if slot.fail_streak >= 2 {
                    let mult = slot.fail_streak.min(MAX_COOLDOWN_MULTIPLIER);
                    slot.cooldown_until = Some(Instant::now() + FAIL_COOLDOWN * mult);
                    log_info!(
                        "[cdn-pool] node {} cooldown (streak {}): {}",
                        slot.ip,
                        slot.fail_streak,
                        e
                    );
                } else {
                    log_info!(
                        "[cdn-pool] node {} isolated slow flow (streak 1): {}",
                        slot.ip,
                        e
                    );
                }
            }
        }
    }
}

/// 钉定节点上可归因于线路/节点的错误。写盘 I/O、Range 协议硬失败与取消
/// 不在此列，分别走原有本地错误、单流回退与取消语义。
pub fn is_node_attributable(e: &DownloadError) -> bool {
    match e {
        DownloadError::Request(_) => true,
        DownloadError::Other(msg) => {
            msg.contains("stalled")
                || msg.contains("truncated")
                || msg.contains("ETag mismatch")
                || msg.contains("Last-Modified mismatch")
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_pool(weights: &[f64]) -> Arc<NodePool> {
        let nodes = weights
            .iter()
            .enumerate()
            .map(|(i, weight)| NodeSlot {
                ip: IpAddr::from([192, 0, 2, (i + 1) as u8]),
                client: Client::builder().build().unwrap(),
                weight_bps: *weight,
                probe_stream_bps: *weight,
                proven: false,
                fail_streak: 0,
                active: 0,
                cooldown_until: None,
                bytes_done: 0,
            })
            .collect();
        Arc::new(NodePool {
            state: Arc::new(StdMutex::new(PoolState {
                fallback: Client::builder().build().unwrap(),
                nodes,
            })),
        })
    }

    #[test]
    fn single_pool_is_sys_and_never_pinned() {
        let pool = NodePool::single(Client::builder().build().unwrap());
        assert!(!pool.is_multi());
        let lease = pool.lease();
        assert!(!lease.is_pinned());
        assert_eq!(lease.describe(), "SYS");
    }

    #[test]
    fn multi_pool_spreads_across_top_two_and_drop_releases_slots() {
        let pool = make_pool(&[100.0, 90.0, 50.0, 10.0]);
        assert!(pool.is_multi());
        let mut leases = Vec::new();
        for _ in 0..10 {
            leases.push(pool.lease());
        }
        let counts = {
            let state = pool.state.lock().unwrap();
            state.nodes.iter().map(|n| n.active).collect::<Vec<_>>()
        };
        assert_eq!(counts, vec![5, 5, 0, 0]);
        drop(leases);
        let state = pool.state.lock().unwrap();
        assert!(state.nodes.iter().all(|n| n.active == 0));
    }

    #[test]
    fn failed_node_cools_and_reserve_takes_its_place() {
        let pool = make_pool(&[100.0, 90.0, 80.0, 10.0]);
        let lease = pool.lease();
        let failed_index = lease.index.unwrap();
        let err = DownloadError::Other("segment 1 stalled".to_string());
        pool.report(&lease, 0, Duration::from_secs(1), Err(&err));
        pool.report(&lease, 0, Duration::from_secs(1), Err(&err));
        drop(lease);
        let next = pool.lease();
        assert_ne!(next.index, Some(failed_index));
        let reserve = pool.lease();
        assert_eq!(reserve.index, Some(2));
        let state = pool.state.lock().unwrap();
        assert!(state.nodes[failed_index].cooldown_until.is_some());
        assert_eq!(state.nodes[2].active, 1);
    }

    #[test]
    fn weak_second_node_is_excluded_from_initial_split() {
        let pool = make_pool(&[100.0, 40.0, 30.0]);
        let leases: Vec<_> = (0..8).map(|_| pool.lease()).collect();
        let state = pool.state.lock().unwrap();
        assert_eq!(state.nodes[0].active, 8);
        assert_eq!(state.nodes[1].active, 0);
        drop(state);
        drop(leases);
    }

    #[test]
    fn lease_prefers_diverse_subnet_over_same_subnet_runner_up() {
        // 前两名同属 171.108.213.0/24（同一台边缘机，会同时退化），
        // 第三名在另一 /24 且过门限：活跃槽位应选第 1 + 第 3，而不是前两名。
        let fallback = Client::builder().build().unwrap();
        let mk = |ip: [u8; 4], w: f64| NodeSlot {
            ip: IpAddr::from(ip),
            client: Client::builder().build().unwrap(),
            weight_bps: w,
            probe_stream_bps: w,
            proven: false,
            fail_streak: 0,
            active: 0,
            cooldown_until: None,
            bytes_done: 0,
        };
        let nodes = vec![
            mk([171, 108, 213, 73], 150.0),
            mk([171, 108, 213, 85], 140.0),
            mk([171, 105, 192, 206], 120.0),
        ];
        let pool = Arc::new(NodePool {
            state: Arc::new(StdMutex::new(PoolState { fallback, nodes })),
        });
        let leases: Vec<_> = (0..8).map(|_| pool.lease()).collect();
        let state = pool.state.lock().unwrap();
        assert_eq!(state.nodes[0].active, 4);
        assert_eq!(state.nodes[1].active, 0);
        assert_eq!(state.nodes[2].active, 4);
        drop(state);
        drop(leases);
    }

    #[test]
    fn cooled_primary_hands_slots_to_reserve_not_single_node() {
        // 头名冷却后，剩余 3 台（同 /24 的第二 + 另一 /24 的备用）里应选出
        // 跨网段的两台继续分流，而不是因量纲不一致被 45% 门限压成单节点。
        let pool = make_pool(&[100.0, 90.0, 80.0, 70.0]);
        let first = pool.lease();
        let idx = first.index.unwrap();
        let err = DownloadError::Other("segment 1 stalled".to_string());
        pool.report(&first, 0, Duration::from_secs(1), Err(&err));
        pool.report(&first, 0, Duration::from_secs(1), Err(&err));
        drop(first);
        let leases: Vec<_> = (0..4).map(|_| pool.lease()).collect();
        let state = pool.state.lock().unwrap();
        assert!(state.nodes[idx].active == 0);
        let used: Vec<usize> = state
            .nodes
            .iter()
            .enumerate()
            .filter(|(_, n)| n.active > 0)
            .map(|(i, _)| i)
            .collect();
        // make_pool 的 IP 都在同一 /24（192.0.2.x），退回同网段填充：
        // 至少应有 2 台节点分担（不再被压成单节点）。
        assert_eq!(used.len(), 2, "used={used:?}");
        assert_eq!(state.nodes[idx].cooldown_until.is_some(), true);
    }

    #[test]
    fn slow_floor_scales_with_probe_rate_and_is_clamped() {
        assert!((derive_slow_floor(8_000_000.0) - 2_000_000.0).abs() < 1.0);
        assert!((derive_slow_floor(4_000_000.0) - 1_000_000.0).abs() < 1.0);
        assert!((derive_slow_floor(10_000_000.0) - 2_000_000.0).abs() < 1.0);
        assert!((derive_slow_floor(500_000.0) - 500_000.0).abs() < 1.0);
    }

    #[test]
    fn cached_scored_nodes_rebuild_multi_pool() {
        let fallback = Client::builder().build().unwrap();
        let candidates = vec![
            (
                IpAddr::from([192, 0, 2, 1]),
                Client::builder().build().unwrap(),
                10.0,
            ),
            (
                IpAddr::from([192, 0, 2, 2]),
                Client::builder().build().unwrap(),
                8.0,
            ),
        ];
        let pool = NodePool::from_scored(fallback, candidates);
        assert!(pool.is_multi());
        assert_eq!(pool.ranked_nodes().len(), 2);
    }

    #[test]
    fn all_failed_nodes_fall_back_to_sys() {
        let pool = make_pool(&[100.0, 90.0]);
        let l0 = pool.lease();
        let l1 = pool.lease();
        let err = DownloadError::Other("segment 1 truncated".to_string());
        for lease in [&l0, &l1] {
            pool.report(lease, 0, Duration::from_secs(1), Err(&err));
            pool.report(lease, 0, Duration::from_secs(1), Err(&err));
        }
        drop(l0);
        drop(l1);
        let fallback = pool.lease();
        assert!(!fallback.is_pinned());
        assert_eq!(fallback.describe(), "SYS");
    }

    #[test]
    fn attributable_errors_exclude_local_io_and_cancel() {
        assert!(is_node_attributable(&DownloadError::Other(
            "segment 3 stalled: no data received for 5s".to_string()
        )));
        assert!(is_node_attributable(&DownloadError::Other(
            "segment 3 truncated: received 1 bytes".to_string()
        )));
        assert!(!is_node_attributable(&DownloadError::Cancelled));
        assert!(!is_node_attributable(&DownloadError::Other(
            "local precondition failed".to_string()
        )));
    }
}
