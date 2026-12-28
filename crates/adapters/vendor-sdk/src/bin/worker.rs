use serde_json::{Value, json};
use std::io::Write;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
};
use wvp_adapter_vendor_sdk::{
    ffi::{MockVendorDriver, VendorSdkDriver, probe_native_library},
    ipc::{RpcRequest, RpcResponse},
};

fn parse_arg(args: &[String], flag: &str, default: &str) -> String {
    args.windows(2)
        .find(|w| w[0] == flag)
        .map(|w| w[1].clone())
        .unwrap_or_else(|| default.to_owned())
}

async fn handle_client(stream: TcpStream, vendor: String, lib_path: String) {
    let driver = MockVendorDriver::from_vendor(&vendor);
    let (rd, mut wr) = stream.into_split();
    let mut lines = BufReader::new(rd).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: RpcRequest = match serde_json::from_str(trimmed) {
            Ok(r) => r,
            Err(e) => {
                let resp = RpcResponse {
                    id: 0,
                    ok: false,
                    result: Value::Null,
                    error: format!("invalid rpc json: {e}"),
                };
                let mut out = serde_json::to_vec(&resp).unwrap_or_default();
                out.push(b'\n');
                let _ = wr.write_all(&out).await;
                continue;
            }
        };
        let resp = dispatch(&driver, &vendor, &lib_path, req).await;
        let mut out = serde_json::to_vec(&resp).unwrap_or_default();
        out.push(b'\n');
        if wr.write_all(&out).await.is_err() {
            break;
        }
    }
}

async fn dispatch(
    driver: &MockVendorDriver,
    vendor: &str,
    lib_path: &str,
    req: RpcRequest,
) -> RpcResponse {
    let id = req.id;
    let params = &req.params;
    let device_code = params["device_code"].as_str().unwrap_or("");
    let channel_no = params["channel_no"].as_u64().unwrap_or(1) as u32;

    let res: Result<Value, String> = match req.method.as_str() {
        "ping" => Ok(json!({
            "status": "ok",
            "pid": std::process::id(),
            "vendor": vendor,
        })),
        "plugin_probe" => {
            serde_json::to_value(probe_native_library(vendor, lib_path)).map_err(|e| e.to_string())
        }
        "login" => driver
            .login(device_code, params["secret"].as_str().unwrap_or(""))
            .await
            .map(|session| json!({"session": session})),
        "catalog" => driver
            .catalog(device_code)
            .await
            .and_then(|channels| serde_json::to_value(channels).map_err(|e| e.to_string()))
            .map(|channels| json!({"channels": channels})),
        "live_start" => driver
            .start_live(device_code, channel_no)
            .await
            .map(|rtsp_url| json!({"rtsp_url": rtsp_url})),
        "live_stop" => Ok(json!({"stopped": true})),
        "playback_start" => driver
            .start_playback(
                device_code,
                channel_no,
                params["start_time"].as_str().unwrap_or(""),
                params["end_time"].as_str().unwrap_or(""),
            )
            .await
            .map(|rtsp_url| json!({"rtsp_url": rtsp_url})),
        "ptz" => driver
            .ptz_control(
                device_code,
                channel_no,
                params["cmd"].as_str().unwrap_or(""),
            )
            .await
            .map(|()| json!({"ok": true})),
        "crash_test" => std::process::exit(42),
        other => Err(format!("unknown method: {other}")),
    };

    match res {
        Ok(result) => RpcResponse {
            id,
            ok: true,
            result,
            error: String::new(),
        },
        Err(error) => RpcResponse {
            id,
            ok: false,
            result: Value::Null,
            error,
        },
    }
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let vendor = parse_arg(&args, "--vendor", "dahua_sdk");
    let lib_path = parse_arg(&args, "--lib-path", "");

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("worker bind failed");
    let addr = listener.local_addr().expect("worker local_addr failed");
    println!("LISTEN={addr}");
    let _ = std::io::stdout().flush();

    loop {
        let Ok((stream, _)) = listener.accept().await else {
            continue;
        };
        let v = vendor.clone();
        let l = lib_path.clone();
        tokio::spawn(handle_client(stream, v, l));
    }
}
