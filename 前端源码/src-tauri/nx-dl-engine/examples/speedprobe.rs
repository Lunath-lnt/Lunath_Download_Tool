use futures_util::StreamExt;
use std::time::{Duration, Instant};

const URL: &str = "https://op-file.preternatural.cc/pntlpro/apk/winsetup_official_win_901_1.34.30.2.exe";
const SIZE: u64 = 977_429_976;

#[tokio::main]
async fn main() {
    let n: usize = std::env::var("N").ok().and_then(|s| s.parse().ok()).unwrap_or(24);
    let plain = std::env::var("PLAIN").map(|v| v == "1").unwrap_or(false);
    let client = if plain {
        reqwest::Client::new()
    } else {
        let mut b = reqwest::Client::builder()
            .user_agent("LunathBox-DL/1.0")
            .danger_accept_invalid_certs(false)
            .http1_only()
            .tcp_nodelay(true)
            .tcp_keepalive(Duration::from_secs(60))
            .redirect(reqwest::redirect::Policy::limited(30))
            .connect_timeout(Duration::from_secs(10))
            .pool_idle_timeout(Duration::from_secs(600))
            .pool_max_idle_per_host(64)
            .cookie_store(true)
            .default_headers({
                let mut h = reqwest::header::HeaderMap::new();
                h.insert(reqwest::header::ACCEPT_ENCODING, reqwest::header::HeaderValue::from_static("identity"));
                h
            });
        if std::env::var("NOPROXY").map(|v| v == "1").unwrap_or(false) {
            b = b.no_proxy();
        }
        b.build().expect("client")
    };
    let part = SIZE / n as u64;
    let total = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let t0 = Instant::now();
    let mut handles = Vec::new();
    for i in 0..n {
        let c = client.clone();
        let tot = total.clone();
        let a = i as u64 * part;
        let b = if i == n - 1 { SIZE - 1 } else { a + part - 1 };
        handles.push(tokio::spawn(async move {
            let st = Instant::now();
            let mut got = 0u64;
            let resp = c
                .get(URL)
                .header(reqwest::header::RANGE, format!("bytes={a}-{b}"))
                .send()
                .await;
            match resp {
                Ok(r) => {
                    let status = r.status();
                    if !(status.is_success()) {
                        eprintln!("conn{i} status {status}");
                        return (i, got, st.elapsed().as_secs_f64());
                    }
                    let mut s = r.bytes_stream();
                    while let Some(chunk) = s.next().await {
                        match chunk {
                            Ok(v) => { got += v.len() as u64; tot.fetch_add(v.len() as u64, std::sync::atomic::Ordering::Relaxed); }
                            Err(e) => { eprintln!("conn{i} err {e}"); break; }
                        }
                    }
                }
                Err(e) => eprintln!("conn{i} send err {e}"),
            }
            (i, got, st.elapsed().as_secs_f64())
        }));
    }
    let mut per = Vec::new();
    for h in handles { if let Ok(v) = h.await { per.push(v); } }
    let wall = t0.elapsed().as_secs_f64();
    let tot = total.load(std::sync::atomic::Ordering::Relaxed);
    per.sort_by_key(|p| p.0);
    println!("N={} plain={} bytes={} wall={:.2}s avg={:.1} MB/s", n, plain, tot, wall, tot as f64 / wall / 1e6);
    for p in per.iter().take(3).chain(per.iter().skip(n.saturating_sub(2))) {
        println!("  conn{}: {:.1} MB in {:.2}s = {:.2} MB/s", p.0, p.1 as f64 / 1e6, p.2, p.1 as f64 / p.2.max(0.001) / 1e6);
    }
}
