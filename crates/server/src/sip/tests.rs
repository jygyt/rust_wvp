use super::*;
const ID: &str = "34020000001320000001";
const URI: &str = "sip:34020000002000000001@3402000000";
const PW: &str = "local-test-only";
fn packet(method: &str, n: u32, fields: &str, body: &str) -> String {
    let to = if method == "REGISTER" {
        ID
    } else {
        "34020000002000000001"
    };
    format!(
        "{} {} SIP/2.0\r\nVia: SIP/2.0/UDP 127.0.0.1:5061;branch=z9hG4bK{};rport\r\nFrom: <sip:{}@3402000000>;tag=123\r\nTo: <sip:{}@3402000000>\r\nCall-ID: test@localhost\r\nCSeq: {} {}\r\n{}Content-Length: {}\r\n\r\n{}",
        method,
        URI,
        n,
        ID,
        to,
        n,
        method,
        fields,
        body.len(),
        body
    )
}
fn register(n: u32, ttl: u32, auth: &str) -> String {
    packet(
        "REGISTER",
        n,
        &format!("Contact: <sip:{ID}@127.0.0.1:5061>\r\nExpires: {ttl}\r\n{auth}"),
        "",
    )
}
fn sign(challenge: &str, pw: &str) -> String {
    let raw = challenge
        .lines()
        .find_map(|l| l.strip_prefix("WWW-Authenticate: "))
        .unwrap();
    let auth = digest_auth::parse(raw)
        .unwrap()
        .respond(&context(ID, pw, URI))
        .unwrap();
    format!("Authorization: {auth}\r\n")
}
async fn exchange(sock: &UdpSocket, raw: &str, code: u16) -> String {
    sock.send(raw.as_bytes()).await.unwrap();
    let mut buf = [0; 4096];
    let n = tokio::time::timeout(Duration::from_secs(2), sock.recv(&mut buf))
        .await
        .expect("no SIP reply")
        .unwrap();
    let s = String::from_utf8(buf[..n].to_vec()).unwrap();
    assert!(s.starts_with(&format!("SIP/2.0 {code} ")), "{s}");
    s
}
#[tokio::test]
async fn udp_registration() {
    let db = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    sqlx::raw_sql(include_str!("../schema.sql"))
        .execute(&db)
        .await
        .unwrap();
    let state = Shared::default();
    let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = server.local_addr().unwrap();
    let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    client.connect(addr).await.unwrap();
    let config = Config {
        listen: "127.0.0.1:5060".parse().unwrap(),
        platform_id: "34020000002000000001".into(),
        realm: "3402000000".into(),
        passwords: HashMap::from([(ID.into(), PW.into())]),
    };
    config.validate().unwrap();
    let service = Registrar::new(config, db.clone(), state.clone()).await;
    let task = tokio::spawn(service.run(server));
    exchange(&client, &register(1, 3600, ""), 403).await;
    sqlx::query("INSERT INTO devices(id,name) VALUES(?,'IPC')")
        .bind(ID)
        .execute(&db)
        .await
        .unwrap();
    let challenge = exchange(&client, &register(2, 3600, ""), 401).await;
    assert!(challenge.contains(&format!(";rport={}", client.local_addr().unwrap().port())));
    let retry = exchange(&client, &register(3, 3600, &sign(&challenge, "wrong")), 401).await;
    assert_eq!(state.read().await.status(ID), "pending");
    let valid = register(4, 3600, &sign(&retry, PW));
    let success = exchange(&client, &valid, 200).await;
    assert_eq!(success, exchange(&client, &valid, 200).await);
    assert_eq!(state.read().await.status(ID), "online");
    let body = format!(
        "<Notify><CmdType>Keepalive</CmdType><SN>1</SN><DeviceID>{ID}</DeviceID><Status>OK</Status></Notify>"
    );
    let msg = packet(
        "MESSAGE",
        5,
        "Content-Type: Application/MANSCDP+xml\r\n",
        &body,
    );
    let other = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    other.connect(addr).await.unwrap();
    exchange(&other, &msg, 403).await;
    exchange(&client, &msg.replace(ID, "34020000001320000002"), 403).await;
    exchange(&client, &msg.replace("Keepalive", "KeepalivX"), 400).await;
    exchange(&client, &msg, 200).await;
    let challenge = exchange(&client, &register(6, 0, ""), 401).await;
    exchange(&client, &register(7, 0, &sign(&challenge, PW)), 200).await;
    assert_eq!(state.read().await.status(ID), "offline");
    exchange(&client, &msg, 403).await;
    exchange(&client, &valid, 401).await;
    task.abort();
}
#[test]
fn expiry_boundaries() {
    let now = Instant::now();
    let mut r = Registration {
        peer: "127.0.0.1:5060".parse().unwrap(),
        seen: now,
        expires: now + Duration::from_secs(3600),
        last_message: None,
    };
    assert!(r.online(now + Duration::from_secs(179)));
    assert!(!r.online(now + Duration::from_secs(180)));
    r.expires = now + Duration::from_secs(10);
    assert!(!r.online(now + Duration::from_secs(10)));
}
