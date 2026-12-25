//! GB/T 28181-2022 protocol extensions: version negotiation, Catalog 2022 fields,
//! precise PTZ (absolute/relative), snapshot upload, OSD, privacy mask, image flip,
//! and main/sub stream video encoding configuration XML builders/parsers.

use crate::xml_escape;
use roxmltree::{Document, Node};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum GbVersion {
    #[default]
    #[serde(rename = "2016")]
    V2016,
    #[serde(rename = "2022")]
    V2022,
}

impl GbVersion {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::V2016 => "2016",
            Self::V2022 => "2022",
        }
    }

    pub fn parse(raw: &str) -> Self {
        let s = raw.trim();
        let lower = s.to_ascii_lowercase();
        if s == "2022"
            || s == "3.0"
            || s == "3"
            || lower.contains("28181-2022")
            || lower.contains("gb2022")
            || lower.contains("ver=3.0")
        {
            Self::V2022
        } else {
            Self::V2016
        }
    }

    pub fn x_gb_ver_header(self) -> Option<&'static str> {
        matches!(self, Self::V2022).then_some("3.0")
    }
}

/// Dual-version negotiation: returns `V2022` only if both local policy and peer advertise 2022 / 3.0.
pub fn negotiate_gb_version(local: GbVersion, peer_hint: Option<&str>) -> GbVersion {
    if local == GbVersion::V2022
        && let Some(hint) = peer_hint
        && GbVersion::parse(hint) == GbVersion::V2022
    {
        GbVersion::V2022
    } else {
        GbVersion::V2016
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogExt2022 {
    pub ptz_type: i64,
    pub position_type: String,
    pub room_type: String,
    pub use_type: String,
    pub supply_light_type: String,
    pub direction_type: String,
    pub resolution: String,
    pub download_speed: String,
    pub svc_space_support_mod: String,
    pub svc_time_support_mod: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PtzPosition {
    pub pan: f64,
    pub tilt: f64,
    pub zoom: f64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapShotConfig {
    pub snap_num: u32,
    pub interval: u32,
    pub upload_url: String,
    pub session_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OsdItem {
    pub text: String,
    pub pos_x: i32,
    pub pos_y: i32,
    pub enabled: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OsdConfig {
    pub show_time: bool,
    pub time_pos_x: i32,
    pub time_pos_y: i32,
    pub items: Vec<OsdItem>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaskArea {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaskConfig {
    pub enabled: bool,
    pub areas: Vec<MaskArea>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamEncodeConfig {
    pub codec: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub gop: u32,
    pub bitrate_mode: String,
}

impl StreamEncodeConfig {
    pub fn validate(&self) -> bool {
        matches!(self.codec.as_str(), "H.264" | "H.265" | "SVAC")
            && (160..=7680).contains(&self.width)
            && (120..=4320).contains(&self.height)
            && (1..=120).contains(&self.fps)
            && (64..=32768).contains(&self.bitrate_kbps)
            && (1..=600).contains(&self.gop)
            && matches!(self.bitrate_mode.as_str(), "CBR" | "VBR")
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoEncodeProfile {
    pub main: StreamEncodeConfig,
    pub sub: StreamEncodeConfig,
}

impl VideoEncodeProfile {
    pub fn validate(&self) -> bool {
        self.main.validate() && self.sub.validate()
    }
}

fn xml_text<'a>(node: Node<'a, '_>, key: &str) -> Option<&'a str> {
    node.children()
        .find(|c| c.has_tag_name(key))?
        .text()
        .map(str::trim)
}

fn xml_child<'a, 'i>(node: Node<'a, 'i>, key: &str) -> Option<Node<'a, 'i>> {
    node.children().find(|c| c.has_tag_name(key))
}

pub fn build_ptz_position_query(device_code: &str, sn: u32) -> String {
    format!(
        "<?xml version=\"1.0\"?>\r\n<Query><CmdType>PTZPosition</CmdType><SN>{sn}</SN><DeviceID>{}</DeviceID></Query>\r\n",
        xml_escape(device_code)
    )
}

pub fn build_precise_ptz_xml(
    device_code: &str,
    sn: u32,
    mode: &str,
    pan: f64,
    tilt: f64,
    zoom: f64,
    speed: u8,
) -> Option<String> {
    let mode_label = match mode.trim().to_ascii_lowercase().as_str() {
        "absolute" => "Absolute",
        "relative" => "Relative",
        _ => return None,
    };
    if !pan.is_finite()
        || !tilt.is_finite()
        || !zoom.is_finite()
        || !(-360.0..=360.0).contains(&pan)
        || !(-180.0..=180.0).contains(&tilt)
        || !(0.0..=100.0).contains(&zoom)
    {
        return None;
    }
    Some(format!(
        "<?xml version=\"1.0\"?>\r\n<Control><CmdType>DeviceControl</CmdType><SN>{sn}</SN><DeviceID>{}</DeviceID><PTZPreciseCtrl><Mode>{mode_label}</Mode><Pan>{pan:.2}</Pan><Tilt>{tilt:.2}</Tilt><Zoom>{zoom:.2}</Zoom><Speed>{speed}</Speed></PTZPreciseCtrl></Control>\r\n",
        xml_escape(device_code)
    ))
}

pub fn parse_ptz_position_xml(body: &str) -> Option<PtzPosition> {
    let doc = Document::parse(body).ok()?;
    let root = doc.root_element();
    if xml_text(root, "CmdType")? != "PTZPosition" {
        return None;
    }
    let container = xml_child(root, "PTZPosition").unwrap_or(root);
    let pan: f64 = xml_text(container, "Pan")?.parse().ok()?;
    let tilt: f64 = xml_text(container, "Tilt")?.parse().ok()?;
    let zoom: f64 = xml_text(container, "Zoom")?.parse().ok()?;
    if !pan.is_finite() || !tilt.is_finite() || !zoom.is_finite() {
        return None;
    }
    Some(PtzPosition { pan, tilt, zoom })
}

pub fn build_snapshot_xml(device_code: &str, sn: u32, cfg: &SnapShotConfig) -> Option<String> {
    if !(1..=10).contains(&cfg.snap_num) || !(1..=60).contains(&cfg.interval) {
        return None;
    }
    let url = cfg.upload_url.trim();
    if !url.is_empty() && !(url.starts_with("https://") || url.starts_with("http://")) {
        return None;
    }
    if cfg.session_id.chars().count() > 64 {
        return None;
    }
    Some(format!(
        "<?xml version=\"1.0\"?>\r\n<Control><CmdType>DeviceConfig</CmdType><SN>{sn}</SN><DeviceID>{}</DeviceID><SnapShotConfig><SnapNum>{}</SnapNum><Interval>{}</Interval><UploadURL>{}</UploadURL><SessionID>{}</SessionID></SnapShotConfig></Control>\r\n",
        xml_escape(device_code),
        cfg.snap_num,
        cfg.interval,
        xml_escape(url),
        xml_escape(cfg.session_id.trim())
    ))
}

pub fn build_osd_config_xml(device_code: &str, sn: u32, cfg: &OsdConfig) -> Option<String> {
    if cfg.items.len() > 4
        || !(0..=10000).contains(&cfg.time_pos_x)
        || !(0..=10000).contains(&cfg.time_pos_y)
    {
        return None;
    }
    let mut items_xml = String::new();
    for item in &cfg.items {
        if item.text.chars().count() > 64
            || !(0..=10000).contains(&item.pos_x)
            || !(0..=10000).contains(&item.pos_y)
        {
            return None;
        }
        items_xml.push_str(&format!(
            "<Item><Text>{}</Text><PosX>{}</PosX><PosY>{}</PosY><Enabled>{}</Enabled></Item>",
            xml_escape(&item.text),
            item.pos_x,
            item.pos_y,
            u8::from(item.enabled)
        ));
    }
    Some(format!(
        "<?xml version=\"1.0\"?>\r\n<Control><CmdType>DeviceConfig</CmdType><SN>{sn}</SN><DeviceID>{}</DeviceID><OSDConfig><ShowTime>{}</ShowTime><TimePosX>{}</TimePosX><TimePosY>{}</TimePosY><Items>{items_xml}</Items></OSDConfig></Control>\r\n",
        xml_escape(device_code),
        u8::from(cfg.show_time),
        cfg.time_pos_x,
        cfg.time_pos_y
    ))
}

pub fn parse_osd_config_xml(body: &str) -> Option<OsdConfig> {
    let doc = Document::parse(body).ok()?;
    let root = doc.root_element();
    let node = xml_child(root, "OSDConfig")?;
    let show_time = matches!(xml_text(node, "ShowTime"), Some("1" | "true" | "ON"));
    let time_pos_x = xml_text(node, "TimePosX").and_then(|v| v.parse().ok()).unwrap_or(0);
    let time_pos_y = xml_text(node, "TimePosY").and_then(|v| v.parse().ok()).unwrap_or(0);
    let mut items = Vec::new();
    if let Some(list) = xml_child(node, "Items") {
        for it in list.children().filter(|c| c.has_tag_name("Item")) {
            items.push(OsdItem {
                text: xml_text(it, "Text").unwrap_or_default().to_owned(),
                pos_x: xml_text(it, "PosX").and_then(|v| v.parse().ok()).unwrap_or(0),
                pos_y: xml_text(it, "PosY").and_then(|v| v.parse().ok()).unwrap_or(0),
                enabled: matches!(xml_text(it, "Enabled"), Some("1" | "true" | "ON")),
            });
        }
    }
    Some(OsdConfig {
        show_time,
        time_pos_x,
        time_pos_y,
        items,
    })
}

pub fn build_mask_config_xml(device_code: &str, sn: u32, cfg: &MaskConfig) -> Option<String> {
    if cfg.areas.len() > 4 {
        return None;
    }
    let mut areas_xml = String::new();
    for a in &cfg.areas {
        if a.width == 0 || a.height == 0 || a.x.saturating_add(a.width) > 10000 || a.y.saturating_add(a.height) > 10000 {
            return None;
        }
        areas_xml.push_str(&format!(
            "<Area><X>{}</X><Y>{}</Y><Width>{}</Width><Height>{}</Height></Area>",
            a.x, a.y, a.width, a.height
        ));
    }
    Some(format!(
        "<?xml version=\"1.0\"?>\r\n<Control><CmdType>DeviceConfig</CmdType><SN>{sn}</SN><DeviceID>{}</DeviceID><MaskConfig><Enabled>{}</Enabled><Areas>{areas_xml}</Areas></MaskConfig></Control>\r\n",
        xml_escape(device_code),
        u8::from(cfg.enabled)
    ))
}

pub fn parse_mask_config_xml(body: &str) -> Option<MaskConfig> {
    let doc = Document::parse(body).ok()?;
    let root = doc.root_element();
    let node = xml_child(root, "MaskConfig")?;
    let enabled = matches!(xml_text(node, "Enabled"), Some("1" | "true" | "ON"));
    let mut areas = Vec::new();
    if let Some(list) = xml_child(node, "Areas") {
        for a in list.children().filter(|c| c.has_tag_name("Area")) {
            let x = xml_text(a, "X")?.parse().ok()?;
            let y = xml_text(a, "Y")?.parse().ok()?;
            let width = xml_text(a, "Width")?.parse().ok()?;
            let height = xml_text(a, "Height")?.parse().ok()?;
            areas.push(MaskArea { x, y, width, height });
        }
    }
    Some(MaskConfig { enabled, areas })
}

pub fn build_image_flip_xml(device_code: &str, sn: u32, mode: &str) -> Option<String> {
    let norm = match mode.trim().to_ascii_lowercase().as_str() {
        "none" | "horizontal" | "vertical" | "both" => mode.trim().to_ascii_lowercase(),
        _ => return None,
    };
    Some(format!(
        "<?xml version=\"1.0\"?>\r\n<Control><CmdType>DeviceConfig</CmdType><SN>{sn}</SN><DeviceID>{}</DeviceID><ImageFlip><Mode>{norm}</Mode></ImageFlip></Control>\r\n",
        xml_escape(device_code)
    ))
}

pub fn parse_image_flip_xml(body: &str) -> Option<String> {
    let doc = Document::parse(body).ok()?;
    let root = doc.root_element();
    let node = xml_child(root, "ImageFlip")?;
    let mode = xml_text(node, "Mode")?.to_ascii_lowercase();
    matches!(mode.as_str(), "none" | "horizontal" | "vertical" | "both").then_some(mode)
}

pub fn build_config_download_xml(device_code: &str, sn: u32, config_type: &str) -> String {
    format!(
        "<?xml version=\"1.0\"?>\r\n<Query><CmdType>ConfigDownload</CmdType><SN>{sn}</SN><DeviceID>{}</DeviceID><ConfigType>{}</ConfigType></Query>\r\n",
        xml_escape(device_code),
        xml_escape(config_type)
    )
}

fn encode_stream_tag(tag: &str, s: &StreamEncodeConfig) -> String {
    format!(
        "<{tag}><Codec>{}</Codec><Width>{}</Width><Height>{}</Height><FPS>{}</FPS><BitrateKbps>{}</BitrateKbps><GOP>{}</GOP><BitrateMode>{}</BitrateMode></{tag}>",
        xml_escape(&s.codec),
        s.width,
        s.height,
        s.fps,
        s.bitrate_kbps,
        s.gop,
        xml_escape(&s.bitrate_mode)
    )
}

fn parse_stream_tag(node: Node<'_, '_>) -> Option<StreamEncodeConfig> {
    let cfg = StreamEncodeConfig {
        codec: xml_text(node, "Codec")?.to_owned(),
        width: xml_text(node, "Width")?.parse().ok()?,
        height: xml_text(node, "Height")?.parse().ok()?,
        fps: xml_text(node, "FPS")?.parse().ok()?,
        bitrate_kbps: xml_text(node, "BitrateKbps")?.parse().ok()?,
        gop: xml_text(node, "GOP")?.parse().ok()?,
        bitrate_mode: xml_text(node, "BitrateMode").unwrap_or("CBR").to_owned(),
    };
    cfg.validate().then_some(cfg)
}

pub fn build_video_encode_xml(
    device_code: &str,
    sn: u32,
    cfg: &VideoEncodeProfile,
) -> Option<String> {
    if !cfg.validate() {
        return None;
    }
    Some(format!(
        "<?xml version=\"1.0\"?>\r\n<Control><CmdType>DeviceConfig</CmdType><SN>{sn}</SN><DeviceID>{}</DeviceID><VideoParamOpt>{}{}</VideoParamOpt></Control>\r\n",
        xml_escape(device_code),
        encode_stream_tag("Main", &cfg.main),
        encode_stream_tag("Sub", &cfg.sub)
    ))
}

pub fn parse_video_encode_xml(body: &str) -> Option<VideoEncodeProfile> {
    let doc = Document::parse(body).ok()?;
    let root = doc.root_element();
    let node = xml_child(root, "VideoParamOpt")?;
    let main = parse_stream_tag(xml_child(node, "Main")?)?;
    let sub = parse_stream_tag(xml_child(node, "Sub")?)?;
    Some(VideoEncodeProfile { main, sub })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gb2022_negotiation_and_all_manscdp_builders_roundtrip() {
        assert_eq!(
            negotiate_gb_version(GbVersion::V2022, Some("GB/T 28181-2022 IPC")),
            GbVersion::V2022
        );
        assert_eq!(
            negotiate_gb_version(GbVersion::V2022, Some("3.0")),
            GbVersion::V2022
        );
        assert_eq!(
            negotiate_gb_version(GbVersion::V2016, Some("3.0")),
            GbVersion::V2016
        );
        assert_eq!(
            negotiate_gb_version(GbVersion::V2022, Some("IPC-2016")),
            GbVersion::V2016
        );

        let ptz_xml = build_precise_ptz_xml("34020000001320000101", 11, "absolute", 120.5, -15.0, 4.5, 128).unwrap();
        assert!(ptz_xml.contains("<PTZPreciseCtrl>"));
        assert!(ptz_xml.contains("<Mode>Absolute</Mode>"));
        assert!(build_precise_ptz_xml("34020000001320000101", 11, "invalid", 0.0, 0.0, 1.0, 1).is_none());

        let pos = parse_ptz_position_xml(
            "<Response><CmdType>PTZPosition</CmdType><SN>12</SN><DeviceID>34020000001320000101</DeviceID><Pan>120.5</Pan><Tilt>-15.0</Tilt><Zoom>4.5</Zoom></Response>",
        )
        .unwrap();
        assert_eq!(pos.pan, 120.5);
        assert_eq!(pos.tilt, -15.0);
        assert_eq!(pos.zoom, 4.5);

        let snap = SnapShotConfig {
            snap_num: 3,
            interval: 2,
            upload_url: "http://127.0.0.1:18080/snap".into(),
            session_id: "sess-1".into(),
        };
        assert!(
            build_snapshot_xml("34020000001320000101", 13, &snap)
                .unwrap()
                .contains("<SnapShotConfig>")
        );

        let osd = OsdConfig {
            show_time: true,
            time_pos_x: 10,
            time_pos_y: 20,
            items: vec![OsdItem {
                text: "大门<A&B>".into(),
                pos_x: 100,
                pos_y: 200,
                enabled: true,
            }],
        };
        let osd_xml = build_osd_config_xml("34020000001320000101", 14, &osd).unwrap();
        assert!(osd_xml.contains("&lt;A&amp;B&gt;"));
        let parsed_osd = parse_osd_config_xml(
            &osd_xml
                .replace("<Control>", "<Response>")
                .replace("</Control>", "</Response>"),
        )
        .unwrap();
        assert_eq!(parsed_osd, osd);

        let mask = MaskConfig {
            enabled: true,
            areas: vec![MaskArea {
                x: 10,
                y: 20,
                width: 100,
                height: 80,
            }],
        };
        let mask_xml = build_mask_config_xml("34020000001320000101", 15, &mask).unwrap();
        let parsed_mask = parse_mask_config_xml(
            &mask_xml
                .replace("<Control>", "<Response>")
                .replace("</Control>", "</Response>"),
        )
        .unwrap();
        assert_eq!(parsed_mask, mask);

        let flip_xml = build_image_flip_xml("34020000001320000101", 16, "both").unwrap();
        assert_eq!(
            parse_image_flip_xml(
                &flip_xml
                    .replace("<Control>", "<Response>")
                    .replace("</Control>", "</Response>")
            )
            .as_deref(),
            Some("both")
        );
        assert!(build_image_flip_xml("34020000001320000101", 16, "diag").is_none());

        let enc = VideoEncodeProfile {
            main: StreamEncodeConfig {
                codec: "H.265".into(),
                width: 1920,
                height: 1080,
                fps: 25,
                bitrate_kbps: 4096,
                gop: 25,
                bitrate_mode: "CBR".into(),
            },
            sub: StreamEncodeConfig {
                codec: "H.264".into(),
                width: 640,
                height: 360,
                fps: 15,
                bitrate_kbps: 512,
                gop: 15,
                bitrate_mode: "VBR".into(),
            },
        };
        let enc_xml = build_video_encode_xml("34020000001320000101", 17, &enc).unwrap();
        let parsed_enc = parse_video_encode_xml(
            &enc_xml
                .replace("<Control>", "<Response>")
                .replace("</Control>", "</Response>"),
        )
        .unwrap();
        assert_eq!(parsed_enc, enc);
    }
}
