mod ping;

use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::model::*;
use rmcp::{ServerHandler, tool_handler, tool_router};

pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[derive(Clone)]
pub struct KbMcpHandler {
    server_version: String,
    #[allow(dead_code)] // accessed by #[tool_router] generated code
    tool_router: ToolRouter<Self>,
}

#[tool_router]
impl KbMcpHandler {
    pub fn new(server_version: String) -> Self {
        Self {
            server_version,
            tool_router: Self::tool_router(),
        }
    }

    #[rmcp::tool(
        name = "kb.ping",
        description = "Health-check: returns server version and current time"
    )]
    fn kb_ping(&self) -> Result<CallToolResult, ErrorData> {
        Ok(ping::ping(&self.server_version))
    }
}

#[tool_handler]
impl ServerHandler for KbMcpHandler {
    fn get_info(&self) -> ServerInfo {
        ServerInfo::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("kb-mcp", &self.server_version))
            .with_protocol_version(ProtocolVersion::V_2025_03_26)
            .with_instructions(
                "Knowledge-base MCP server. Use kb.ping to verify connectivity.".to_owned(),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_is_non_empty() {
        assert!(!version().is_empty());
    }

    #[test]
    fn handler_has_correct_server_info() {
        let handler = KbMcpHandler::new("0.0.1-test".into());
        let info = handler.get_info();
        assert_eq!(info.server_info.name, "kb-mcp");
    }
}
