use rmcp::model::{CallToolResult, Content};
use serde::Serialize;

#[derive(Serialize)]
pub struct PingResponse {
    pub ok: bool,
    pub server_version: String,
    pub server_time: String,
}

pub fn ping(server_version: &str) -> CallToolResult {
    let now = jiff::Zoned::now();
    let resp = PingResponse {
        ok: true,
        server_version: server_version.to_owned(),
        server_time: now.to_string(),
    };
    let json = serde_json::to_string_pretty(&resp).expect("PingResponse is always serializable");
    CallToolResult::success(vec![Content::text(json)])
}
