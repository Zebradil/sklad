mod ping;

use kbmcp_auth::{Scope, TokenIdentity};
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::tool::ToolCallContext;
use rmcp::model::*;
use rmcp::service::RequestContext;
use rmcp::{RoleServer, ServerHandler, tool_handler, tool_router};

pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

fn required_scope(_tool_name: &str) -> Scope {
    Scope::KbRead
}

fn extract_identity(context: &RequestContext<RoleServer>) -> Option<TokenIdentity> {
    let parts = context.extensions.get::<http::request::Parts>()?;
    parts.extensions.get::<TokenIdentity>().cloned()
}

#[derive(Clone)]
pub struct KbMcpHandler {
    server_version: String,
    #[allow(dead_code)]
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

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let tool_name = request.name.to_string();
        let scope = required_scope(&tool_name);
        let identity = extract_identity(&context);

        let (token_id, token_name, scopes_granted) = match &identity {
            Some(id) => (
                id.token_id.as_str(),
                id.token_name.as_str(),
                id.scopes.to_space_separated(),
            ),
            None => ("anonymous", "anonymous", String::new()),
        };

        match &identity {
            Some(id) => {
                if !id.scopes.contains(scope) {
                    tracing::warn!(
                        %token_id,
                        tool = %tool_name,
                        required_scope = %scope,
                        scopes_granted = %scopes_granted,
                        "insufficient scope",
                    );
                    tracing::info!(
                        %token_id,
                        %token_name,
                        %scopes_granted,
                        tool = %tool_name,
                        duration_ms = 0_u64,
                        outcome = "forbidden",
                        error_code = Some(-32001),
                        "tool call",
                    );
                    return Err(ErrorData::new(
                        ErrorCode(-32001),
                        format!("forbidden: tool {tool_name} requires scope {scope}"),
                        None::<serde_json::Value>,
                    ));
                }
            }
            None => {
                tracing::warn!(tool = %tool_name, "no identity present — rejecting call");
                tracing::info!(
                    %token_id,
                    %token_name,
                    %scopes_granted,
                    tool = %tool_name,
                    duration_ms = 0_u64,
                    outcome = "unauthorized",
                    error_code = Some(-32000),
                    "tool call",
                );
                return Err(ErrorData::new(
                    ErrorCode(-32000),
                    "unauthorized: no authentication token provided".to_owned(),
                    None::<serde_json::Value>,
                ));
            }
        }

        let start = std::time::Instant::now();
        let tcc = ToolCallContext::new(self, request, context);
        let result = self.tool_router.call(tcc).await;
        let duration_ms = start.elapsed().as_millis() as u64;

        let (outcome, error_code) = match &result {
            Ok(r) if r.is_error.unwrap_or(false) => ("tool_error", None),
            Ok(_) => ("success", None),
            Err(e) => ("error", Some(e.code.0)),
        };

        tracing::info!(
            %token_id,
            %token_name,
            %scopes_granted,
            tool = %tool_name,
            duration_ms,
            outcome,
            error_code,
            "tool call",
        );

        result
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
