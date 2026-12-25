use serde_json::json;
use std::path::PathBuf;
use wvp_adapter_vendor_sdk::ipc::WorkerSupervisor;

#[tokio::test]
async fn isolated_worker_rpc_crash_isolation_and_auto_restart() {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_wvp-vendor-worker"));
    let sup = WorkerSupervisor::new("dahua_sdk", "/opt/mock/libdhnetsdk.so", bin);
    let pid1 = sup.ensure_running().await.unwrap();
    let pong = sup.call("ping", json!({})).await.unwrap();
    assert_eq!(pong["status"], "ok");

    let _ = sup.call("crash_test", json!({})).await;
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    let pong2 = sup.call("ping", json!({})).await.unwrap();
    assert_eq!(pong2["status"], "ok");
    let h = sup.health().await;
    assert!(h.restart_count >= 1);
    assert_ne!(h.pid, Some(pid1));
    sup.shutdown().await;
}
