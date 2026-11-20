use rmcp::model::CallToolResult;
use serde::Serialize;

#[derive(Serialize)]
pub struct PingResponse {
    pub ok: bool,
    pub server_version: String,
    pub server_time: String,
}

pub fn ping(server_version: &str) -> CallToolResult {
    let now = jiff::ZonedDateTime::now();
    let resp = PingResponse {
        ok: true,
        server_version: server_version.to_owned(),
        server_time: now.to_string(),
    };
    let value = serde_json::to_value(&resp).expect("PingResponse is always serializable");
    CallToolResult::structured(value)
}
