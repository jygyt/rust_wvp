use super::*;
use roxmltree::Node;
const LIMIT: usize = 10000;
#[derive(Debug)]
struct Item {
    name: String,
    parent: String,
    civil_code: String,
    business_group: String,
    status: String,
    ptz_type: i64,
    resolution: String,
    ext_2022_json: String,
}
struct Page {
    sn: u32,
    total: usize,
    items: HashMap<String, Item>,
}
pub(super) struct Batch {
    sn: u32,
    start: Instant,
    last: Instant,
    total: Option<usize>,
    items: HashMap<String, Item>,
    done: bool,
    inconsistent: bool,
}
fn text<'a>(node: Node<'a, '_>, key: &str) -> Option<&'a str> {
    node.children()
        .find(|c| c.has_tag_name(key))?
        .text()
        .map(str::trim)
}
fn parse(body: &str, id: &str) -> Option<Page> {
    let xml = roxmltree::Document::parse(body).ok()?;
    let root = xml.root_element();
    if !root.has_tag_name("Response")
        || text(root, "CmdType")? != "Catalog"
        || text(root, "DeviceID")? != id
    {
        return None;
    }
    let sn = text(root, "SN")?.parse().ok()?;
    let total = text(root, "SumNum")?.parse().ok()?;
    if total > LIMIT {
        return None;
    }
    let mut items = HashMap::new();
    let list = root.children().find(|n| n.has_tag_name("DeviceList"))?;
    let mut count = 0;
    for node in list.children().filter(Node::is_element) {
        if !node.has_tag_name("Item") {
            return None;
        }
        count += 1;
        let code = text(node, "DeviceID")?;
        if !digits(code, 20) || count > LIMIT {
            return None;
        }
        let status = match text(node, "Status") {
            Some("ON") => "ON",
            Some("OFF") => "OFF",
            _ => "UNKNOWN",
        };
        let info_node = node.children().find(|n| n.has_tag_name("Info"));
        let ext_field = |k: &str| {
            info_node
                .and_then(|n| text(n, k))
                .or_else(|| text(node, k))
                .unwrap_or_default()
                .chars()
                .take(64)
                .collect::<String>()
        };
        let ptz_type = ext_field("PTZType")
            .parse::<i64>()
            .unwrap_or(0)
            .clamp(0, 99);
        let resolution = ext_field("Resolution");
        let ext = wvp_sip::gb2022::CatalogExt2022 {
            ptz_type,
            position_type: ext_field("PositionType"),
            room_type: ext_field("RoomType"),
            use_type: ext_field("UseType"),
            supply_light_type: ext_field("SupplyLightType"),
            direction_type: ext_field("DirectionType"),
            resolution: resolution.clone(),
            download_speed: ext_field("DownloadSpeed"),
            svc_space_support_mod: ext_field("SVCSpaceSupportMod"),
            svc_time_support_mod: ext_field("SVCTimeSupportMod"),
        };
        let ext_2022_json = serde_json::to_string(&ext).unwrap_or_else(|_| "{}".into());
        items.insert(
            code.to_owned(),
            Item {
                name: text(node, "Name")
                    .unwrap_or(code)
                    .chars()
                    .take(128)
                    .collect(),
                parent: text(node, "ParentID")
                    .unwrap_or(id)
                    .chars()
                    .take(64)
                    .collect(),
                civil_code: text(node, "CivilCode")
                    .unwrap_or_default()
                    .chars()
                    .take(32)
                    .collect(),
                business_group: text(node, "BusinessGroupID")
                    .unwrap_or_default()
                    .chars()
                    .take(64)
                    .collect(),
                status: status.into(),
                ptz_type,
                resolution,
                ext_2022_json,
            },
        );
    }
    if total == 0 && count != 0 {
        return None;
    }
    if let Some(num) = list.attribute("Num")
        && num.parse::<usize>().ok()? != count
    {
        return None;
    }
    Some(Page { sn, total, items })
}
impl Batch {
    fn new(now: Instant) -> Self {
        Self {
            sn: rand::random::<u32>() % 999999 + 1,
            start: now,
            last: now,
            total: None,
            items: HashMap::new(),
            done: false,
            inconsistent: false,
        }
    }
    fn query(&self, config: &Config, peer: Peer, id: &str) -> String {
        let sn = self.sn;
        let body = format!(
            "<?xml version=\"1.0\"?>\r\n<Query><CmdType>Catalog</CmdType><SN>{sn}</SN><DeviceID>{id}</DeviceID></Query>\r\n"
        );
        let tag = rand::random::<u64>();
        let from = &config.platform_id;
        let realm = &config.realm;
        let local = config.listen;
        let protocol = peer.protocol();
        let remote = peer.addr;
        let len = body.len();
        format!(
            "MESSAGE sip:{id}@{remote} SIP/2.0\r\nVia: SIP/2.0/{protocol} {local};branch=z9hG4bK{tag};rport\r\nMax-Forwards: 70\r\nFrom: <sip:{from}@{realm}>;tag={tag}\r\nTo: <sip:{id}@{realm}>\r\nCall-ID: {tag}@{local}\r\nCSeq: {sn} MESSAGE\r\nContent-Type: Application/MANSCDP+xml\r\nContent-Length: {len}\r\n\r\n{body}"
        )
    }
    async fn commit(&self, db: &DbPool, id: &str, complete: bool) -> Result<(), sqlx::Error> {
        let mut tx = db.begin().await?;
        if complete {
            wvp_storage::db::query("UPDATE channels SET revision=0 WHERE device_id=?")
                .bind(id)
                .execute(&mut tx)
                .await?;
        }
        for (code, item) in &self.items {
            wvp_storage::db::query("INSERT INTO channels(device_id,code,name,parent,civil_code,business_group,source_type,ptz_type,resolution,ext_2022_json,status,revision) VALUES(?,?,?,?,?,?,'gb28181',?,?,?,?,?) ON CONFLICT(device_id,code) DO UPDATE SET name=excluded.name,parent=excluded.parent,civil_code=excluded.civil_code,business_group=excluded.business_group,source_type='gb28181',ptz_type=excluded.ptz_type,resolution=excluded.resolution,ext_2022_json=excluded.ext_2022_json,status=excluded.status,revision=excluded.revision,updated=CURRENT_TIMESTAMP")
                .bind(id).bind(code).bind(&item.name).bind(&item.parent).bind(&item.civil_code).bind(&item.business_group).bind(item.ptz_type).bind(&item.resolution).bind(&item.ext_2022_json).bind(&item.status).bind(self.sn).execute(&mut tx).await?;
        }
        if complete {
            wvp_storage::db::query("DELETE FROM channels WHERE device_id=? AND revision<>?")
                .bind(id)
                .bind(self.sn)
                .execute(&mut tx)
                .await?;
        }
        tx.commit().await
    }
}
impl Registrar {
    async fn finish(&mut self, id: &str, complete: bool) -> bool {
        let Some(batch) = self.catalogs.get_mut(id) else {
            return false;
        };
        let saved = batch.commit(&self.db, id, complete).await.is_ok();
        let status = if !saved || (!complete && batch.items.is_empty()) {
            "failed"
        } else if complete {
            "complete"
        } else {
            "partial"
        };
        batch.done = true;
        batch.items.clear();
        let (ev_bus, dev_status, dev_transport) = {
            let mut st = self.presence.write().await;
            st.sync.insert(id.into(), status);
            (st.events.clone(), st.status(id), st.transport(id))
        };
        if let Some(bus) = ev_bus {
            bus.publish_device_changed(
                id,
                "catalog",
                Some(dev_status),
                dev_transport,
                Some(status),
            );
            if saved {
                bus.publish_channels_changed(id, None, "sync");
            }
        }
        saved
    }
    pub(super) async fn receive_catalog(&mut self, id: &str, body: &str) -> Option<&'static str> {
        let page = parse(body, id)?;
        let Some(batch) = self.catalogs.get_mut(id) else {
            return Some("481 Call/Transaction Does Not Exist");
        };
        if batch.sn != page.sn {
            return Some("481 Call/Transaction Does Not Exist");
        }
        if batch.done {
            return Some("200 OK");
        }
        if *batch.total.get_or_insert(page.total) != page.total {
            batch.inconsistent = true
        }
        for (code, item) in page.items {
            if batch.items.len() >= LIMIT && !batch.items.contains_key(&code) {
                batch.inconsistent = true;
                return Some("413 Request Entity Too Large");
            }
            if batch.items.insert(code, item).is_none() {
                batch.last = Instant::now()
            }
        }
        if !batch.inconsistent && batch.items.len() == page.total && !self.finish(id, true).await {
            return Some("500 Server Internal Error");
        }
        Some("200 OK")
    }
    pub(super) async fn receive_notify(&self, id: &str, body: &str) -> Option<&'static str> {
        let xml = roxmltree::Document::parse(body).ok()?;
        let root = xml.root_element();
        if !root.has_tag_name("Notify")
            || text(root, "CmdType")? != "Catalog"
            || text(root, "DeviceID")? != id
        {
            return None;
        }
        let sn = text(root, "SN")
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(0);
        let list = root.children().find(|n| n.has_tag_name("DeviceList"))?;
        let mut tx = match self.db.begin().await {
            Ok(tx) => tx,
            Err(_) => return Some("500 Server Internal Error"),
        };
        let mut count = 0usize;
        for node in list.children().filter(Node::is_element) {
            if !node.has_tag_name("Item") {
                return None;
            }
            count += 1;
            let code = text(node, "DeviceID")?;
            if !digits(code, 20) || count > LIMIT {
                return None;
            }
            let event = text(node, "Event").unwrap_or("UPDATE").to_ascii_uppercase();
            if event == "DEL" {
                if wvp_storage::db::query("DELETE FROM channels WHERE device_id=? AND code=?")
                    .bind(id)
                    .bind(code)
                    .execute(&mut tx)
                    .await
                    .is_err()
                {
                    return Some("500 Server Internal Error");
                }
                continue;
            }
            if matches!(event.as_str(), "ON" | "OFF" | "VLOST" | "DEFECT") {
                let status = if event == "ON" { "ON" } else { "OFF" };
                let updated = wvp_storage::db::query(
                    "UPDATE channels SET status=?,updated=CURRENT_TIMESTAMP WHERE device_id=? AND code=?",
                )
                .bind(status)
                .bind(id)
                .bind(code)
                .execute(&mut tx)
                .await;
                let Ok(res) = updated else {
                    return Some("500 Server Internal Error");
                };
                if res.rows_affected() > 0 {
                    continue;
                }
            }
            let name: String = text(node, "Name")
                .unwrap_or(code)
                .chars()
                .take(128)
                .collect();
            let parent: String = text(node, "ParentID")
                .unwrap_or(id)
                .chars()
                .take(64)
                .collect();
            let civil_code: String = text(node, "CivilCode")
                .unwrap_or_default()
                .chars()
                .take(32)
                .collect();
            let business_group: String = text(node, "BusinessGroupID")
                .unwrap_or_default()
                .chars()
                .take(64)
                .collect();
            let status = match (event.as_str(), text(node, "Status")) {
                ("ON", _) | (_, Some("ON")) => "ON",
                ("OFF" | "VLOST" | "DEFECT", _) | (_, Some("OFF")) => "OFF",
                _ => "UNKNOWN",
            };
            if wvp_storage::db::query(
                "INSERT INTO channels(device_id,code,name,parent,civil_code,business_group,source_type,status,revision) VALUES(?,?,?,?,?,?,'gb28181',?,?) ON CONFLICT(device_id,code) DO UPDATE SET name=excluded.name,parent=excluded.parent,civil_code=CASE WHEN excluded.civil_code='' THEN channels.civil_code ELSE excluded.civil_code END,business_group=CASE WHEN excluded.business_group='' THEN channels.business_group ELSE excluded.business_group END,status=excluded.status,revision=excluded.revision,updated=CURRENT_TIMESTAMP",
            )
            .bind(id)
            .bind(code)
            .bind(name)
            .bind(parent)
            .bind(civil_code)
            .bind(business_group)
            .bind(status)
            .bind(sn)
            .execute(&mut tx)
            .await
            .is_err()
            {
                return Some("500 Server Internal Error");
            }
        }
        if tx.commit().await.is_err() {
            return Some("500 Server Internal Error");
        }
        if let Some(bus) = self.presence.read().await.events.clone() {
            bus.publish_channels_changed(id, None, "notify");
        }
        Some("200 OK")
    }
    pub(super) async fn poll_catalogs(&mut self) -> Vec<(Peer, String)> {
        let now = Instant::now();
        let mut send = Vec::new();
        let mut expired = Vec::new();
        {
            let mut state = self.presence.write().await;
            let Presence {
                devices,
                sync,
                info_queue,
                subscribe_queue,
                subscribed,
                alarm_subscribe_queue,
                alarm_subscribed,
                position_subscribe_queue,
                position_subscribed,
                ..
            } = &mut *state;
            for (id, status) in sync.iter_mut() {
                let reg = devices
                    .get(id)
                    .and_then(Option::as_ref)
                    .filter(|r| r.online(now));
                if *status == "queued" {
                    let Some(reg) = reg else {
                        *status = "failed";
                        continue;
                    };
                    if send.len() >= 10 {
                        continue;
                    }
                    let batch = Batch::new(now);
                    send.push((reg.peer, batch.query(&self.cfg, reg.peer, id)));
                    self.catalogs.insert(id.clone(), batch);
                    *status = "syncing";
                } else if *status == "syncing"
                    && let Some(b) = self.catalogs.get(id)
                    && (reg.is_none()
                        || now.duration_since(b.last) >= Duration::from_secs(8)
                        || now.duration_since(b.start) >= Duration::from_secs(60))
                {
                    expired.push(id.clone());
                }
            }
            let infos: Vec<String> = info_queue.drain().collect();
            for id in infos {
                if let Some(reg) = devices
                    .get(&id)
                    .and_then(Option::as_ref)
                    .filter(|r| r.online(now))
                {
                    send.push((
                        reg.peer,
                        info::query_packet(&self.cfg, reg.peer, &id, "DeviceInfo"),
                    ));
                    send.push((
                        reg.peer,
                        info::query_packet(&self.cfg, reg.peer, &id, "DeviceStatus"),
                    ));
                }
            }
            let subs: Vec<String> = subscribe_queue.drain().collect();
            for id in subs {
                if let Some(reg) = devices
                    .get(&id)
                    .and_then(Option::as_ref)
                    .filter(|r| r.online(now))
                {
                    let sn = rand::random::<u32>() % 999_999 + 1;
                    let body = format!(
                        "<?xml version=\"1.0\"?>\r\n<Query><CmdType>Catalog</CmdType><SN>{sn}</SN><DeviceID>{id}</DeviceID></Query>\r\n"
                    );
                    let tag = rand::random::<u64>();
                    let from = &self.cfg.platform_id;
                    let realm = &self.cfg.realm;
                    let local = self.cfg.listen;
                    let protocol = reg.peer.protocol();
                    let remote = reg.peer.addr;
                    let len = body.len();
                    let pkt = format!(
                        "SUBSCRIBE sip:{id}@{remote} SIP/2.0\r\nVia: SIP/2.0/{protocol} {local};branch=z9hG4bK{tag};rport\r\nMax-Forwards: 70\r\nFrom: <sip:{from}@{realm}>;tag={tag}\r\nTo: <sip:{id}@{realm}>\r\nCall-ID: {tag}@{local}\r\nCSeq: {sn} SUBSCRIBE\r\nContact: <sip:{from}@{local}>\r\nEvent: Catalog;id={sn}\r\nExpires: 3600\r\nContent-Type: Application/MANSCDP+xml\r\nContent-Length: {len}\r\n\r\n{body}"
                    );
                    send.push((reg.peer, pkt));
                    subscribed.insert(id, true);
                }
            }
            let alarm_subs: Vec<String> = alarm_subscribe_queue.drain().collect();
            for id in alarm_subs {
                if let Some(reg) = devices
                    .get(&id)
                    .and_then(Option::as_ref)
                    .filter(|r| r.online(now))
                {
                    send.push((
                        reg.peer,
                        alarm::alarm_subscribe_packet(&self.cfg, reg.peer, &id),
                    ));
                    alarm_subscribed.insert(id, true);
                }
            }
            let pos_subs: Vec<(String, u32)> = position_subscribe_queue.drain().collect();
            for (id, interval) in pos_subs {
                if let Some(reg) = devices
                    .get(&id)
                    .and_then(Option::as_ref)
                    .filter(|r| r.online(now))
                {
                    send.push((
                        reg.peer,
                        alarm::position_subscribe_packet(&self.cfg, reg.peer, &id, interval),
                    ));
                    position_subscribed.insert(id, true);
                }
            }
            record::flush_expired_queries(&mut state, now);
        }
        for id in expired {
            self.finish(&id, false).await;
        }
        send
    }
}
