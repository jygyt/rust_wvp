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
    let db = DbPool::connect_sqlite_memory().await.unwrap();
    db.execute_raw(wvp_storage::SCHEMA_SQL).await.unwrap();
    let state = Shared::default();
    let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = server.local_addr().unwrap();
    let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    client.connect(addr).await.unwrap();
    let config = Config {
        tcp: false,
        auto_sync_info: false,
        listen: "127.0.0.1:5060".parse().unwrap(),
        extern_ip: None,
        platform_id: "34020000002000000001".into(),
        realm: "3402000000".into(),
        default_password: None,
        passwords: HashMap::from([(ID.into(), PW.into())]),
    };
    config.validate().unwrap();
    let service = Registrar::new(config, db.clone(), state.clone()).await;
    let task = tokio::spawn(service.run(server, None));
    exchange(&client, &register(1, 3600, ""), 403).await;
    wvp_storage::db::query("INSERT INTO devices(id,name) VALUES(?,'IPC')")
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
async fn fixture() -> (Registrar, DbPool, Shared) {
    let db = DbPool::connect_sqlite_memory().await.unwrap();
    db.execute_raw(wvp_storage::SCHEMA_SQL).await.unwrap();
    wvp_storage::db::query("INSERT INTO devices(id,name) VALUES(?,'NVR')")
        .bind(ID)
        .execute(&db)
        .await
        .unwrap();
    let config = Config {
        tcp: true,
        auto_sync_info: false,
        listen: "127.0.0.1:5060".parse().unwrap(),
        extern_ip: None,
        platform_id: "34020000002000000001".into(),
        realm: "3402000000".into(),
        default_password: None,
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
    let names: Vec<String> =
        wvp_storage::db::query_scalar("SELECT name FROM channels ORDER BY code")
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
    let key = || {
        wvp_storage::db::query_scalar::<String>("SELECT channel_id FROM channels WHERE code=?")
            .bind(A)
    };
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
    // Also verify GB2312 bytes that coincidentally form valid UTF-8 ("前台" = C7 B0 CC A8 -> "ǰ̨")
    // decode accurately to Chinese instead of Mojibake!
    let msg_b = catalog(sn, 3, B, "1234");
    let mut raw_b = msg_b.into_bytes();
    let off_b = raw_b.windows(11).position(|w| w == b"<Name>1234<").unwrap() + 6;
    raw_b[off_b..off_b + 4].copy_from_slice(&encoding_rs::GBK.encode("前台").0);
    assert!(
        service
            .process(&raw_b, peer)
            .await
            .unwrap()
            .starts_with("SIP/2.0 200")
    );
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(9)).await;
    tokio::time::resume();
    service.poll_catalogs().await;
    assert_eq!(state.read().await.sync_status(ID), "partial");
    let names: Vec<String> =
        wvp_storage::db::query_scalar("SELECT name FROM channels ORDER BY code")
            .fetch_all(&db)
            .await
            .unwrap();
    assert_eq!(names, ["北门", "前台"]);
    assert!(state.write().await.request_sync(ID));
    let sn = query_sn(&service.poll_catalogs().await[0].1);
    service
        .process(catalog(sn, 1, A, "new").as_bytes(), peer)
        .await
        .unwrap();
    assert_eq!(key().fetch_one(&db).await.unwrap(), orig);
    assert_eq!(
        wvp_storage::db::query_scalar::<i64>("SELECT COUNT(*) FROM channels")
            .fetch_one(&db)
            .await
            .unwrap(),
        1
    );
}

pub(crate) async fn camera_on_db(db: DbPool) -> (Shared, UdpSocket, tokio::task::JoinHandle<()>) {
    wvp_storage::db::query("INSERT OR IGNORE INTO devices(id,name) VALUES(?,'NVR')")
        .bind(ID)
        .execute(&db)
        .await
        .unwrap();
    let config = Config {
        tcp: false,
        auto_sync_info: false,
        listen: "127.0.0.1:5060".parse().unwrap(),
        extern_ip: None,
        platform_id: "34020000002000000001".into(),
        realm: "3402000000".into(),
        default_password: None,
        passwords: HashMap::from([(ID.into(), PW.into())]),
    };
    let state = Shared::default();
    let service = Registrar::new(config, db, state.clone()).await;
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

#[tokio::test]
async fn t02_register_date_info_status_and_catalog_notify() {
    let (mut service, db, state) = fixture().await;
    let peer = Peer {
        addr: "127.0.0.1:5061".parse().unwrap(),
        connection: None,
    };
    let challenge = service
        .process(register(1, 3600, "").as_bytes(), peer)
        .await
        .unwrap();
    let ok = service
        .process(register(2, 3600, &sign(&challenge, PW)).as_bytes(), peer)
        .await
        .unwrap();
    // REGISTER 200 OK must contain an ISO-8601 Date platform time sync header.
    let date_line = ok
        .lines()
        .find(|l| l.starts_with("Date: "))
        .expect("missing Date header in REGISTER 200 OK");
    assert!(
        date_line.len() >= 25 && date_line.contains('T') && date_line.contains(':'),
        "{date_line}"
    );

    // Request DeviceInfo + DeviceStatus sync and verify XML outbound queries.
    assert!(state.write().await.request_info(ID));
    let out = service.poll_catalogs().await;
    assert!(
        out.iter()
            .any(|(_, m)| m.contains("<CmdType>DeviceInfo</CmdType>")),
        "missing DeviceInfo query: {out:?}"
    );
    assert!(
        out.iter()
            .any(|(_, m)| m.contains("<CmdType>DeviceStatus</CmdType>")),
        "missing DeviceStatus query: {out:?}"
    );

    // Feed DeviceInfo and DeviceStatus responses and confirm DB persistence.
    let info_xml = format!(
        "<?xml version=\"1.0\"?><Response><CmdType>DeviceInfo</CmdType><SN>11</SN><DeviceID>{ID}</DeviceID><Result>OK</Result><Manufacturer>Hikvision</Manufacturer><Model>DS-2CD2T46</Model><Firmware>V5.7.12</Firmware><Channel>4</Channel></Response>"
    );
    let info_pkt = packet(
        "MESSAGE",
        11,
        "Content-Type: Application/MANSCDP+xml\r\n",
        &info_xml,
    );
    assert!(
        service
            .process(info_pkt.as_bytes(), peer)
            .await
            .unwrap()
            .starts_with("SIP/2.0 200")
    );
    let status_xml = format!(
        "<?xml version=\"1.0\"?><Response><CmdType>DeviceStatus</CmdType><SN>12</SN><DeviceID>{ID}</DeviceID><Result>OK</Result><Online>ONLINE</Online><Status>OK</Status><Reason>normal</Reason></Response>"
    );
    let status_pkt = packet(
        "MESSAGE",
        12,
        "Content-Type: Application/MANSCDP+xml\r\n",
        &status_xml,
    );
    assert!(
        service
            .process(status_pkt.as_bytes(), peer)
            .await
            .unwrap()
            .starts_with("SIP/2.0 200")
    );
    let (mfr, model, fw, max_ch, dev_st, dev_reason): (String, String, String, i64, String, String) =
        wvp_storage::db::query_as(
            "SELECT manufacturer,model,firmware,max_channels,device_status,device_reason FROM devices WHERE id=?",
        )
        .bind(ID)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(mfr, "Hikvision");
    assert_eq!(model, "DS-2CD2T46");
    assert_eq!(fw, "V5.7.12");
    assert_eq!(max_ch, 4);
    assert_eq!(dev_st, "OK");
    assert_eq!(dev_reason, "normal");

    // Request Catalog SUBSCRIBE and verify outbound SUBSCRIBE frame.
    assert!(state.write().await.request_subscribe(ID));
    let sub_out = service.poll_catalogs().await;
    assert!(
        sub_out
            .iter()
            .any(|(_, m)| m.starts_with("SUBSCRIBE sip:") && m.contains("Event: Catalog")),
        "missing SUBSCRIBE packet: {sub_out:?}"
    );

    // Send Catalog NOTIFY ADD (with CivilCode & BusinessGroupID), UPDATE, OFF, and DEL.
    let notify_add = format!(
        "<Notify><CmdType>Catalog</CmdType><SN>21</SN><DeviceID>{ID}</DeviceID><SumNum>2</SumNum><DeviceList Num=\"2\"><Item><DeviceID>{A}</DeviceID><Name>东门枪机</Name><ParentID>34020000002150000001</ParentID><CivilCode>3402000000</CivilCode><BusinessGroupID>BG001</BusinessGroupID><Status>ON</Status><Event>ADD</Event></Item><Item><DeviceID>{B}</DeviceID><Name>西门球机</Name><ParentID>34020000002150000001</ParentID><CivilCode>3402000001</CivilCode><BusinessGroupID>BG002</BusinessGroupID><Status>ON</Status><Event>ADD</Event></Item></DeviceList></Notify>"
    );
    let pkt_add = packet(
        "NOTIFY",
        21,
        "Event: Catalog\r\nContent-Type: Application/MANSCDP+xml\r\n",
        &notify_add,
    );
    assert!(
        service
            .process(pkt_add.as_bytes(), peer)
            .await
            .unwrap()
            .starts_with("SIP/2.0 200")
    );
    let (name_a, civil_a, bg_a, st_a): (String, String, String, String) = wvp_storage::db::query_as(
        "SELECT name,civil_code,business_group,status FROM channels WHERE device_id=? AND code=?",
    )
    .bind(ID)
    .bind(A)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(name_a, "东门枪机");
    assert_eq!(civil_a, "3402000000");
    assert_eq!(bg_a, "BG001");
    assert_eq!(st_a, "ON");

    // UPDATE channel A name & status OFF via Event: OFF (must preserve civil_code/business_group).
    let notify_upd = format!(
        "<Notify><CmdType>Catalog</CmdType><SN>22</SN><DeviceID>{ID}</DeviceID><SumNum>1</SumNum><DeviceList Num=\"1\"><Item><DeviceID>{A}</DeviceID><Name>东门高清</Name><CivilCode>3402000000</CivilCode><BusinessGroupID>BG001</BusinessGroupID><Status>ON</Status><Event>UPDATE</Event></Item></DeviceList></Notify>"
    );
    assert!(
        service
            .process(
                packet(
                    "NOTIFY",
                    22,
                    "Event: Catalog\r\nContent-Type: Application/MANSCDP+xml\r\n",
                    &notify_upd
                )
                .as_bytes(),
                peer
            )
            .await
            .unwrap()
            .starts_with("SIP/2.0 200")
    );
    let notify_off = format!(
        "<Notify><CmdType>Catalog</CmdType><SN>23</SN><DeviceID>{ID}</DeviceID><SumNum>1</SumNum><DeviceList Num=\"1\"><Item><DeviceID>{A}</DeviceID><Event>OFF</Event></Item></DeviceList></Notify>"
    );
    assert!(
        service
            .process(
                packet(
                    "NOTIFY",
                    23,
                    "Event: Catalog\r\nContent-Type: Application/MANSCDP+xml\r\n",
                    &notify_off
                )
                .as_bytes(),
                peer
            )
            .await
            .unwrap()
            .starts_with("SIP/2.0 200")
    );
    let (name_a2, civil_a2, st_a2): (String, String, String) = wvp_storage::db::query_as(
        "SELECT name,civil_code,status FROM channels WHERE device_id=? AND code=?",
    )
    .bind(ID)
    .bind(A)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(name_a2, "东门高清");
    assert_eq!(civil_a2, "3402000000");
    assert_eq!(st_a2, "OFF");

    // DEL channel B.
    let notify_del = format!(
        "<Notify><CmdType>Catalog</CmdType><SN>24</SN><DeviceID>{ID}</DeviceID><SumNum>1</SumNum><DeviceList Num=\"1\"><Item><DeviceID>{B}</DeviceID><Event>DEL</Event></Item></DeviceList></Notify>"
    );
    assert!(
        service
            .process(
                packet(
                    "NOTIFY",
                    24,
                    "Event: Catalog\r\nContent-Type: Application/MANSCDP+xml\r\n",
                    &notify_del
                )
                .as_bytes(),
                peer
            )
            .await
            .unwrap()
            .starts_with("SIP/2.0 200")
    );
    let remaining: i64 =
        wvp_storage::db::query_scalar("SELECT COUNT(*) FROM channels WHERE device_id=?")
            .bind(ID)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(remaining, 1);
}

#[tokio::test]
async fn t06_record_info_multipage_cross_day_empty_and_timeout_merge() {
    let (mut service, _db, state) = fixture().await;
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

    // 1. Multi-page cross-day RecordInfo query (SumNum=2 across 2 packets with duplicate dedup).
    let (sn, rx) = record::begin_query(&state, ID, A, "2026-12-24T23:00:00", "2026-12-25T02:00:00")
        .await
        .unwrap();
    let p1 = format!(
        "<Response><CmdType>RecordInfo</CmdType><SN>{sn}</SN><DeviceID>{A}</DeviceID><SumNum>2</SumNum><RecordList Num=\"1\"><Item><DeviceID>{A}</DeviceID><Name>cam-a</Name><FilePath>/rec/1.mp4</FilePath><StartTime>2026-12-24T23:10:00</StartTime><EndTime>2026-12-24T23:55:00</EndTime><Type>all</Type><FileSize>102400</FileSize></Item></RecordList></Response>"
    );
    let p2 = format!(
        "<Response><CmdType>RecordInfo</CmdType><SN>{sn}</SN><DeviceID>{A}</DeviceID><SumNum>2</SumNum><RecordList Num=\"2\"><Item><DeviceID>{A}</DeviceID><Name>cam-a</Name><FilePath>/rec/1.mp4</FilePath><StartTime>2026-12-24T23:10:00</StartTime><EndTime>2026-12-24T23:55:00</EndTime><Type>all</Type><FileSize>102400</FileSize></Item><Item><DeviceID>{A}</DeviceID><Name>cam-a</Name><FilePath>/rec/2.mp4</FilePath><StartTime>2026-12-25T00:05:00</StartTime><EndTime>2026-12-25T01:00:00</EndTime><Type>alarm</Type><FileSize>204800</FileSize></Item></RecordList></Response>"
    );
    assert!(
        service
            .process(
                packet(
                    "MESSAGE",
                    sn,
                    "Content-Type: Application/MANSCDP+xml\r\n",
                    &p1
                )
                .as_bytes(),
                peer
            )
            .await
            .unwrap()
            .starts_with("SIP/2.0 200")
    );
    assert!(
        service
            .process(
                packet(
                    "MESSAGE",
                    sn + 1,
                    "Content-Type: Application/MANSCDP+xml\r\n",
                    &p2
                )
                .as_bytes(),
                peer
            )
            .await
            .unwrap()
            .starts_with("SIP/2.0 200")
    );
    let res = tokio::time::timeout(Duration::from_secs(2), rx)
        .await
        .unwrap()
        .unwrap();
    assert!(res.complete && !res.partial);
    assert_eq!(res.items.len(), 2);
    assert_eq!(res.items[0].file_path, "/rec/1.mp4");
    assert_eq!(res.items[1].file_path, "/rec/2.mp4");
    assert!(res.items[1].start_epoch > res.items[0].end_epoch);

    // 2. Empty segment response (SumNum=0).
    let (sn_empty, rx_empty) =
        record::begin_query(&state, ID, A, "2026-12-20T00:00:00", "2026-12-20T23:59:59")
            .await
            .unwrap();
    let empty_xml = format!(
        "<Response><CmdType>RecordInfo</CmdType><SN>{sn_empty}</SN><DeviceID>{A}</DeviceID><SumNum>0</SumNum><RecordList Num=\"0\"></RecordList></Response>"
    );
    assert!(
        service
            .process(
                packet(
                    "MESSAGE",
                    sn_empty,
                    "Content-Type: Application/MANSCDP+xml\r\n",
                    &empty_xml
                )
                .as_bytes(),
                peer
            )
            .await
            .unwrap()
            .starts_with("SIP/2.0 200")
    );
    let empty_res = tokio::time::timeout(Duration::from_secs(2), rx_empty)
        .await
        .unwrap()
        .unwrap();
    assert!(empty_res.complete && empty_res.items.is_empty());

    // 3. Silence timeout merges partial results cleanly.
    let (sn_part, rx_part) =
        record::begin_query(&state, ID, A, "2026-12-21T00:00:00", "2026-12-21T23:59:59")
            .await
            .unwrap();
    let part_xml = format!(
        "<Response><CmdType>RecordInfo</CmdType><SN>{sn_part}</SN><DeviceID>{A}</DeviceID><SumNum>3</SumNum><RecordList Num=\"1\"><Item><DeviceID>{A}</DeviceID><FilePath>/rec/p.mp4</FilePath><StartTime>2026-12-21T08:00:00</StartTime><EndTime>2026-12-21T08:30:00</EndTime></Item></RecordList></Response>"
    );
    service
        .process(
            packet(
                "MESSAGE",
                sn_part,
                "Content-Type: Application/MANSCDP+xml\r\n",
                &part_xml,
            )
            .as_bytes(),
            peer,
        )
        .await
        .unwrap();
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(9)).await;
    tokio::time::resume();
    service.poll_catalogs().await;
    let part_res = rx_part.await.unwrap();
    assert!(part_res.partial && !part_res.complete);
    assert_eq!(part_res.items.len(), 1);
}

#[tokio::test]
async fn t09_alarm_and_mobile_position_subscribe_and_notify_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let db = DbPool::connect(&format!(
        "sqlite://{}/t09_sip.db?mode=rwc",
        dir.path().display()
    ))
    .await
    .unwrap();
    db.execute_raw(wvp_storage::SCHEMA_SQL).await.unwrap();
    wvp_storage::db::query("INSERT INTO devices(id,name) VALUES(?,?)")
        .bind(ID)
        .bind("车载球机")
        .execute(&db)
        .await
        .unwrap();
    let state = Shared::default();
    let peer = Peer {
        addr: "127.0.0.1:15069".parse().unwrap(),
        connection: None,
    };
    let cfg = Config {
        listen: "127.0.0.1:5069".parse().unwrap(),
        extern_ip: None,
        tcp: false,
        auto_sync_info: false,
        platform_id: "34020000002000000001".into(),
        realm: "3402000000".into(),
        default_password: None,
        passwords: [(ID.into(), "secret".into())].into_iter().collect(),
    };
    let mut service = Registrar::new(cfg, db.clone(), state.clone()).await;
    let now = Instant::now();
    state.write().await.devices.insert(
        ID.into(),
        Some(Registration {
            peer,
            expires: now + Duration::from_secs(3600),
            seen: now,
            last_message: None,
        }),
    );

    assert!(state.write().await.request_alarm_subscribe(ID));
    assert!(state.write().await.request_position_subscribe(ID, 5));
    let outbound = service.poll_catalogs().await;
    assert!(
        outbound
            .iter()
            .any(|(_, p)| p.starts_with("SUBSCRIBE ") && p.contains("Event: Alarm;"))
    );
    assert!(outbound.iter().any(|(_, p)| p.starts_with("SUBSCRIBE ")
        && p.contains("Event: MobilePosition;")
        && p.contains("<Interval>5</Interval>")));
    assert!(state.read().await.is_alarm_subscribed(ID));
    assert!(state.read().await.is_position_subscribed(ID));

    let packet = |method: &str, seq: u32, body: &str| {
        format!(
            "{method} sip:34020000002000000001@127.0.0.1:5069 SIP/2.0\r\nVia: SIP/2.0/UDP 127.0.0.1:15069;branch=z9hG4bK{seq};rport\r\nFrom: <sip:{ID}@3402000000>;tag=dev{seq}\r\nTo: <sip:34020000002000000001@3402000000>\r\nCall-ID: call-{seq}@dev\r\nCSeq: {seq} {method}\r\nContent-Type: Application/MANSCDP+xml\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
    };

    // Send Alarm NOTIFY twice -> deduplicated to 1 row.
    let alarm_xml = format!(
        "<Notify><CmdType>Alarm</CmdType><SN>11</SN><DeviceID>{ID}</DeviceID><AlarmPriority>2</AlarmPriority><AlarmMethod>5</AlarmMethod><AlarmTime>2026-12-25T10:00:00</AlarmTime><AlarmDescription>入侵检测</AlarmDescription><Longitude>116.397428</Longitude><Latitude>39.909230</Latitude><Info><AlarmType>2</AlarmType></Info></Notify>"
    );
    for seq in [1, 2] {
        let res = service
            .process(packet("NOTIFY", seq, &alarm_xml).as_bytes(), peer)
            .await
            .unwrap();
        assert!(res.starts_with("SIP/2.0 200"), "{res}");
    }
    let alarm_count: i64 =
        wvp_storage::db::query_scalar("SELECT COUNT(*) FROM alarms WHERE device_id=?")
            .bind(ID)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(alarm_count, 1);

    // Send MobilePosition NOTIFY -> persisted with WGS-84 and GCJ-02 coordinates.
    let pos_xml = format!(
        "<Notify><CmdType>MobilePosition</CmdType><SN>12</SN><DeviceID>{ID}</DeviceID><Time>2026-12-25T10:01:00</Time><Longitude>116.397428</Longitude><Latitude>39.909230</Latitude><Speed>32.5</Speed><Direction>180</Direction><Altitude>45.0</Altitude></Notify>"
    );
    let pos_res = service
        .process(packet("NOTIFY", 3, &pos_xml).as_bytes(), peer)
        .await
        .unwrap();
    assert!(pos_res.starts_with("SIP/2.0 200"), "{pos_res}");
    let pos_count: i64 =
        wvp_storage::db::query_scalar("SELECT COUNT(*) FROM mobile_positions WHERE device_id=?")
            .bind(ID)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(pos_count, 1);
}

#[tokio::test]
async fn sip_digest_qop_auth_registration() {
    let db = DbPool::connect_sqlite_memory().await.unwrap();
    db.execute_raw(wvp_storage::SCHEMA_SQL).await.unwrap();
    wvp_storage::db::query("INSERT INTO devices(id,name) VALUES(?,'QOP-IPC')")
        .bind(ID)
        .execute(&db)
        .await
        .unwrap();
    let state = Shared::default();
    let config = Config {
        tcp: false,
        auto_sync_info: false,
        listen: "127.0.0.1:5060".parse().unwrap(),
        extern_ip: None,
        platform_id: "34020000002000000001".into(),
        realm: "3402000000".into(),
        default_password: None,
        passwords: HashMap::from([(ID.into(), PW.into())]),
    };
    let mut service = Registrar::new(config, db, state.clone()).await;
    let peer = Peer {
        addr: "127.0.0.1:5061".parse().unwrap(),
        connection: None,
    };

    let chal = service
        .process(register(1, 3600, "").as_bytes(), peer)
        .await
        .unwrap();
    assert!(chal.starts_with("SIP/2.0 401 "), "{chal}");
    let raw_hdr = chal
        .lines()
        .find_map(|l| l.strip_prefix("WWW-Authenticate: "))
        .unwrap();
    let mut qop_prompt = digest_auth::parse(&format!("{raw_hdr}, qop=\"auth\"")).unwrap();
    let mut ctx = context(ID, PW, URI);
    ctx.set_custom_cnonce("c123456789abcdef");
    let auth_ok = qop_prompt.respond(&ctx).unwrap();
    assert!(auth_ok.qop.is_some());

    // Tampered response rejected
    let bad_hdr = format!(
        "Authorization: {}\r\n",
        auth_ok
            .to_string()
            .replace(&auth_ok.response, "00000000000000000000000000000000")
    );
    let r_bad = service
        .process(register(2, 3600, &bad_hdr).as_bytes(), peer)
        .await
        .unwrap();
    assert!(r_bad.starts_with("SIP/2.0 401 "), "{r_bad}");

    // Valid qop="auth" accepted with fresh challenge
    let raw_hdr2 = r_bad
        .lines()
        .find_map(|l| l.strip_prefix("WWW-Authenticate: "))
        .unwrap();
    let mut qop_prompt2 = digest_auth::parse(&format!("{raw_hdr2}, qop=\"auth\"")).unwrap();
    let auth_ok2 = qop_prompt2.respond(&ctx).unwrap();
    let ok_hdr = format!("Authorization: {auth_ok2}\r\n");
    let r_ok = service
        .process(register(3, 3600, &ok_hdr).as_bytes(), peer)
        .await
        .unwrap();
    assert!(r_ok.starts_with("SIP/2.0 200 "), "{r_ok}");
    assert_eq!(state.read().await.status(ID), "online");
}

#[tokio::test]
async fn gb35114_sip_register_enforces_sm2_mutual_auth() {
    use wvp_adapter_gb35114::gb35114::{build_device_auth_proof, issue_device_cert, issue_root_ca};
    let db = DbPool::connect_sqlite_memory().await.unwrap();
    db.execute_raw(wvp_storage::SCHEMA_SQL).await.unwrap();
    wvp_storage::db::query("INSERT INTO devices(id,name,gb35114_enabled) VALUES(?,'GM-IPC',1)")
        .bind(ID)
        .execute(&db)
        .await
        .unwrap();

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let (ca, ca_kp) = issue_root_ca("CN=SIP-GM-CA", now - 60, 86400 * 365).unwrap();
    let (srv, srv_kp) = issue_device_cert(
        &ca,
        &ca_kp.priv_hex,
        "34020000002000000001",
        "CN=SIP-GM-SRV",
        false,
        now - 60,
        86400 * 30,
    )
    .unwrap();
    let (dev, dev_kp) = issue_device_cert(
        &ca,
        &ca_kp.priv_hex,
        ID,
        "CN=SIP-GM-IPC",
        false,
        now - 60,
        86400 * 30,
    )
    .unwrap();

    for (id, role, dev_id, cert, priv_hex, is_ca) in [
        ("c1", "root_ca", "ROOT-CA", &ca, &ca_kp.priv_hex, 1i64),
        (
            "c2",
            "platform",
            "34020000002000000001",
            &srv,
            &srv_kp.priv_hex,
            0i64,
        ),
        ("c3", "device", ID, &dev, &dev_kp.priv_hex, 0i64),
    ] {
        wvp_storage::db::query(
            "INSERT INTO gm_certificates(id,role,device_id,subject,issuer,serial,pub_hex,priv_hex,cert_json,is_ca,not_before,not_after,status) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)",
        )
        .bind(id)
        .bind(role)
        .bind(dev_id)
        .bind(&cert.subject)
        .bind(&cert.issuer)
        .bind(&cert.serial)
        .bind(&cert.pub_hex)
        .bind(priv_hex)
        .bind(serde_json::to_string(cert).unwrap())
        .bind(is_ca)
        .bind(cert.not_before)
        .bind(cert.not_after)
        .bind("active")
        .execute(&db)
        .await
        .unwrap();
    }

    let state = Shared::default();
    // Deliberately leave `passwords` empty: GB 35114 SM2 certificate devices do NOT require a legacy SIP password!
    let config = Config {
        tcp: false,
        auto_sync_info: false,
        listen: "127.0.0.1:5060".parse().unwrap(),
        extern_ip: None,
        platform_id: "34020000002000000001".into(),
        realm: "3402000000".into(),
        default_password: None,
        passwords: HashMap::new(),
    };
    let mut service = Registrar::new(config, db, state.clone()).await;
    let peer = Peer {
        addr: "127.0.0.1:5061".parse().unwrap(),
        connection: None,
    };

    // 1. Initial REGISTER receives Capability SM2 challenge (NOT Digest MD5)
    let chal = service
        .process(register(1, 3600, "").as_bytes(), peer)
        .await
        .unwrap();
    assert!(chal.starts_with("SIP/2.0 401 "), "{chal}");
    assert!(
        chal.contains("WWW-Authenticate: Capability algorithm=\"SM2\""),
        "{chal}"
    );
    let r1 = chal
        .split("random1=\"")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap()
        .to_owned();

    // 2. Forged SM2 signature is rejected with 401
    let bad_auth = format!(
        "Authorization: Capability algorithm=\"SM2\", random1=\"{r1}\", random2=\"abcd\", sign1=\"{}\", serial=\"{}\"\r\n",
        "0".repeat(128),
        dev.serial
    );
    let r_bad = service
        .process(register(2, 3600, &bad_auth).as_bytes(), peer)
        .await
        .unwrap();
    assert!(r_bad.starts_with("SIP/2.0 401 "), "{r_bad}");

    // 3. Valid SM2 mutual auth succeeds with 200 OK + X-GB35114-Sign2
    let r1_fresh = r_bad
        .split("random1=\"")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap()
        .to_owned();
    let proof = build_device_auth_proof(
        ID,
        "34020000002000000001",
        &r1_fresh,
        &dev,
        &dev_kp.priv_hex,
    )
    .unwrap();
    let ok_auth = format!(
        "Authorization: Capability algorithm=\"SM2\", random1=\"{}\", random2=\"{}\", sign1=\"{}\", serial=\"{}\"\r\n",
        proof.random1, proof.random2, proof.sign1, dev.serial
    );
    let r_ok = service
        .process(register(3, 3600, &ok_auth).as_bytes(), peer)
        .await
        .unwrap();
    assert!(r_ok.starts_with("SIP/2.0 200 "), "{r_ok}");
    assert!(r_ok.contains("X-GB35114-Sign2: "), "{r_ok}");
    assert_eq!(state.read().await.status(ID), "online");
}

#[tokio::test]
async fn udp_dialog_retransmits_bye_on_packet_loss() {
    let state = Shared::default();
    let peer = Peer {
        addr: "127.0.0.1:5061".parse().unwrap(),
        connection: None,
    };
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    {
        let mut s = state.write().await;
        s.sender = Some((
            tx,
            "34020000002000000001".into(),
            "3402000000".into(),
            "127.0.0.1:5060".into(),
        ));
        s.devices.insert(
            ID.into(),
            Some(Registration {
                peer,
                expires: Instant::now() + Duration::from_secs(600),
                seen: Instant::now(),
                last_message: None,
            }),
        );
    }
    let dlg = Dialog::create(&state, ID, ID, "bye-retry-call")
        .await
        .unwrap();
    let handle = tokio::spawn(dlg.finish(true, true));
    // Drop first BYE packet without answering -> expect UDP retransmission within ~1s
    let (_, first_bye) = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(first_bye.starts_with("BYE "), "{first_bye}");
    let (_, second_bye) = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first_bye, second_bye);
    // Reply 200 OK to the retransmitted BYE -> finish() exits immediately
    let from_line = second_bye
        .lines()
        .find(|l| l.starts_with("From: "))
        .unwrap();
    let to_line = second_bye.lines().find(|l| l.starts_with("To: ")).unwrap();
    let cseq_line = second_bye
        .lines()
        .find(|l| l.starts_with("CSeq: "))
        .unwrap();
    let ok_bye = format!(
        "SIP/2.0 200 OK\r\n{from_line}\r\n{to_line};tag=cam\r\nCall-ID: bye-retry-call\r\n{cseq_line}\r\nContent-Length: 0\r\n\r\n"
    );
    state.read().await.route(peer, ok_bye.as_bytes());
    tokio::time::timeout(Duration::from_secs(2), handle)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn hikvision_register_compat_and_default_password_auto_enroll() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}/hik.db?mode=rwc", dir.path().display());
    let db = DbPool::connect(&url).await.unwrap();
    db.init_schema().await.unwrap();
    let presence = Shared::default();
    let cfg = Config {
        listen: "127.0.0.1:5060".parse().unwrap(),
        extern_ip: None,
        tcp: true,
        auto_sync_info: false,
        platform_id: "34020000002000000001".into(),
        realm: "3402000000".into(),
        default_password: Some("12345678".into()),
        passwords: HashMap::new(),
    };
    cfg.validate().unwrap();
    let mut reg = Registrar::new(cfg, db.clone(), presence.clone()).await;

    // 1. Hikvision-style REGISTER without `@` in Request-URI, extra User-Agent/Via headers & trailing NUL
    let hik_id = "34020000001320000777";
    let peer1 = Peer {
        addr: "192.168.1.64:5060".parse().unwrap(),
        connection: None,
    };
    let mut pkt1 = format!(
        "REGISTER sip:3402000000 SIP/2.0\r\n\
         Via: SIP/2.0/UDP 192.168.1.64:5060;rport;branch=z9hG4bK111\r\n\
         Via: SIP/2.0/UDP 10.0.0.1:5060;branch=z9hG4bK000\r\n\
         From: <sip:{hik_id}@3402000000>;tag=hik1\r\n\
         To: <sip:{hik_id}@3402000000>\r\n\
         Call-ID: hik-call-1\r\n\
         CSeq: 1 REGISTER\r\n\
         Contact: <sip:{hik_id}@192.168.1.64:5060>\r\n\
         User-Agent: IP Camera\r\n\
         Max-Forwards: 70\r\n\
         Expires: 3600\r\n\
         Content-Length: 0\r\n\r\n"
    )
    .into_bytes();
    pkt1.push(0); // trailing NUL padding seen on some IPCs
    let resp1 = reg
        .process(&pkt1, peer1)
        .await
        .expect("must challenge with 401");
    assert!(resp1.starts_with("SIP/2.0 401 Unauthorized"), "{resp1}");
    let www = resp1
        .lines()
        .find_map(|l| l.strip_prefix("WWW-Authenticate: "))
        .unwrap();

    // 2. Authenticated 2nd REGISTER from SAME IP but DIFFERENT ephemeral port (NAT/TCP reconnect)
    //    and Authorization uri with `:5060` + lowercase algorithm=md5
    let peer2 = Peer {
        addr: "192.168.1.64:54321".parse().unwrap(),
        connection: None,
    };
    let auth_uri = "sip:34020000002000000001@3402000000:5060";
    let mut prompt = digest_auth::parse(www).unwrap();
    let answer = prompt
        .respond(&context(hik_id, "12345678", auth_uri))
        .unwrap()
        .to_header_string()
        .replace("MD5", "md5");
    let pkt2 = format!(
        "REGISTER sip:127.0.0.1:5060 SIP/2.0\r\n\
         Via: SIP/2.0/UDP 192.168.1.64:54321;rport;branch=z9hG4bK222\r\n\
         From: <sip:{hik_id}@3402000000>;tag=hik1\r\n\
         To: <sip:{hik_id}@3402000000>\r\n\
         Call-ID: hik-call-1\r\n\
         CSeq: 2 REGISTER\r\n\
         Contact: <sip:{hik_id}@192.168.1.64:54321>\r\n\
         Authorization: {answer}\r\n\
         User-Agent: IP Camera\r\n\
         Expires: 3600\r\n\
         Content-Length: 0\r\n\r\n"
    );
    let resp2 = reg
        .process(pkt2.as_bytes(), peer2)
        .await
        .expect("must reply 200 OK");
    assert!(resp2.starts_with("SIP/2.0 200 OK"), "{resp2}");
    assert_eq!(presence.read().await.status(hik_id), "online");

    // 3. Auto-enrolled into SQLite devices table cleanly
    let saved: Option<(String, String)> =
        wvp_storage::db::query_as("SELECT id,source_type FROM devices WHERE id=?")
            .bind(hik_id)
            .fetch_optional(&db)
            .await
            .unwrap();
    assert_eq!(saved, Some((hik_id.to_owned(), "gb28181".to_owned())));
}

#[tokio::test]
async fn cleared_credentials_do_not_fall_back_to_registrar_startup_values() {
    let db = DbPool::connect("sqlite::memory:").await.unwrap();
    db.init_schema().await.unwrap();
    wvp_storage::db::query("INSERT INTO devices(id,name) VALUES(?, 'test')")
        .bind(ID)
        .execute(&db)
        .await
        .unwrap();
    let presence = Shared::default();
    let cfg = Config {
        listen: "127.0.0.1:5060".parse().unwrap(),
        extern_ip: None,
        tcp: false,
        auto_sync_info: false,
        platform_id: "34020000002000000001".into(),
        realm: "3402000000".into(),
        default_password: Some("test-default".into()),
        passwords: HashMap::from([(ID.to_owned(), PW.to_owned())]),
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sip.json");
    let settings = settings::Settings::new(path.clone());
    std::fs::write(&path, serde_json::to_vec(&cfg).unwrap()).unwrap();
    let mut reg = Registrar::new(cfg, db, presence.clone()).await;
    let peer = Peer {
        addr: "127.0.0.1:5061".parse().unwrap(),
        connection: None,
    };
    let first = reg
        .process(register(1, 3600, "").as_bytes(), peer)
        .await
        .unwrap();
    assert!(first.starts_with("SIP/2.0 401"));
    let mut cfg: Config = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    cfg.default_password = None;
    std::fs::write(&path, serde_json::to_vec(&cfg).unwrap()).unwrap();
    presence.write().await.live_default_password = None;
    drop(settings.revoke_device(ID, &presence).await.unwrap());
    let saved: Config = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    saved.validate().unwrap();
    assert!(saved.passwords.is_empty());
    let reply = reg
        .process(register(2, 3600, "").as_bytes(), peer)
        .await
        .unwrap();
    assert!(reply.starts_with("SIP/2.0 403"), "{reply}");
}
