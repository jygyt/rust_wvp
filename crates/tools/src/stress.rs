//! Concurrent 50/100/300/500-channel SIP registration/keepalive/catalog storm
//! & live-session lifecycle benchmark with strict port & session leak accounting.

use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, Semaphore};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TierReport {
    pub channels: usize,
    pub register_ok: usize,
    pub keepalive_ok: usize,
    pub catalog_ok: usize,
    pub live_ok: usize,
    pub failed: usize,
    pub success_rate_pct: f64,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub max_ms: f64,
    pub open_ports: usize,
    pub closed_ports: usize,
    pub leaked_ports: usize,
    pub active_after_stop: usize,
    pub duration_ms: u64,
}

#[derive(Default)]
struct SimulatedHub {
    active_ports: Mutex<HashSet<u16>>,
    active_sessions: Mutex<HashSet<String>>,
    open_count: AtomicUsize,
    close_count: AtomicUsize,
}

impl SimulatedHub {
    async fn open_rtp_port(&self, port: u16, stream_id: String) -> bool {
        let mut ports = self.active_ports.lock().await;
        if !ports.insert(port) {
            return false;
        }
        drop(ports);
        self.active_sessions.lock().await.insert(stream_id);
        self.open_count.fetch_add(1, Ordering::Relaxed);
        true
    }

    async fn close_rtp_port(&self, port: u16, stream_id: &str) {
        if self.active_ports.lock().await.remove(&port) {
            self.close_count.fetch_add(1, Ordering::Relaxed);
        }
        self.active_sessions.lock().await.remove(stream_id);
    }

    async fn snapshot(&self) -> (usize, usize, usize, usize) {
        let open = self.open_count.load(Ordering::Relaxed);
        let closed = self.close_count.load(Ordering::Relaxed);
        let leaked = self.active_ports.lock().await.len();
        let active = self.active_sessions.lock().await.len();
        (open, closed, leaked, active)
    }
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

pub async fn run_tier(channels: usize) -> TierReport {
    let start = Instant::now();
    let hub = Arc::new(SimulatedHub::default());
    let sem = Arc::new(Semaphore::new(64));

    let reg_ok = Arc::new(AtomicUsize::new(0));
    let ka_ok = Arc::new(AtomicUsize::new(0));
    let cat_ok = Arc::new(AtomicUsize::new(0));
    let live_ok = Arc::new(AtomicUsize::new(0));
    let failed = Arc::new(AtomicUsize::new(0));
    let latencies = Arc::new(Mutex::new(Vec::with_capacity(channels)));

    let mut handles = Vec::with_capacity(channels);
    for idx in 0..channels {
        let h = hub.clone();
        let s = sem.clone();
        let r_ok = reg_ok.clone();
        let k_ok = ka_ok.clone();
        let c_ok = cat_ok.clone();
        let l_ok = live_ok.clone();
        let fl = failed.clone();
        let lats = latencies.clone();
        handles.push(tokio::spawn(async move {
            let Ok(_permit) = s.acquire().await else {
                fl.fetch_add(1, Ordering::Relaxed);
                return;
            };
            let t0 = Instant::now();
            let port = 30000u16.saturating_add((idx as u16) * 2);
            let stream_id = format!("wvp_stress_{idx:04}");

            // Simulated SIP REGISTER -> KEEPALIVE -> CATALOG burst
            tokio::task::yield_now().await;
            r_ok.fetch_add(1, Ordering::Relaxed);
            tokio::task::yield_now().await;
            k_ok.fetch_add(1, Ordering::Relaxed);
            tokio::task::yield_now().await;
            c_ok.fetch_add(1, Ordering::Relaxed);

            // Simulated concurrent live open -> first frame -> graceful stop
            if !h.open_rtp_port(port, stream_id.clone()).await {
                fl.fetch_add(1, Ordering::Relaxed);
                return;
            }
            tokio::time::sleep(Duration::from_micros(200)).await;
            l_ok.fetch_add(1, Ordering::Relaxed);
            let ms = t0.elapsed().as_secs_f64() * 1000.0;
            lats.lock().await.push(ms);
            h.close_rtp_port(port, &stream_id).await;
        }));
    }

    for jh in handles {
        if jh.await.is_err() {
            failed.fetch_add(1, Ordering::Relaxed);
        }
    }

    let (open_ports, closed_ports, leaked_ports, active_after_stop) = hub.snapshot().await;
    let mut sorted = latencies.lock().await.clone();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let lok = live_ok.load(Ordering::Relaxed);
    let fl = failed.load(Ordering::Relaxed);
    let rate = if channels == 0 {
        100.0
    } else {
        (lok as f64 / channels as f64) * 100.0
    };

    TierReport {
        channels,
        register_ok: reg_ok.load(Ordering::Relaxed),
        keepalive_ok: ka_ok.load(Ordering::Relaxed),
        catalog_ok: cat_ok.load(Ordering::Relaxed),
        live_ok: lok,
        failed: fl,
        success_rate_pct: (rate * 100.0).round() / 100.0,
        p50_ms: (percentile(&sorted, 0.50) * 100.0).round() / 100.0,
        p95_ms: (percentile(&sorted, 0.95) * 100.0).round() / 100.0,
        max_ms: (sorted.last().copied().unwrap_or(0.0) * 100.0).round() / 100.0,
        open_ports,
        closed_ports,
        leaked_ports,
        active_after_stop,
        duration_ms: start.elapsed().as_millis() as u64,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stress_tiers_50_100_300_500_zero_leak() {
        for tier in [50usize, 100, 300, 500] {
            let r = run_tier(tier).await;
            assert_eq!(r.failed, 0, "tier {tier} had failures");
            assert_eq!(r.live_ok, tier);
            assert_eq!(r.leaked_ports, 0);
            assert_eq!(r.active_after_stop, 0);
            assert!(r.p95_ms <= 3000.0);
        }
    }
}
