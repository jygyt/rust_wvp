//! Single-camera-LAN WS-Discovery relay. Never forwards caller-supplied payloads.
use std::{collections::HashSet, io, net::SocketAddr, time::Duration};
use tokio::{
    net::UdpSocket,
    time::{Instant, timeout_at},
};
use wvp_adapter_onvif::{WS_DISCOVERY_MULTICAST, build_ws_discovery_probe, parse_probe_match};

fn probe_id(bytes: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(bytes).ok()?;
    let doc = roxmltree::Document::parse(text).ok()?;
    let mut nodes = doc.descendants().filter(|n| n.is_element());
    let id = nodes
        .find(|n| n.tag_name().name() == "MessageID")?
        .text()?
        .strip_prefix("uuid:")?;
    if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    (text == build_ws_discovery_probe(id)).then(|| id.to_owned())
}

async fn relay_once(
    server: &UdpSocket,
    allowed: std::net::Ipv4Addr,
    destination: SocketAddr,
    window: Duration,
) -> io::Result<()> {
    let mut buf = [0; 8192];
    let (n, peer) = server.recv_from(&mut buf).await?;
    if peer.ip() != allowed {
        return Ok(());
    }
    let Some(id) = probe_id(&buf[..n]) else {
        return Ok(());
    };
    let local = UdpSocket::bind("0.0.0.0:0").await?;
    local
        .send_to(build_ws_discovery_probe(&id).as_bytes(), destination)
        .await?;
    let deadline = Instant::now() + window;
    let mut seen = HashSet::new();
    while seen.len() < 512 {
        let Ok(packet) = timeout_at(deadline, local.recv_from(&mut buf)).await else {
            break;
        };
        let (n, _) = packet?;
        if let Ok(text) = std::str::from_utf8(&buf[..n])
            && let Some(device) = parse_probe_match(text)
            && seen.insert((device.endpoint_uuid, device.xaddrs))
        {
            server.send_to(&buf[..n], peer).await?;
        }
    }
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let bind: std::net::SocketAddrV4 = args.next().ok_or("expected LAN_IP:PORT")?.parse()?;
    let allowed: std::net::Ipv4Addr = args.next().ok_or("expected WVP_SERVER_IP")?.parse()?;
    if bind.ip().is_unspecified() || bind.port() == 0 || allowed.is_unspecified() {
        return Err("Specify a LAN listener and one trusted WVP server".into());
    }
    let server = UdpSocket::bind(bind).await?;
    let destination = WS_DISCOVERY_MULTICAST.parse()?;
    eprintln!("ONVIF relay listening on {bind} for {allowed}");
    loop {
        if let Err(e) = relay_once(&server, allowed, destination, Duration::from_secs(2)).await {
            eprintln!("Discovery failed: {e}");
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn remote_camera_returns_through_relay() {
        let camera = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let relay = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let endpoint = relay.local_addr().unwrap();
        let destination = camera.local_addr().unwrap();
        let worker = tokio::spawn(async move {
            relay_once(
                &relay,
                std::net::Ipv4Addr::LOCALHOST,
                destination,
                Duration::from_millis(200),
            )
            .await
            .unwrap();
        });
        let responder = tokio::spawn(async move {
            let mut buf = [0; 4096];
            let (n, from) = camera.recv_from(&mut buf).await.unwrap();
            assert!(probe_id(&buf[..n]).is_some());
            let xml = r#"<Envelope><Body><ProbeMatches><ProbeMatch><XAddrs>http://192.168.50.8/onvif/device_service</XAddrs></ProbeMatch></ProbeMatches></Body></Envelope>"#;
            camera.send_to(xml.as_bytes(), from).await.unwrap();
        });
        let found = wvp_adapter_onvif::discover(endpoint, Duration::from_millis(500))
            .await
            .unwrap();
        assert_eq!(found.len(), 1);
        responder.await.unwrap();
        worker.await.unwrap();
    }

    #[test]
    fn reject_non_platform_probes() {
        assert!(probe_id(b"<Envelope/>").is_none());
        assert!(probe_id(build_ws_discovery_probe("short").as_bytes()).is_none());
    }
}
