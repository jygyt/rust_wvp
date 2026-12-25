//! State Grid (SGCC) B-interface SIP/XML resource & control extension codecs.

use roxmltree::Document;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SgccResource {
    pub res_code: String,
    pub parent_code: String,
    pub res_name: String,
    pub res_type: String,
    pub status: String,
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

pub fn build_resource_push_xml(items: &[SgccResource]) -> String {
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<SIP_XML EventType=\"Push_Resource\">\n<SubList Num=\"",
    );
    out.push_str(&items.len().to_string());
    out.push_str("\">\n");
    for it in items {
        out.push_str("<Item Code=\"");
        out.push_str(&xml_escape(&it.res_code));
        out.push_str("\" ParentCode=\"");
        out.push_str(&xml_escape(&it.parent_code));
        out.push_str("\" Name=\"");
        out.push_str(&xml_escape(&it.res_name));
        out.push_str("\" Type=\"");
        out.push_str(&xml_escape(&it.res_type));
        out.push_str("\" Status=\"");
        out.push_str(&xml_escape(&it.status));
        out.push_str("\" />\n");
    }
    out.push_str("</SubList>\n</SIP_XML>");
    out
}

pub fn parse_resource_push_xml(xml: &str) -> Result<Vec<SgccResource>, String> {
    let doc = Document::parse(xml).map_err(|e| format!("invalid SGCC XML: {e}"))?;
    let mut items = Vec::new();
    for node in doc.descendants().filter(|n| n.has_tag_name("Item")) {
        let code = node.attribute("Code").unwrap_or("").trim().to_owned();
        if code.is_empty() {
            continue;
        }
        items.push(SgccResource {
            res_code: code,
            parent_code: node.attribute("ParentCode").unwrap_or("").trim().to_owned(),
            res_name: node.attribute("Name").unwrap_or("").trim().to_owned(),
            res_type: node.attribute("Type").unwrap_or("IPC").trim().to_owned(),
            status: node.attribute("Status").unwrap_or("ON").trim().to_owned(),
        });
    }
    if items.is_empty() {
        return Err("no resource <Item> entries found".into());
    }
    Ok(items)
}

pub fn build_resource_ack_xml(count: usize, ok: bool) -> String {
    let code = if ok { 200 } else { 400 };
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<SIP_XML EventType=\"Response_Resource\">\n<code>{code}</code>\n<count>{count}</count>\n</SIP_XML>"
    )
}

pub fn build_ptz_xml(res_code: &str, cmd: &str, speed: u8) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<SIP_XML EventType=\"Control_Camera\">\n<Item Code=\"{}\" Command=\"{}\" Speed=\"{}\" />\n</SIP_XML>",
        xml_escape(res_code),
        xml_escape(cmd),
        speed.clamp(1, 10)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sgcc_b_resource_and_ptz_xml_roundtrip() {
        let items = vec![SgccResource {
            res_code: "10010000001310000001".into(),
            parent_code: "10010000002000000001".into(),
            res_name: "1号变电站主变".into(),
            res_type: "IPC".into(),
            status: "ON".into(),
        }];
        let xml = build_resource_push_xml(&items);
        let parsed = parse_resource_push_xml(&xml).unwrap();
        assert_eq!(parsed, items);
        assert!(build_resource_ack_xml(1, true).contains("<code>200</code>"));
        assert!(build_ptz_xml("10010000001310000001", "LEFT", 5).contains("LEFT"));
    }
}
