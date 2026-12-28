//! SQL predicates for device and channel listings. Values are always bound.
use super::{App, Code, DbPool, ListPageQuery, internal};
use std::collections::HashMap;
use wvp_storage::db::{DbRow, query, query_scalar};

const DEVICES: &str = "FROM devices d WHERE d.source_type='gb28181' AND EXISTS (
    SELECT 1 FROM user_roles ur JOIN role_permissions rp ON rp.role=ur.role AND rp.action='device:list'
    JOIN role_channel_scopes rs ON rs.role=ur.role WHERE ur.username=? AND
    (rs.scope IN ('*', d.id, 'device:' || d.id) OR EXISTS (
        SELECT 1 FROM channels c WHERE c.device_id=d.id AND c.channel_id=rs.scope)))";

const CHANNELS: &str = "FROM channels c LEFT JOIN devices d ON d.id=c.device_id WHERE EXISTS (
    SELECT 1 FROM user_roles ur JOIN role_permissions rp ON rp.role=ur.role AND rp.action='device:list'
    JOIN role_channel_scopes rs ON rs.role=ur.role WHERE ur.username=?
    AND rs.scope IN ('*', c.channel_id, c.device_id, 'device:' || c.device_id))";

struct Filter {
    sql: String,
    args: Vec<String>,
}

fn literal_pattern(value: &str) -> String {
    value
        .replace('!', "!!")
        .replace('%', "!%")
        .replace('_', "!_")
}

impl Filter {
    fn new(scope: &str, user: &str) -> Self {
        Self {
            sql: scope.to_owned(),
            args: vec![user.to_owned()],
        }
    }

    fn and(&mut self, clause: &str, value: impl Into<String>) {
        self.sql.push_str(" AND ");
        self.sql.push_str(clause);
        self.args.push(value.into());
    }

    fn search(&mut self, columns: &[&str], keyword: &str) {
        if keyword.trim().is_empty() {
            return;
        }
        let pattern = format!("%{}%", literal_pattern(keyword.trim()));
        self.sql.push_str(" AND (");
        for (i, column) in columns.iter().enumerate() {
            if i > 0 {
                self.sql.push_str(" OR ");
            }
            self.sql
                .push_str(&format!("LOWER({column}) LIKE LOWER(?) ESCAPE '!'"));
            self.args.push(pattern.clone());
        }
        self.sql.push(')');
    }

    async fn fetch(
        self,
        db: &DbPool,
        fields: &str,
        order: &str,
        pq: &ListPageQuery,
        default_size: usize,
    ) -> Result<(Vec<DbRow>, usize), Code> {
        let paged = pq.page.is_some() || pq.page_size.is_some();
        let page_size = pq.page_size.unwrap_or(default_size).clamp(1, 200);
        let offset = pq
            .page
            .unwrap_or(1)
            .saturating_sub(1)
            .saturating_mul(page_size);
        let mut sql = format!("SELECT {fields} {} ORDER BY {order}", self.sql);
        if paged {
            sql.push_str(" LIMIT ? OFFSET ?");
        }
        // Use the same scoped filters and database snapshot for the total and the page,
        // including when deletion makes the requested page empty.
        let mut request = query(&sql);
        for value in &self.args {
            request = request.bind(value);
        }
        if !paged {
            let rows = request.fetch_all(db).await.map_err(internal)?;
            let total = rows.len();
            return Ok((rows, total));
        }
        let mut tx = db.begin().await.map_err(internal)?;
        if db.is_postgres() {
            query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
                .execute(&mut tx)
                .await
                .map_err(internal)?;
        }
        let count_sql = format!("SELECT COUNT(*) {}", self.sql);
        let mut count = query_scalar::<i64>(&count_sql);
        for value in self.args {
            count = count.bind(value);
        }
        let total = count.fetch_one(&mut tx).await.map_err(internal)? as usize;
        let rows = if offset >= total {
            Vec::new()
        } else {
            request
                .bind(page_size)
                .bind(offset)
                .fetch_all(&mut tx)
                .await
                .map_err(internal)?
        };
        tx.commit().await.map_err(internal)?;
        Ok((rows, total))
    }
}

pub(super) async fn channels(
    db: &DbPool,
    user: &str,
    pq: &ListPageQuery,
) -> Result<(Vec<DbRow>, usize), Code> {
    let mut filter = Filter::new(CHANNELS, user);
    if let Some(id) = &pq.device_id {
        filter.and("c.device_id=?", id);
    }
    if let Some(parent) = &pq.parent {
        filter.and("c.parent=?", parent);
        filter.sql.push_str(" AND c.parent<>c.device_id");
    }
    match pq.civil_code.trim() {
        "" => (),
        "unassigned" => filter.sql.push_str(" AND c.civil_code=''"),
        prefix => filter.and(
            "c.civil_code LIKE ? ESCAPE '!'",
            format!("{}%", literal_pattern(prefix)),
        ),
    }
    match pq.business_group.trim() {
        "" => (),
        "unassigned" => filter.sql.push_str(" AND c.business_group=''"),
        group => filter.and("c.business_group=?", group),
    }
    let status = pq.status.trim().to_ascii_uppercase();
    if !status.is_empty() && status != "ALL" {
        filter.and("UPPER(c.status)=?", status);
    }
    filter.search(
        &[
            "c.name",
            "d.name",
            "c.code",
            "c.civil_code",
            "c.business_group",
        ],
        &pq.q,
    );
    filter.fetch(db,
        "c.channel_id,c.device_id,COALESCE(d.name,'') AS device_name,c.code,c.name,c.parent,c.civil_code,c.business_group,c.source_type,c.status,c.updated",
        "c.device_id,c.code", pq, 50).await
}

#[derive(Default)]
pub(super) struct DeviceStats {
    pub online: usize,
    pub offline: usize,
    pub pending: usize,
    pub unconfigured: usize,
    pub issues: usize,
    pub states: HashMap<String, (&'static str, &'static str)>,
}

pub(super) async fn devices(
    app: &App,
    user: &str,
    pq: &ListPageQuery,
) -> Result<(Vec<DbRow>, usize, DeviceStats), Code> {
    let mut filter = Filter::new(DEVICES, user);
    let mut stats = DeviceStats::default();
    let status = pq.status.trim().to_ascii_lowercase();
    let by_status = !status.is_empty() && status != "all";
    if by_status || pq.page.is_some() || pq.page_size.is_some() {
        // Registration and sync states live in SIP memory. Only read scoped IDs for
        // global badges, then release the presence lock before any more database I/O.
        let ids = query_scalar::<String>(&format!("SELECT d.id {DEVICES}"))
            .bind(user)
            .fetch_all(&app.db)
            .await
            .map_err(internal)?;
        let mut matching = Vec::new();
        {
            let state = app.presence.read().await;
            for id in ids {
                let current = state.status(&id);
                let sync = state.sync_status(&id);
                match current {
                    "online" => stats.online += 1,
                    "offline" => stats.offline += 1,
                    "pending" => stats.pending += 1,
                    _ => stats.unconfigured += 1,
                }
                let issue = current == "offline" || matches!(sync, "partial" | "failed");
                stats.issues += usize::from(issue);
                if by_status && (status == current || (status == "issues" && issue)) {
                    matching.push(id.clone());
                }
                stats.states.insert(id, (current, sync));
            }
        }
        if by_status {
            // One parameter regardless of fleet size. Preserve the RBAC predicate above.
            let clause = if app.db.is_postgres() {
                "d.id IN (SELECT json_array_elements_text(CAST(? AS json)))"
            } else {
                "d.id IN (SELECT value FROM json_each(?))"
            };
            filter.and(clause, serde_json::to_string(&matching).map_err(internal)?);
        }
    }
    if !pq.zone.trim().is_empty() {
        filter.and(
            "LOWER(d.network_zone)=?",
            pq.zone.trim().to_ascii_lowercase(),
        );
    }
    filter.search(&["d.id", "d.name"], &pq.q);
    let (rows, total) = filter.fetch(&app.db,
        "d.id,d.name,d.created,d.manufacturer,d.model,d.firmware,d.max_channels,d.device_status,d.device_reason,d.rtp_mode,d.strict_ssrc,d.network_zone,d.gb_version,d.gb35114_enabled,d.sgcc_b_enabled,d.info_updated,d.status_updated",
        "d.created DESC,d.id DESC", pq, 25).await?;
    Ok((rows, total, stats))
}

pub(super) async fn tree(
    db: &DbPool,
    user: &str,
    mode: &str,
    summary: bool,
) -> Result<Vec<DbRow>, Code> {
    // Summary trees send only branches and counts. The original endpoint still
    // includes leaves for clients that use the tree as their complete directory.
    let sql = match (summary, mode) {
        (false, _) => format!("SELECT c.channel_id,c.device_id,COALESCE(d.name,c.device_id) AS device_name,
            c.code,c.name,c.parent,c.civil_code,c.business_group,c.source_type,c.status,1 AS direct_count
            {CHANNELS} ORDER BY c.device_id,c.code"),
        (true, "civil") => format!("SELECT '' AS device_id,'' AS parent,c.civil_code,'' AS business_group,
            COUNT(*) AS direct_count {CHANNELS} GROUP BY c.civil_code"),
        (true, "group") => format!("SELECT c.device_id,c.parent,'' AS civil_code,c.business_group,
            COUNT(*) AS direct_count {CHANNELS} GROUP BY c.device_id,c.parent,c.business_group"),
        (true, _) => format!("SELECT c.device_id,COALESCE(d.name,c.device_id) AS device_name,c.parent,
            '' AS civil_code,'' AS business_group,COUNT(*) AS direct_count
            {CHANNELS} GROUP BY c.device_id,d.name,c.parent"),
    };
    query(&sql).bind(user).fetch_all(db).await.map_err(internal)
}

#[derive(Default)]
pub(super) struct ProtocolCounts {
    pub onvif_total: usize,
    pub onvif_online: usize,
    pub jt808_total: usize,
    pub jt808_online: usize,
    pub vendor_total: usize,
    pub vendor_online: usize,
    pub offline_issues: Vec<serde_json::Value>,
}

pub(super) async fn count_external_protocols(
    db: &DbPool,
    user: &str,
    include_issues: bool,
) -> Result<ProtocolCounts, Code> {
    // Explicit wildcard access also includes devices without any channels.
    // Restricted users require a visible channel, never a role from another action.
    let projection = if include_issues {
        "SELECT kind,status,id,name,1 AS n FROM visible"
    } else {
        "SELECT kind,status,COUNT(*) AS n FROM visible GROUP BY kind,status"
    };
    let sql = format!(
        "WITH scopes AS (
            SELECT rs.scope FROM user_roles ur
            JOIN role_permissions rp ON rp.role=ur.role AND rp.action='device:list'
            JOIN role_channel_scopes rs ON rs.role=ur.role WHERE ur.username=?
        ), allowed AS (
            SELECT c.channel_id,c.device_id FROM channels c
            WHERE EXISTS (SELECT 1 FROM scopes s WHERE s.scope IN (c.channel_id,c.device_id,'device:' || c.device_id))
        ), visible AS (
            SELECT 'onvif' AS kind,d.status,COALESCE(NULLIF(d.gb_device_id,''),d.id) AS id,d.name
            FROM onvif_devices d WHERE EXISTS (SELECT 1 FROM scopes WHERE scope='*')
                OR d.id IN (SELECT p.onvif_device_id FROM onvif_profiles p JOIN allowed a ON a.channel_id=p.channel_id)
            UNION ALL
            SELECT 'jt808',d.status,d.gb_device_id,d.name FROM jt808_terminals d
            WHERE EXISTS (SELECT 1 FROM scopes WHERE scope='*')
                OR d.gb_device_id IN (SELECT device_id FROM allowed)
            UNION ALL
            SELECT 'vendor',d.status,COALESCE(NULLIF(d.gb_device_id,''),d.id),d.name
            FROM vendor_devices d WHERE EXISTS (SELECT 1 FROM scopes WHERE scope='*')
                OR d.id IN (SELECT p.vendor_device_id FROM vendor_channels p JOIN allowed a ON a.channel_id=p.channel_id)
        ) {projection}"
    );
    let rows = query(&sql)
        .bind(user)
        .fetch_all(db)
        .await
        .map_err(internal)?;
    let mut out = ProtocolCounts::default();
    for row in rows {
        let kind = row.get::<String, _>("kind");
        let n = row.get::<i64, _>("n") as usize;
        let (total, online) = match kind.as_str() {
            "onvif" => (&mut out.onvif_total, &mut out.onvif_online),
            "jt808" => (&mut out.jt808_total, &mut out.jt808_online),
            "vendor" => (&mut out.vendor_total, &mut out.vendor_online),
            _ => continue,
        };
        *total += n;
        if row.get::<String, _>("status") == "online" {
            *online += n;
        } else if include_issues {
            out.offline_issues.push(serde_json::json!({
                "id": row.get::<String,_>("id"),
                "name": row.get::<String,_>("name"),
                "status": "offline", "sync": "idle", "protocol": kind,
            }));
        }
    }
    Ok(out)
}

#[derive(Default)]
pub(crate) struct ScopedCounts {
    pub total: usize,
    pub online: usize,
    pub offline: usize,
}

const ONVIF_DEVICES: &str = "FROM onvif_devices d WHERE EXISTS (
    SELECT 1 FROM user_roles ur JOIN role_permissions rp ON rp.role=ur.role AND rp.action='device:list'
    JOIN role_channel_scopes rs ON rs.role=ur.role WHERE ur.username=? AND
    (rs.scope='*' OR EXISTS (
        SELECT 1 FROM onvif_profiles p JOIN channels c ON c.channel_id=p.channel_id
        WHERE p.onvif_device_id=d.id AND rs.scope IN (c.channel_id, c.device_id, 'device:' || c.device_id))))";

const JT808_TERMINALS: &str = "FROM jt808_terminals d WHERE EXISTS (
    SELECT 1 FROM user_roles ur JOIN role_permissions rp ON rp.role=ur.role AND rp.action='device:list'
    JOIN role_channel_scopes rs ON rs.role=ur.role WHERE ur.username=? AND
    (rs.scope IN ('*', d.gb_device_id, 'device:' || d.gb_device_id) OR EXISTS (
        SELECT 1 FROM channels c WHERE c.device_id=d.gb_device_id AND c.channel_id=rs.scope)))";

const VENDOR_DEVICES: &str = "FROM vendor_devices d JOIN vendor_gateways g ON g.id=d.gateway_id WHERE EXISTS (
    SELECT 1 FROM user_roles ur JOIN role_permissions rp ON rp.role=ur.role AND rp.action='device:list'
    JOIN role_channel_scopes rs ON rs.role=ur.role WHERE ur.username=? AND
    (rs.scope='*' OR EXISTS (
        SELECT 1 FROM vendor_channels p JOIN channels c ON c.channel_id=p.channel_id
        WHERE p.vendor_device_id=d.id AND rs.scope IN (c.channel_id, c.device_id, 'device:' || c.device_id))))";

async fn count_by_status(db: &DbPool, scope: &str, user: &str) -> Result<ScopedCounts, Code> {
    let sql = format!("SELECT d.status, COUNT(*) AS n {scope} GROUP BY d.status");
    let rows = query(&sql)
        .bind(user)
        .fetch_all(db)
        .await
        .map_err(internal)?;
    let mut c = ScopedCounts::default();
    for r in rows {
        let n = r.get::<i64, _>("n") as usize;
        c.total += n;
        if r.get::<String, _>("status") == "online" {
            c.online += n;
        } else {
            c.offline += n;
        }
    }
    Ok(c)
}

fn page_query(page: Option<usize>, page_size: Option<usize>) -> ListPageQuery {
    ListPageQuery {
        page,
        page_size,
        ..Default::default()
    }
}

pub(crate) async fn onvif_devices(
    db: &DbPool,
    user: &str,
    q: &str,
    status: &str,
    zone: &str,
    page: Option<usize>,
    page_size: Option<usize>,
) -> Result<(Vec<DbRow>, usize, ScopedCounts, HashMap<String, Vec<DbRow>>), Code> {
    let counts = count_by_status(db, ONVIF_DEVICES, user).await?;
    let mut filter = Filter::new(ONVIF_DEVICES, user);
    let st = status.trim().to_ascii_lowercase();
    if !st.is_empty() && st != "all" {
        if st == "online" {
            filter.sql.push_str(" AND d.status='online'");
        } else {
            filter.sql.push_str(" AND d.status<>'online'");
        }
    }
    let zn = zone.trim().to_ascii_lowercase();
    if !zn.is_empty() && zn != "all" {
        filter.and("LOWER(d.network_zone)=?", zn);
    }
    filter.search(
        &[
            "d.name",
            "d.xaddr",
            "d.manufacturer",
            "d.model",
            "d.gb_device_id",
            "d.network_zone",
        ],
        q,
    );
    let (rows, total) = filter
        .fetch(
            db,
            "d.id,d.name,d.xaddr,d.username,d.manufacturer,d.model,d.firmware,d.serial_number,d.gb_device_id,d.network_zone,d.status,d.last_seen,d.created",
            "d.created DESC, d.id DESC",
            &page_query(page, page_size),
            25,
        )
        .await?;
    let mut profiles_by_dev: HashMap<String, Vec<DbRow>> = HashMap::new();
    if !rows.is_empty() {
        let dev_ids: Vec<String> = rows.iter().map(|r| r.get::<String, _>("id")).collect();
        let ids_json = serde_json::to_string(&dev_ids).map_err(internal)?;
        let in_clause = if db.is_postgres() {
            "p.onvif_device_id IN (SELECT json_array_elements_text(CAST(? AS json)))"
        } else {
            "p.onvif_device_id IN (SELECT value FROM json_each(?))"
        };
        let prof_sql = format!(
            "SELECT p.id,p.onvif_device_id,p.channel_id,p.profile_token,p.video_source_token,p.name,p.rtsp_uri,p.stream_id,p.width,p.height,p.encoding \
             FROM onvif_profiles p JOIN channels c ON c.channel_id=p.channel_id \
             WHERE {in_clause} AND EXISTS ( \
               SELECT 1 FROM user_roles ur JOIN role_permissions rp ON rp.role=ur.role AND rp.action='device:list' \
               JOIN role_channel_scopes rs ON rs.role=ur.role WHERE ur.username=? \
               AND rs.scope IN ('*', c.channel_id, c.device_id, 'device:' || c.device_id) \
             ) ORDER BY p.id ASC"
        );
        let prof_rows = query(&prof_sql)
            .bind(&ids_json)
            .bind(user)
            .fetch_all(db)
            .await
            .map_err(internal)?;
        for pr in prof_rows {
            let did: String = pr.get("onvif_device_id");
            profiles_by_dev.entry(did).or_default().push(pr);
        }
    }
    Ok((rows, total, counts, profiles_by_dev))
}

pub(crate) async fn jt808_terminals(
    db: &DbPool,
    user: &str,
    q: &str,
    status: &str,
    page: Option<usize>,
    page_size: Option<usize>,
) -> Result<(Vec<DbRow>, usize, ScopedCounts), Code> {
    let counts = count_by_status(db, JT808_TERMINALS, user).await?;
    let mut filter = Filter::new(JT808_TERMINALS, user);
    let st = status.trim().to_ascii_lowercase();
    if !st.is_empty() && st != "all" {
        if st == "online" {
            filter.sql.push_str(" AND d.status='online'");
        } else {
            filter.sql.push_str(" AND d.status<>'online'");
        }
    }
    filter.search(&["d.name", "d.phone", "d.plate_no", "d.gb_device_id"], q);
    let (rows, total) = filter
        .fetch(
            db,
            "d.id,d.phone,d.name,d.plate_no,d.plate_color,d.protocol_version,d.channel_count,d.gb_device_id,d.status,d.last_seen,d.last_lng,d.last_lat,d.created",
            "d.created DESC, d.id DESC",
            &page_query(page, page_size),
            25,
        )
        .await?;
    Ok((rows, total, counts))
}

pub(crate) async fn vendor_devices(
    db: &DbPool,
    user: &str,
    q: &str,
    status: &str,
    page: Option<usize>,
    page_size: Option<usize>,
) -> Result<(Vec<DbRow>, usize, ScopedCounts, HashMap<String, Vec<DbRow>>), Code> {
    let counts = count_by_status(db, VENDOR_DEVICES, user).await?;
    let mut filter = Filter::new(VENDOR_DEVICES, user);
    let st = status.trim().to_ascii_lowercase();
    if !st.is_empty() && st != "all" {
        if st == "online" {
            filter.sql.push_str(" AND d.status='online'");
        } else {
            filter.sql.push_str(" AND d.status<>'online'");
        }
    }
    filter.search(
        &[
            "d.name",
            "d.device_code",
            "g.name",
            "g.vendor",
            "d.model",
            "d.gb_device_id",
        ],
        q,
    );
    let (rows, total) = filter
        .fetch(
            db,
            "d.id,d.gateway_id,g.name AS gateway_name,g.vendor,d.device_code,d.name,d.model,d.gb_device_id,d.status,d.last_seen",
            "d.id DESC",
            &page_query(page, page_size),
            25,
        )
        .await?;
    let mut channels_by_dev: HashMap<String, Vec<DbRow>> = HashMap::new();
    if !rows.is_empty() {
        let dev_ids: Vec<String> = rows.iter().map(|r| r.get::<String, _>("id")).collect();
        let ids_json = serde_json::to_string(&dev_ids).map_err(internal)?;
        let in_clause = if db.is_postgres() {
            "p.vendor_device_id IN (SELECT json_array_elements_text(CAST(? AS json)))"
        } else {
            "p.vendor_device_id IN (SELECT value FROM json_each(?))"
        };
        let ch_sql = format!(
            "SELECT p.id,p.vendor_device_id,p.channel_id,p.channel_no,p.name,p.stream_id,p.online \
             FROM vendor_channels p JOIN channels c ON c.channel_id=p.channel_id \
             WHERE {in_clause} AND EXISTS ( \
               SELECT 1 FROM user_roles ur JOIN role_permissions rp ON rp.role=ur.role AND rp.action='device:list' \
               JOIN role_channel_scopes rs ON rs.role=ur.role WHERE ur.username=? \
               AND rs.scope IN ('*', c.channel_id, c.device_id, 'device:' || c.device_id) \
             ) ORDER BY p.channel_no ASC"
        );
        let ch_rows = query(&ch_sql)
            .bind(&ids_json)
            .bind(user)
            .fetch_all(db)
            .await
            .map_err(internal)?;
        for cr in ch_rows {
            let vid: String = cr.get("vendor_device_id");
            channels_by_dev.entry(vid).or_default().push(cr);
        }
    }
    Ok((rows, total, counts, channels_by_dev))
}
