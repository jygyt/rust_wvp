//! Structured tracing correlation with secret redaction & Prometheus 0.0.4 metrics registry.
use std::{
    fmt::Write as _,
    sync::{
        Arc, Once,
        atomic::{AtomicU64, Ordering},
    },
};
use tracing::{
    Event, Metadata, Subscriber,
    field::{Field, Visit},
    span::{Attributes, Id, Record},
};

#[derive(Default)]
struct MetricsInner {
    sip_tx_total: AtomicU64,
    sip_tx_success: AtomicU64,
    sip_tx_duration_ms_sum: AtomicU64,
    record_write_errors: AtomicU64,
    http_requests_total: AtomicU64,
}

#[derive(Default, Clone)]
pub struct Metrics(Arc<MetricsInner>);

#[derive(Clone, Debug, Default)]
pub struct MetricsSnapshot {
    pub devices_total: u64,
    pub devices_online: u64,
    pub rtp_ports_free: u64,
    pub media_nodes_online: u64,
    pub media_nodes_offline: u64,
    pub live_sources_active: u64,
    pub live_viewers_active: u64,
    pub cloud_records_bytes: u64,
    pub cloud_storage_alert: bool,
    pub cascade_sessions_active: u64,
    pub alarms_pending: u64,
}

impl Metrics {
    pub fn record_sip_tx(&self, success: bool, duration_ms: u64) {
        self.0.sip_tx_total.fetch_add(1, Ordering::Relaxed);
        if success {
            self.0.sip_tx_success.fetch_add(1, Ordering::Relaxed);
        }
        self.0
            .sip_tx_duration_ms_sum
            .fetch_add(duration_ms, Ordering::Relaxed);
    }

    pub fn record_write_error(&self) {
        self.0.record_write_errors.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_http_request(&self) {
        self.0.http_requests_total.fetch_add(1, Ordering::Relaxed);
    }

    pub fn render_prometheus(&self, snap: &MetricsSnapshot) -> String {
        let sip_total = self.0.sip_tx_total.load(Ordering::Relaxed);
        let sip_ok = self.0.sip_tx_success.load(Ordering::Relaxed);
        let sip_dur_sum = self.0.sip_tx_duration_ms_sum.load(Ordering::Relaxed);
        let rec_errs = self.0.record_write_errors.load(Ordering::Relaxed);
        let http_reqs = self.0.http_requests_total.load(Ordering::Relaxed);

        let online_ratio = if snap.devices_total == 0 {
            0.0
        } else {
            snap.devices_online as f64 / snap.devices_total as f64
        };
        let sip_ratio = if sip_total == 0 {
            1.0
        } else {
            sip_ok as f64 / sip_total as f64
        };

        let mut out = String::with_capacity(1536);
        let _ = writeln!(
            out,
            "# HELP wvp_devices_total Total registered GB28181 devices"
        );
        let _ = writeln!(out, "# TYPE wvp_devices_total gauge");
        let _ = writeln!(out, "wvp_devices_total {}", snap.devices_total);
        let _ = writeln!(out, "# HELP wvp_devices_online Online GB28181 devices");
        let _ = writeln!(out, "# TYPE wvp_devices_online gauge");
        let _ = writeln!(out, "wvp_devices_online {}", snap.devices_online);
        let _ = writeln!(
            out,
            "# HELP wvp_device_online_ratio Device online ratio (0-1)"
        );
        let _ = writeln!(out, "# TYPE wvp_device_online_ratio gauge");
        let _ = writeln!(out, "wvp_device_online_ratio {online_ratio}");

        let _ = writeln!(
            out,
            "# HELP wvp_sip_transactions_total Total SIP transactions processed"
        );
        let _ = writeln!(out, "# TYPE wvp_sip_transactions_total counter");
        let _ = writeln!(out, "wvp_sip_transactions_total {sip_total}");
        let _ = writeln!(
            out,
            "# HELP wvp_sip_transactions_success_total Successful SIP transactions"
        );
        let _ = writeln!(out, "# TYPE wvp_sip_transactions_success_total counter");
        let _ = writeln!(out, "wvp_sip_transactions_success_total {sip_ok}");
        let _ = writeln!(
            out,
            "# HELP wvp_sip_transaction_success_ratio SIP transaction success ratio"
        );
        let _ = writeln!(out, "# TYPE wvp_sip_transaction_success_ratio gauge");
        let _ = writeln!(out, "wvp_sip_transaction_success_ratio {sip_ratio}");
        let _ = writeln!(
            out,
            "# HELP wvp_sip_transaction_duration_ms_sum Sum of SIP transaction durations in ms"
        );
        let _ = writeln!(out, "# TYPE wvp_sip_transaction_duration_ms_sum counter");
        let _ = writeln!(out, "wvp_sip_transaction_duration_ms_sum {sip_dur_sum}");
        let _ = writeln!(
            out,
            "# HELP wvp_sip_transaction_duration_ms_count Count of SIP transaction durations"
        );
        let _ = writeln!(out, "# TYPE wvp_sip_transaction_duration_ms_count counter");
        let _ = writeln!(out, "wvp_sip_transaction_duration_ms_count {sip_total}");

        let _ = writeln!(
            out,
            "# HELP wvp_rtp_ports_free Free RTP ports across healthy media nodes"
        );
        let _ = writeln!(out, "# TYPE wvp_rtp_ports_free gauge");
        let _ = writeln!(out, "wvp_rtp_ports_free {}", snap.rtp_ports_free);
        let _ = writeln!(out, "# HELP wvp_media_nodes_online Online media nodes");
        let _ = writeln!(out, "# TYPE wvp_media_nodes_online gauge");
        let _ = writeln!(out, "wvp_media_nodes_online {}", snap.media_nodes_online);
        let _ = writeln!(out, "# HELP wvp_media_nodes_offline Offline media nodes");
        let _ = writeln!(out, "# TYPE wvp_media_nodes_offline gauge");
        let _ = writeln!(out, "wvp_media_nodes_offline {}", snap.media_nodes_offline);

        let _ = writeln!(
            out,
            "# HELP wvp_live_sources_active Active live source streams"
        );
        let _ = writeln!(out, "# TYPE wvp_live_sources_active gauge");
        let _ = writeln!(out, "wvp_live_sources_active {}", snap.live_sources_active);
        let _ = writeln!(out, "# HELP wvp_live_viewers_active Active live viewers");
        let _ = writeln!(out, "# TYPE wvp_live_viewers_active gauge");
        let _ = writeln!(out, "wvp_live_viewers_active {}", snap.live_viewers_active);

        let _ = writeln!(
            out,
            "# HELP wvp_record_write_errors_total Cloud recording index or write errors"
        );
        let _ = writeln!(out, "# TYPE wvp_record_write_errors_total counter");
        let _ = writeln!(out, "wvp_record_write_errors_total {rec_errs}");
        let _ = writeln!(
            out,
            "# HELP wvp_cloud_records_bytes Total local cloud recording bytes"
        );
        let _ = writeln!(out, "# TYPE wvp_cloud_records_bytes gauge");
        let _ = writeln!(out, "wvp_cloud_records_bytes {}", snap.cloud_records_bytes);
        let _ = writeln!(
            out,
            "# HELP wvp_cloud_storage_alert High watermark storage alert (0 or 1)"
        );
        let _ = writeln!(out, "# TYPE wvp_cloud_storage_alert gauge");
        let _ = writeln!(
            out,
            "wvp_cloud_storage_alert {}",
            u8::from(snap.cloud_storage_alert)
        );

        let _ = writeln!(
            out,
            "# HELP wvp_cascade_sessions_active Active parent cascade push sessions"
        );
        let _ = writeln!(out, "# TYPE wvp_cascade_sessions_active gauge");
        let _ = writeln!(
            out,
            "wvp_cascade_sessions_active {}",
            snap.cascade_sessions_active
        );
        let _ = writeln!(out, "# HELP wvp_alarms_pending Unconfirmed pending alarms");
        let _ = writeln!(out, "# TYPE wvp_alarms_pending gauge");
        let _ = writeln!(out, "wvp_alarms_pending {}", snap.alarms_pending);
        let _ = writeln!(
            out,
            "# HELP wvp_http_requests_total Total API HTTP requests handled"
        );
        let _ = writeln!(out, "# TYPE wvp_http_requests_total counter");
        let _ = writeln!(out, "wvp_http_requests_total {http_reqs}");
        out
    }
}

/// Scrubs credentials, tokens, secrets, cookies, and embedded URL passwords from log text.
pub fn redact_sensitive(input: &str) -> String {
    let mut out = scrub_url_userinfo(input);
    for key in [
        "password",
        "secret",
        "token",
        "authorization",
        "cookie",
        "nonce",
        "publish_key",
        "x-wvp-hook",
    ] {
        out = scrub_kv(&out, key);
    }
    out
}

fn scrub_url_userinfo(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(scheme_pos) = rest.find("://") {
        let after_scheme = scheme_pos + 3;
        out.push_str(&rest[..after_scheme]);
        let tail = &rest[after_scheme..];
        let delim = tail
            .find(|c: char| c.is_whitespace() || matches!(c, '/' | '?' | '"' | '\'' | ',' | ')'))
            .unwrap_or(tail.len());
        let auth_part = &tail[..delim];
        if let Some(at_pos) = auth_part.rfind('@') {
            out.push_str("[REDACTED]@");
            out.push_str(&auth_part[at_pos + 1..]);
        } else {
            out.push_str(auth_part);
        }
        rest = &tail[delim..];
    }
    out.push_str(rest);
    out
}

fn scrub_kv(input: &str, key: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0usize;
    let key_len = key.len();
    while let Some(rel) = lower[cursor..].find(key) {
        let start = cursor + rel;
        let after = start + key_len;
        let boundary_ok = start == 0
            || !input.as_bytes()[start - 1].is_ascii_alphanumeric()
                && input.as_bytes()[start - 1] != b'_';
        let sep_byte = input.as_bytes().get(after).copied();
        if boundary_ok && matches!(sep_byte, Some(b'=' | b':')) {
            out.push_str(&input[cursor..=after]);
            let mut vstart = after + 1;
            while input
                .as_bytes()
                .get(vstart)
                .is_some_and(|b| *b == b' ' || *b == b'"' || *b == b'\'')
            {
                vstart += 1;
            }
            let vend = input[vstart..]
                .find(|c: char| {
                    c.is_whitespace() || matches!(c, '&' | ';' | ',' | '"' | '\'' | ')' | '}')
                })
                .map(|p| vstart + p)
                .unwrap_or(input.len());
            out.push_str("[REDACTED]");
            cursor = vend;
        } else {
            out.push_str(&input[cursor..after]);
            cursor = after;
        }
    }
    out.push_str(&input[cursor..]);
    out
}

struct FieldFmt(String);

impl Visit for FieldFmt {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        let raw = format!("{value:?}");
        let clean = redact_sensitive(&raw);
        let _ = write!(self.0, " {}={}", field.name(), clean);
    }
    fn record_str(&mut self, field: &Field, value: &str) {
        let clean = redact_sensitive(value);
        let _ = write!(self.0, " {}={}", field.name(), clean);
    }
}

struct RedactingSubscriber {
    next_id: AtomicU64,
}

impl Subscriber for RedactingSubscriber {
    fn enabled(&self, meta: &Metadata<'_>) -> bool {
        *meta.level() <= tracing::Level::INFO
    }
    fn new_span(&self, _span: &Attributes<'_>) -> Id {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed).max(1);
        Id::from_u64(id)
    }
    fn record(&self, _span: &Id, _values: &Record<'_>) {}
    fn record_follows_from(&self, _span: &Id, _follows: &Id) {}
    fn event(&self, event: &Event<'_>) {
        let mut fmt = FieldFmt(String::new());
        event.record(&mut fmt);
        eprintln!(
            "[{}] {}{}",
            event.metadata().level(),
            event.metadata().target(),
            fmt.0
        );
    }
    fn enter(&self, _span: &Id) {}
    fn exit(&self, _span: &Id) {}
}

static INIT_TRACING: Once = Once::new();

pub fn install_redacting_tracing() {
    INIT_TRACING.call_once(|| {
        let _ = tracing::subscriber::set_global_default(RedactingSubscriber {
            next_id: AtomicU64::new(1),
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_secrets_and_renders_prometheus() {
        let clean = redact_sensitive(
            "req=1 rtsp://u:Pass123@10.0.0.1/live?token=tok999&password=pw1 secret=xyz",
        );
        assert!(!clean.contains("Pass123"), "{clean}");
        assert!(!clean.contains("tok999"), "{clean}");
        assert!(!clean.contains("pw1"), "{clean}");
        assert!(!clean.contains("xyz"), "{clean}");

        let m = Metrics::default();
        m.record_sip_tx(true, 10);
        m.record_sip_tx(true, 30);
        m.record_write_error();
        let text = m.render_prometheus(&MetricsSnapshot {
            devices_total: 4,
            devices_online: 3,
            rtp_ports_free: 450,
            media_nodes_online: 2,
            media_nodes_offline: 0,
            live_sources_active: 5,
            live_viewers_active: 12,
            cloud_records_bytes: 2048,
            cloud_storage_alert: false,
            cascade_sessions_active: 2,
            alarms_pending: 1,
        });
        assert!(text.contains("wvp_device_online_ratio 0.75"), "{text}");
        assert!(
            text.contains("wvp_sip_transaction_duration_ms_sum 40"),
            "{text}"
        );
        assert!(text.contains("wvp_rtp_ports_free 450"), "{text}");
        assert!(text.contains("wvp_live_sources_active 5"), "{text}");
        assert!(text.contains("wvp_live_viewers_active 12"), "{text}");
        assert!(text.contains("wvp_record_write_errors_total 1"), "{text}");
    }
}
