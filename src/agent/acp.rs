use std::fmt;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    AgentEndpoint, AgentLaunch,
    protocol::{AgentCapabilities, AgentCommand, AgentDriver, AgentEvent},
};

pub(crate) const ACP_UNSUPPORTED_MESSAGE: &str = "ACP driver is planned for a follow-up phase";

/// Error returned when an ACP session is requested before ACP support is implemented.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum AcpError {
    Unsupported(&'static str),
}

impl fmt::Display for AcpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for AcpError {}

/// JSON-RPC 2.0 request envelope for the Agent Client Protocol.
#[allow(dead_code)]
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct JsonRpcRequest {
    pub jsonrpc: String,
    pub id: Value,
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

/// JSON-RPC 2.0 notification envelope for the Agent Client Protocol.
#[allow(dead_code)]
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct JsonRpcNotification {
    pub jsonrpc: String,
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

/// JSON-RPC 2.0 error payload.
#[allow(dead_code)]
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct JsonRpcError {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

/// JSON-RPC 2.0 response envelope.
#[allow(dead_code)]
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct JsonRpcResponse {
    pub jsonrpc: String,
    pub id: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
}

/// ACP `initialize` handshake parameters.
#[allow(dead_code)]
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AcpInitializeParams {
    pub protocol_version: u32,
    #[serde(default)]
    pub client_capabilities: AcpClientCapabilities,
}

/// Client capability flags advertised during ACP initialization.
#[allow(dead_code)]
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AcpClientCapabilities {
    pub fs_read_text_file: bool,
    pub fs_write_text_file: bool,
    pub terminal: bool,
}

/// ACP `initialize` handshake result.
#[allow(dead_code)]
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AcpInitializeResult {
    pub protocol_version: u32,
    #[serde(default)]
    pub agent_capabilities: AcpCapabilities,
}

/// Agent capability flags reported by an ACP server.
#[allow(dead_code)]
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AcpCapabilities {
    pub load_session: bool,
    pub prompt_capabilities: AcpPromptCapabilities,
}

/// Prompt content modalities accepted by an ACP agent.
#[allow(dead_code)]
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AcpPromptCapabilities {
    pub image: bool,
    pub audio: bool,
    pub embedded_context: bool,
}

/// Skeleton ACP driver implementing `AgentDriver`.
#[allow(dead_code)]
pub(crate) struct AcpDriver {
    events: async_channel::Receiver<AgentEvent>,
}

impl AcpDriver {
    pub(crate) fn capabilities_spec() -> AgentCapabilities {
        AgentCapabilities {
            supports_steering: false,
            supports_follow_up: false,
            supports_model_selection: false,
            supports_thinking_level: false,
            supports_session_switching: true,
            supports_extension_ui: false,
            supports_compaction: false,
            supports_bash: false,
            supports_fork: false,
        }
    }

    pub(crate) fn unsupported_error() -> AcpError {
        AcpError::Unsupported(ACP_UNSUPPORTED_MESSAGE)
    }

    pub(crate) fn start(_endpoint: AgentEndpoint, _launch: AgentLaunch) -> Result<Self> {
        Err(anyhow::Error::new(Self::unsupported_error()))
    }
}

impl AgentDriver for AcpDriver {
    fn capabilities(&self) -> AgentCapabilities {
        Self::capabilities_spec()
    }

    fn send(&self, _command: AgentCommand) -> Result<()> {
        Err(anyhow::Error::new(Self::unsupported_error()))
    }

    fn events(&self) -> async_channel::Receiver<AgentEvent> {
        self.events.clone()
    }
}
