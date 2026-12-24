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
        tcp: false,
        listen: "127.0.0.1:5060".parse().unwrap(),
        platform_id: "34020000002000000001".into(),
        realm: "3402000000".into(),
        passwords: HashMap::from([(ID.into(), PW.into())]),
    };
    config.validate().unwrap();
    let service = Registrar::new(config, db.clone(), state.clone()).await;
    let task = tokio::spawn(service.run(server, None));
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
    let mut query = [0; 2048];
    let len = tokio::time::timeout(Duration::from_secs(2), client.recv(&mut query))
        .await
        .unwrap()
        .unwrap();
    let query = std::str::from_utf8(&query[..len]).unwrap();
    assert!(query.contains("SIP/2.0/UDP"));
    let sn = query_sn(query);
    exchange(&client, &catalog(sn + 1, 1, A, "late"), 481).await;
    exchange(&client, &catalog(sn, 1, A, "IPC"), 200).await;
    assert_eq!(state.read().await.sync_status(ID), "complete");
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
        peer: Peer {
            addr: "127.0.0.1:5060".parse().unwrap(),
            connection: None,
        },
        seen: now,
        expires: now + Duration::from_secs(3600),
        last_message: None,
    };
    assert!(r.online(now + Duration::from_secs(179)));
    assert!(!r.online(now + Duration::from_secs(180)));
    r.expires = now + Duration::from_secs(10);
    assert!(!r.online(now + Duration::from_secs(10)));
}

fn catalog(sn: u32, total: usize, code: &str, name: &str) -> String {
    let body = format!(
        "<Response><CmdType>Catalog</CmdType><SN>{sn}</SN><DeviceID>{ID}</DeviceID><SumNum>{total}</SumNum><DeviceList Num=\"1\"><Item><DeviceID>{code}</DeviceID><Name>{name}</Name><Status>ON</Status></Item></DeviceList></Response>"
    );
    packet(
        "MESSAGE",
        sn,
        "Content-Type: Application/MANSCDP+xml\r\n",
        &body,
    )
}
async fn fixture() -> (Registrar, SqlitePool, Shared) {
    let db = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    sqlx::raw_sql(include_str!("../schema.sql"))
        .execute(&db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO devices(id,name) VALUES(?,'NVR')")
        .bind(ID)
        .execute(&db)
        .await
        .unwrap();
    let config = Config {
        tcp: true,
        listen: "127.0.0.1:5060".parse().unwrap(),
        platform_id: "34020000002000000001".into(),
        realm: "3402000000".into(),
        passwords: HashMap::from([(ID.into(), PW.into())]),
    };
    let state = Shared::default();
    (
        Registrar::new(config, db.clone(), state.clone()).await,
        db,
        state,
    )
}
fn query_sn(query: &str) -> u32 {
    query
        .split_once("<SN>")
        .unwrap()
        .1
        .split_once("</SN>")
        .unwrap()
        .0
        .parse()
        .unwrap()
}
const A: &str = "34020000001320000010";
const B: &str = "34020000001320000011";
#[tokio::test]
async fn tcp_roundtrip() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{TcpListener, TcpStream};
    async fn read(reader: &mut BufReader<TcpStream>, until: &str) -> String {
        tokio::time::timeout(Duration::from_secs(3), async {
            let mut s = String::new();
            while !s.ends_with(until) {
                assert_ne!(reader.read_line(&mut s).await.unwrap(), 0)
            }
            s
        })
        .await
        .unwrap()
    }
    let (service, db, state) = fixture().await;
    let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = tcp.local_addr().unwrap();
    let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let task = tokio::spawn(service.run(udp, Some(tcp)));
    let mut stream = BufReader::new(TcpStream::connect(addr).await.unwrap());
    let first = register(1, 3600, "").replace("/UDP ", "/TCP ");
    stream
        .get_mut()
        .write_all(&first.as_bytes()[..30])
        .await
        .unwrap();
    stream
        .get_mut()
        .write_all(&first.as_bytes()[30..])
        .await
        .unwrap();
    let challenge = read(&mut stream, "\r\n\r\n").await;
    let reg = register(2, 3600, &sign(&challenge, PW)).replace("/UDP ", "/TCP ");
    stream.get_mut().write_all(reg.as_bytes()).await.unwrap();
    assert!(
        read(&mut stream, "\r\n\r\n")
            .await
            .starts_with("SIP/2.0 200")
    );
    let query = read(&mut stream, "</Query>\r\n").await;
    assert!(query.contains("SIP/2.0/TCP"));
    let sn = query_sn(&query);
    let p = catalog(sn, 2, B, "南门");
    let msgs = format!("{p}{p}{}", catalog(sn, 2, A, "北门")).replace("/UDP ", "/TCP ");
    stream.get_mut().write_all(msgs.as_bytes()).await.unwrap();
    for _ in 0..3 {
        assert!(
            read(&mut stream, "\r\n\r\n")
                .await
                .starts_with("SIP/2.0 200")
        )
    }
    let names: Vec<String> = sqlx::query_scalar("SELECT name FROM channels ORDER BY code")
        .fetch_all(&db)
        .await
        .unwrap();
    assert_eq!(names, ["北门", "南门"]);
    assert_eq!(state.read().await.sync_status(ID), "complete");
    drop(stream);
    tokio::time::timeout(Duration::from_secs(2), async {
        while state.read().await.status(ID) != "offline" {
            tokio::task::yield_now().await
        }
    })
    .await
    .unwrap();
    task.abort();
}
#[tokio::test]
async fn partial_preserves_old_channels() {
    let (mut service, db, state) = fixture().await;
    let peer = Peer {
        addr: "127.0.0.1:5061".parse().unwrap(),
        connection: None,
    };
    let challenge = service
        .process(register(1, 3600, "").as_bytes(), peer)
        .await
        .unwrap();
    service
        .process(register(2, 3600, &sign(&challenge, PW)).as_bytes(), peer)
        .await
        .unwrap();
    let sn = query_sn(&service.poll_catalogs().await[0].1);
    for code in [A, B] {
        let msg = catalog(sn, 2, code, "old");
        assert!(
            service
                .process(msg.as_bytes(), peer)
                .await
                .unwrap()
                .starts_with("SIP/2.0 200")
        );
    }
    let key =
        || sqlx::query_scalar::<_, String>("SELECT channel_id FROM channels WHERE code=?").bind(A);
    let orig = key().fetch_one(&db).await.unwrap();
    assert!(state.write().await.request_sync(ID));
    let sn = query_sn(&service.poll_catalogs().await[0].1);
    let msg = catalog(sn, 3, A, "1234");

    let mut raw = msg.into_bytes();
    let offset = raw.windows(11).position(|w| w == b"<Name>1234<").unwrap() + 6;
    raw[offset..offset + 4].copy_from_slice(&encoding_rs::GBK.encode("北门").0);
    assert!(
        service
            .process(&raw, peer)
            .await
            .unwrap()
            .starts_with("SIP/2.0 200")
    );
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(9)).await;
    tokio::time::resume();
    service.poll_catalogs().await;
    assert_eq!(state.read().await.sync_status(ID), "partial");
    let names: Vec<String> = sqlx::query_scalar("SELECT name FROM channels ORDER BY code")
        .fetch_all(&db)
        .await
        .unwrap();
    assert_eq!(names, ["北门", "old"]);
    assert!(state.write().await.request_sync(ID));
    let sn = query_sn(&service.poll_catalogs().await[0].1);
    service
        .process(catalog(sn, 1, A, "new").as_bytes(), peer)
        .await
        .unwrap();
    assert_eq!(key().fetch_one(&db).await.unwrap(), orig);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM channels")
            .fetch_one(&db)
            .await
            .unwrap(),
        1
    );
}

pub(crate) async fn camera() -> (Shared, UdpSocket, tokio::task::JoinHandle<()>) {
    let (service, _, state) = fixture().await;
    let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let ipc = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    ipc.connect(server.local_addr().unwrap()).await.unwrap();
    let task = tokio::spawn(service.run(server, None));
    let challenge = exchange(&ipc, &register(1, 3600, ""), 401).await;
    exchange(&ipc, &register(2, 3600, &sign(&challenge, PW)), 200).await;
    let mut buf = [0; 2048];
    let n = tokio::time::timeout(Duration::from_secs(2), ipc.recv(&mut buf))
        .await
        .unwrap()
        .unwrap();
    let sn = query_sn(std::str::from_utf8(&buf[..n]).unwrap());
    exchange(&ipc, &catalog(sn, 1, A, "IPC"), 200).await;
    (state, ipc, task)
}
