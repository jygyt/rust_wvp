use super::*;
use wvp_storage::db::query;

async fn read_json(res: axum::response::Response) -> Value {
    serde_json::from_slice(&axum::body::to_bytes(res.into_body(), 131072).await.unwrap()).unwrap()
}

#[tokio::test]
async fn multi_protocol_sql_pagination_filters_escaping_and_rbac_scopes() {
    let app = init("sqlite::memory:").await.unwrap();
    let admin = cookie(
        &call(
            &app,
            "login",
            "",
            Some(json!({"setup": true, "password": "SqlPage-Admin-12345"})),
        )
        .await,
    );

    // Seed 5 ONVIF devices across zone-a / zone-b and online / offline, 2 profiles each.
    for i in 1..=5 {
        let did = format!("onv-{i}");
        let gb = format!("8200000000132000000{i}");
        let zone = if i % 2 == 0 { "zone-b" } else { "zone-a" };
        let st = if i <= 3 { "online" } else { "offline" };
        let name = if i == 2 {
            "门岗_100%_ONVIF".to_owned()
        } else {
            format!("ONVIF摄像机-{i}")
        };
        query("INSERT INTO devices(id,name,source_type,network_zone) VALUES(?,?,'onvif',?)")
            .bind(&gb)
            .bind(&name)
            .bind(zone)
            .execute(&app.db)
            .await
            .unwrap();
        query("INSERT INTO onvif_devices(id,name,xaddr,gb_device_id,network_zone,status,created) VALUES(?,?,?,?,?,?,?)")
            .bind(&did)
            .bind(&name)
            .bind(format!("http://10.0.0.{i}/onvif/device_service"))
            .bind(&gb)
            .bind(zone)
            .bind(st)
            .bind(format!("2026-12-28 00:0{i}:00"))
            .execute(&app.db)
            .await
            .unwrap();
        for p in 1..=2 {
            let ch = format!("ch-onv-{i}-{p}");
            query("INSERT INTO channels(channel_id,device_id,code,name,parent,source_type,status,revision) VALUES(?,?,?,?,?,'onvif','ON',1)")
                .bind(&ch)
                .bind(&gb)
                .bind(format!("82000000001310000{i}0{p}"))
                .bind(format!("{name}-p{p}"))
                .bind(&gb)
                .execute(&app.db)
                .await
                .unwrap();
            query("INSERT INTO onvif_profiles(id,onvif_device_id,channel_id,profile_token,name,rtsp_uri,stream_id) VALUES(?,?,?,?,?,?,?)")
                .bind(format!("prof-{i}-{p}"))
                .bind(&did)
                .bind(&ch)
                .bind(format!("tok-{p}"))
                .bind(format!("Profile{p}"))
                .bind(format!("rtsp://10.0.0.{i}/stream{p}"))
                .bind(format!("wvp_onvif_p{i}_{p}"))
                .execute(&app.db)
                .await
                .unwrap();
        }
    }

    // Seed 5 JT808 terminals with varied status and plates.
    for i in 1..=5 {
        let tid = format!("jt-{i}");
        let gb = format!("8080000000132000000{i}");
        let phone = format!("1380000000{i}");
        let st = if i <= 2 { "online" } else { "offline" };
        let plate = if i == 3 {
            "京A_100%".to_owned()
        } else {
            format!("沪B8000{i}")
        };
        query("INSERT INTO devices(id,name,source_type) VALUES(?,?,'jt808')")
            .bind(&gb)
            .bind(format!("车载终端-{i}"))
            .execute(&app.db)
            .await
            .unwrap();
        query("INSERT INTO jt808_terminals(id,phone,name,plate_no,gb_device_id,status,created) VALUES(?,?,?,?,?,?,?)")
            .bind(&tid)
            .bind(&phone)
            .bind(format!("车载终端-{i}"))
            .bind(&plate)
            .bind(&gb)
            .bind(st)
            .bind(format!("2026-12-28 00:0{i}:00"))
            .execute(&app.db)
            .await
            .unwrap();
        query("INSERT INTO channels(channel_id,device_id,code,name,parent,source_type,status,revision) VALUES(?,?,?,?,?,'jt808','ON',1)")
            .bind(format!("ch-jt-{i}-1"))
            .bind(&gb)
            .bind(format!("808000000013100000{i}1"))
            .bind(format!("车载-{i}-CH1"))
            .bind(&gb)
            .execute(&app.db)
            .await
            .unwrap();
    }

    // Seed 1 vendor gateway + 5 vendor devices with 2 channels each.
    query("INSERT INTO vendor_gateways(id,name,vendor,enabled) VALUES('gw-1','海康网关','hikvision_isup',1)")
        .execute(&app.db)
        .await
        .unwrap();
    for i in 1..=5 {
        let vid = format!("vdev-{i}");
        let gb = format!("8300000000132000000{i}");
        let st = if i <= 4 { "online" } else { "offline" };
        let name = if i == 4 {
            "厂区_50%_球机".to_owned()
        } else {
            format!("厂商设备-{i}")
        };
        query("INSERT INTO devices(id,name,source_type) VALUES(?,?,'vendor')")
            .bind(&gb)
            .bind(&name)
            .execute(&app.db)
            .await
            .unwrap();
        query("INSERT INTO vendor_devices(id,gateway_id,device_code,name,model,gb_device_id,status) VALUES(?,'gw-1',?,?,'DS-9000',?,?)")
            .bind(&vid)
            .bind(format!("ISUP-00{i}"))
            .bind(&name)
            .bind(&gb)
            .bind(st)
            .execute(&app.db)
            .await
            .unwrap();
        for c in 1..=2 {
            let ch = format!("ch-v-{i}-{c}");
            query("INSERT INTO channels(channel_id,device_id,code,name,parent,source_type,status,revision) VALUES(?,?,?,?,?,'vendor','ON',1)")
                .bind(&ch)
                .bind(&gb)
                .bind(format!("83000000001310000{i}0{c}"))
                .bind(format!("{name}-ch{c}"))
                .bind(&gb)
                .execute(&app.db)
                .await
                .unwrap();
            query("INSERT INTO vendor_channels(id,vendor_device_id,channel_id,channel_no,name,stream_id,online) VALUES(?,?,?,?,?,?,1)")
                .bind(format!("vch-{i}-{c}"))
                .bind(&vid)
                .bind(&ch)
                .bind(c)
                .bind(format!("CH{c}"))
                .bind(format!("wvp_vendor_{i}_{c}"))
                .execute(&app.db)
                .await
                .unwrap();
        }
    }

    // 1. ONVIF SQL pagination + literal LIKE escaping (`_100%`) + zone/status filter + counts.
    let onv_p1 =
        read_json(call(&app, "onvif/devices?page=1&page_size=2", &admin, None).await).await;
    assert_eq!(onv_p1["total"], 5);
    assert_eq!(onv_p1["items"].as_array().unwrap().len(), 2);
    assert_eq!(onv_p1["counts"]["total"], 5);
    assert_eq!(onv_p1["counts"]["online"], 3);
    assert_eq!(onv_p1["counts"]["offline"], 2);
    assert_eq!(onv_p1["items"][0]["profiles"].as_array().unwrap().len(), 2);

    let onv_esc = read_json(
        call(
            &app,
            "onvif/devices?page=1&page_size=10&q=_100%25",
            &admin,
            None,
        )
        .await,
    )
    .await;
    assert_eq!(onv_esc["total"], 1);
    assert_eq!(onv_esc["items"][0]["id"], "onv-2");

    let onv_zone = read_json(
        call(
            &app,
            "onvif/devices?page=1&page_size=10&network_zone=zone-b&status=offline",
            &admin,
            None,
        )
        .await,
    )
    .await;
    assert_eq!(onv_zone["total"], 1);
    assert_eq!(onv_zone["items"][0]["id"], "onv-4");

    // 2. JT808 SQL pagination + literal escaping + status filter.
    let jt_p2 =
        read_json(call(&app, "jt808/terminals?page=2&page_size=2", &admin, None).await).await;
    assert_eq!(jt_p2["total"], 5);
    assert_eq!(jt_p2["items"].as_array().unwrap().len(), 2);
    assert_eq!(jt_p2["counts"]["online"], 2);
    assert_eq!(jt_p2["counts"]["offline"], 3);

    let jt_esc = read_json(
        call(
            &app,
            "jt808/terminals?page=1&page_size=10&q=_100%25",
            &admin,
            None,
        )
        .await,
    )
    .await;
    assert_eq!(jt_esc["total"], 1);
    assert_eq!(jt_esc["items"][0]["id"], "jt-3");

    // 3. Vendor SDK SQL pagination + literal escaping + status filter.
    let v_p1 = read_json(call(&app, "vendor/devices?page=1&page_size=2", &admin, None).await).await;
    assert_eq!(v_p1["total"], 5);
    assert_eq!(v_p1["items"].as_array().unwrap().len(), 2);
    assert_eq!(v_p1["counts"]["online"], 4);
    assert_eq!(v_p1["counts"]["offline"], 1);
    assert_eq!(v_p1["items"][0]["channels"].as_array().unwrap().len(), 2);

    let v_esc = read_json(
        call(
            &app,
            "vendor/devices?page=1&page_size=10&q=_50%25",
            &admin,
            None,
        )
        .await,
    )
    .await;
    assert_eq!(v_esc["total"], 1);
    assert_eq!(v_esc["items"][0]["id"], "vdev-4");

    // 4. Restricted RBAC user scoped to exactly 1 ONVIF channel, 1 JT808 channel, 1 Vendor channel.
    assert_eq!(
        call(
            &app,
            "roles",
            &admin,
            Some(json!({
                "name": "scoped_multi",
                "description": "多协议受限员",
                "actions": ["device:list"],
                "scopes": ["ch-onv-1-2", "ch-jt-2-1", "ch-v-3-1"]
            })),
        )
        .await
        .status(),
        Code::OK
    );
    assert_eq!(
        call(
            &app,
            "users",
            &admin,
            Some(json!({"username":"limited","password":"Limited-pass-12345","roles":["scoped_multi"]})),
        )
        .await
        .status(),
        Code::CREATED
    );
    let limited = cookie(
        &call(
            &app,
            "login",
            "",
            Some(json!({"username":"limited","password":"Limited-pass-12345"})),
        )
        .await,
    );

    let lo = read_json(call(&app, "onvif/devices?page=1&page_size=10", &limited, None).await).await;
    assert_eq!(lo["total"], 1);
    assert_eq!(lo["counts"]["total"], 1);
    assert_eq!(lo["items"][0]["id"], "onv-1");
    assert_eq!(lo["items"][0]["profiles"].as_array().unwrap().len(), 1);
    assert_eq!(lo["items"][0]["profiles"][0]["channel_id"], "ch-onv-1-2");

    let lj =
        read_json(call(&app, "jt808/terminals?page=1&page_size=10", &limited, None).await).await;
    assert_eq!(lj["total"], 1);
    assert_eq!(lj["counts"]["total"], 1);
    assert_eq!(lj["items"][0]["id"], "jt-2");

    let lv =
        read_json(call(&app, "vendor/devices?page=1&page_size=10", &limited, None).await).await;
    assert_eq!(lv["total"], 1);
    assert_eq!(lv["counts"]["total"], 1);
    assert_eq!(lv["items"][0]["id"], "vdev-3");
    assert_eq!(lv["items"][0]["channels"].as_array().unwrap().len(), 1);
    assert_eq!(lv["items"][0]["channels"][0]["channel_id"], "ch-v-3-1");

    // 5. Overview reports recording plan missing count & media node anomalies.
    query("INSERT INTO record_plans(channel_id,enabled,recording) VALUES('ch-onv-1-1',1,0),('ch-onv-1-2',1,1)")
        .execute(&app.db)
        .await
        .unwrap();
    query("INSERT INTO media_nodes(id,name,url,secret,enabled,status,last_error) VALUES('zlm-bad','异常节点','https://10.0.0.99:8443','sec',1,'offline','探测失败')")
        .execute(&app.db)
        .await
        .unwrap();
    let ov = read_json(call(&app, "overview", &admin, None).await).await;
    assert_eq!(ov["recording"]["enabled_plans"], 2);
    assert_eq!(ov["recording"]["active"], 1);
    assert_eq!(ov["recording"]["missing"], 1);
    assert_eq!(ov["media_nodes"]["offline"], 1);
    assert_eq!(ov["media_node_issues"].as_array().unwrap().len(), 1);
}
