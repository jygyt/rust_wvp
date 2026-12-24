use super::*;
use roxmltree::Node;
const LIMIT: usize = 10000;
#[derive(Debug)]
struct Item {
    name: String,
    parent: String,
    status: String,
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
                status: status.into(),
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
    async fn commit(&self, db: &SqlitePool, id: &str, complete: bool) -> Result<(), sqlx::Error> {
        let mut tx = db.begin().await?;
        if complete {
            sqlx::query("UPDATE channels SET revision=0 WHERE device_id=?")
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        for (code, item) in &self.items {
            sqlx::query("INSERT INTO channels(device_id,code,name,parent,status,revision) VALUES(?,?,?,?,?,?) ON CONFLICT(device_id,code) DO UPDATE SET name=excluded.name,parent=excluded.parent,status=excluded.status,revision=excluded.revision,updated=CURRENT_TIMESTAMP")
                .bind(id).bind(code).bind(&item.name).bind(&item.parent).bind(&item.status).bind(self.sn).execute(&mut *tx).await?;
        }
        if complete {
            sqlx::query("DELETE FROM channels WHERE device_id=? AND revision<>?")
                .bind(id)
                .bind(self.sn)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await
    }
}
impl Registrar {
    async fn finish(&mut self, id: &str, complete: bool) -> bool {
        let batch = self.catalogs.get_mut(id).unwrap();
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
        self.presence.write().await.sync.insert(id.into(), status);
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
    pub(super) async fn poll_catalogs(&mut self) -> Vec<(Peer, String)> {
        let now = Instant::now();
        let mut send = Vec::new();
        let mut expired = Vec::new();
        {
            let mut state = self.presence.write().await;
            let Presence { devices, sync, .. } = &mut *state;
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
        }
        for id in expired {
            self.finish(&id, false).await;
        }
        send
    }
}
