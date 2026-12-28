//! Optional native SDK dynamic library FFI plugin ABI (`HCNetSDK`/`dhnetsdk`)
//! plus full pure-Rust mock drivers for Hikvision and Dahua.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VendorChannelMeta {
    pub channel_no: u32,
    pub name: String,
    pub online: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativePluginProbe {
    pub vendor: String,
    pub lib_path: String,
    pub loaded: bool,
    pub mode: String,
}

#[repr(C)]
pub struct NativePluginAbi {
    pub abi_version: u32,
    pub login: Option<extern "C" fn(addr: *const u8, len: usize) -> i32>,
    pub logout: Option<extern "C" fn(handle: i32) -> i32>,
}

/// Probes whether a native vendor SDK dynamic library exists on disk.
/// Does not load arbitrary binaries into the host process; actual FFI loading
/// belongs strictly inside the isolated worker subprocess via `NativePluginAbi`.
pub fn probe_native_library(vendor: &str, lib_path: &str) -> NativePluginProbe {
    let trimmed = lib_path.trim();
    let exists = !trimmed.is_empty() && Path::new(trimmed).is_file();
    NativePluginProbe {
        vendor: vendor.to_owned(),
        lib_path: trimmed.to_owned(),
        loaded: false,
        mode: if exists {
            "native_plugin_available".into()
        } else {
            "mock_driver".into()
        },
    }
}

#[async_trait]
pub trait VendorSdkDriver: Send + Sync {
    fn vendor(&self) -> &'static str;
    async fn login(&self, device_code: &str, secret: &str) -> Result<String, String>;
    async fn catalog(&self, device_code: &str) -> Result<Vec<VendorChannelMeta>, String>;
    async fn start_live(&self, device_code: &str, channel_no: u32) -> Result<String, String>;
    async fn start_playback(
        &self,
        device_code: &str,
        channel_no: u32,
        start_time: &str,
        end_time: &str,
    ) -> Result<String, String>;
    async fn ptz_control(
        &self,
        device_code: &str,
        channel_no: u32,
        cmd: &str,
    ) -> Result<(), String>;
}

#[derive(Clone, Debug, Default)]
pub struct MockVendorDriver {
    pub vendor_kind: String,
}

impl MockVendorDriver {
    pub fn dahua() -> Self {
        Self {
            vendor_kind: "dahua_sdk".into(),
        }
    }

    pub fn hikvision() -> Self {
        Self {
            vendor_kind: "hikvision_sdk".into(),
        }
    }

    pub fn from_vendor(vendor: &str) -> Self {
        if vendor.contains("hikvision") || vendor.contains("isup") {
            Self::hikvision()
        } else {
            Self::dahua()
        }
    }
}

fn valid_ptz_cmd(cmd: &str) -> bool {
    matches!(
        cmd.trim().to_ascii_lowercase().as_str(),
        "up" | "down"
            | "left"
            | "right"
            | "up-left"
            | "up-right"
            | "down-left"
            | "down-right"
            | "in"
            | "out"
            | "zoom_in"
            | "zoom_out"
            | "stop"
    )
}

#[async_trait]
impl VendorSdkDriver for MockVendorDriver {
    fn vendor(&self) -> &'static str {
        if self.vendor_kind == "hikvision_sdk" {
            "hikvision_sdk"
        } else {
            "dahua_sdk"
        }
    }

    async fn login(&self, device_code: &str, secret: &str) -> Result<String, String> {
        let code = device_code.trim();
        if code.is_empty() || secret.is_empty() {
            return Err("device_code and secret are required".into());
        }
        Ok(format!("{}-session-{code}", self.vendor()))
    }

    async fn catalog(&self, device_code: &str) -> Result<Vec<VendorChannelMeta>, String> {
        let code = device_code.trim();
        if code.is_empty() {
            return Err("device_code is required".into());
        }
        let label = if self.vendor() == "hikvision_sdk" {
            "海康"
        } else {
            "大华"
        };
        Ok(vec![
            VendorChannelMeta {
                channel_no: 1,
                name: format!("{label} {code} 主通道 1"),
                online: true,
            },
            VendorChannelMeta {
                channel_no: 2,
                name: format!("{label} {code} 通道 2"),
                online: true,
            },
        ])
    }

    async fn start_live(&self, device_code: &str, channel_no: u32) -> Result<String, String> {
        let code = device_code.trim();
        if code.is_empty() || channel_no == 0 {
            return Err("invalid device_code or channel_no".into());
        }
        Ok(format!(
            "rtsp://127.0.0.1:554/vendor/{}/{code}/ch{channel_no}/main",
            self.vendor()
        ))
    }

    async fn start_playback(
        &self,
        device_code: &str,
        channel_no: u32,
        start_time: &str,
        end_time: &str,
    ) -> Result<String, String> {
        let code = device_code.trim();
        if code.is_empty()
            || channel_no == 0
            || start_time.trim().is_empty()
            || end_time.trim().is_empty()
        {
            return Err("invalid playback parameters".into());
        }
        Ok(format!(
            "rtsp://127.0.0.1:554/vendor/{}/{code}/ch{channel_no}/playback?start={}&end={}",
            self.vendor(),
            start_time.trim(),
            end_time.trim()
        ))
    }

    async fn ptz_control(
        &self,
        device_code: &str,
        channel_no: u32,
        cmd: &str,
    ) -> Result<(), String> {
        if device_code.trim().is_empty() || channel_no == 0 {
            return Err("invalid device_code or channel_no".into());
        }
        if !valid_ptz_cmd(cmd) {
            return Err(format!("unsupported ptz command: {cmd}"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn mock_dahua_and_plugin_probe_roundtrip() {
        let probe = probe_native_library("dahua_sdk", "/nonexistent/libdhnetsdk.so");
        assert!(!probe.loaded);
        assert_eq!(probe.mode, "mock_driver");

        let drv = MockVendorDriver::dahua();
        assert_eq!(drv.vendor(), "dahua_sdk");
        assert!(drv.login("DH-NVR-01", "pw").await.is_ok());
        assert!(!drv.catalog("DH-NVR-01").await.unwrap().is_empty());
        assert!(
            drv.start_live("DH-NVR-01", 1)
                .await
                .unwrap()
                .starts_with("rtsp://")
        );
        assert!(
            drv.start_playback("DH-NVR-01", 1, "2026-12-25T00:00:00", "2026-12-25T01:00:00")
                .await
                .unwrap()
                .contains("playback")
        );
        drv.ptz_control("DH-NVR-01", 1, "left").await.unwrap();
    }
}
