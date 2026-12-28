use std::net::SocketAddr;
use wvp_tools::stress::{SipTransport, StressConfig, run_stress, run_tier};

fn flag_val(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

fn parse_tiers(args: &[String]) -> Option<Vec<usize>> {
    let raw = flag_val(args, "--tiers")?;
    let parsed: Vec<usize> = raw
        .split(',')
        .filter_map(|s| s.trim().parse::<usize>().ok())
        .filter(|&n| n > 0)
        .collect();
    (!parsed.is_empty()).then_some(parsed)
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "-h" || a == "--help") {
        eprintln!(
            "Usage: wvp-stress [OPTIONS]\n\
             \n\
             Real-network GB/T 28181 SIP (UDP/TCP) + RFC 3550 RTP/MPEG-PS capacity & soak harness.\n\
             \n\
             Options:\n\
               --tiers 50,100,300,500      Run real loopback SIP/RTP tiers (legacy compatible)\n\
               --sip-target <ip:port>      Target live wvp-server SIP socket (omit for loopback)\n\
               --transport udp|tcp         SIP transport protocol (default: udp)\n\
               --devices <N>               Simulated GB devices (default: 50)\n\
               --channels-per-device <M>   Channels per device (default: 10)\n\
               --live-streams <K>          Concurrent INVITE + RTP/PS streams (default: 50)\n\
               --soak-secs <S>             Soak stability duration in seconds (e.g. 259200 for 72h)\n\
               --keepalive-secs <S>        Keepalive interval during soak (default: 30)\n\
               --platform-id <20-digit>    SIP server ID (default: 34020000002000000001)\n\
               --realm <10-digit>          SIP realm (default: 3402000000)\n\
               --password <pw>             SIP Digest password\n\
               --api-base <url>            Optional wvp-server HTTP base URL for API live verification\n\
               --api-user <user>           Optional API username\n\
               --api-pass <pass>           Optional API password\n\
               --report-out <path>         Write JSON report artifact to file"
        );
        return;
    }

    let report_out = flag_val(&args, "--report-out");
    let custom_mode = flag_val(&args, "--sip-target").is_some()
        || flag_val(&args, "--devices").is_some()
        || flag_val(&args, "--soak-secs").is_some()
        || flag_val(&args, "--transport").is_some();

    let json_text = if custom_mode {
        let sip_target: Option<SocketAddr> = flag_val(&args, "--sip-target")
            .map(|s| s.parse().expect("invalid --sip-target SocketAddr"));
        let transport = flag_val(&args, "--transport")
            .and_then(|s| SipTransport::parse(&s))
            .unwrap_or(SipTransport::Udp);
        let devices = flag_val(&args, "--devices")
            .and_then(|s| s.parse().ok())
            .unwrap_or(50);
        let channels_per_device = flag_val(&args, "--channels-per-device")
            .and_then(|s| s.parse().ok())
            .unwrap_or(10);
        let live_streams = flag_val(&args, "--live-streams")
            .and_then(|s| s.parse().ok())
            .unwrap_or(50);
        let soak_secs = flag_val(&args, "--soak-secs")
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let keepalive_interval_secs = flag_val(&args, "--keepalive-secs")
            .and_then(|s| s.parse().ok())
            .unwrap_or(30);

        let mut cfg = StressConfig::loopback(
            devices,
            channels_per_device,
            live_streams,
            transport,
            soak_secs,
        );
        cfg.sip_target = sip_target;
        cfg.keepalive_interval_secs = keepalive_interval_secs;
        if let Some(pid) = flag_val(&args, "--platform-id") {
            cfg.platform_id = pid;
        }
        if let Some(realm) = flag_val(&args, "--realm") {
            cfg.realm = realm;
        }
        if let Some(pw) = flag_val(&args, "--password") {
            cfg.password = pw;
        }
        cfg.api_base = flag_val(&args, "--api-base");
        cfg.api_user = flag_val(&args, "--api-user");
        cfg.api_pass = flag_val(&args, "--api-pass");

        let report = run_stress(cfg).await.expect("stress run failed");
        serde_json::to_string_pretty(&report).expect("serialize stress report")
    } else {
        let tiers = parse_tiers(&args).unwrap_or_else(|| vec![50, 100, 300, 500]);
        let mut reports = Vec::with_capacity(tiers.len());
        for tier in tiers {
            reports.push(run_tier(tier).await);
        }
        serde_json::to_string_pretty(&reports).expect("serialize stress reports")
    };

    if let Some(path) = report_out {
        std::fs::write(&path, &json_text).expect("write report artifact");
    }
    println!("{json_text}");
}
