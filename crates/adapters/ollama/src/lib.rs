//! Adapter de Ollama (P22.A1, ADR-0026): Ollama local (API HTTP en localhost:11434) vía el puente `symphony ollama-chat`.
//!
//! **Esqueleto de la Fase 0.** `detect` responde «no instalado» para que el proveedor no se
//! use hasta que P22.A1 lo implemente. Patrón a seguir: `crates/adapters/opencode`.

use std::path::Path;

use serde_json::Value;
use symphony_adapter_common::{
    AdapterError, AgentEvent, AuthStatus, Detection, ModelInfo, ProcessSpec, ProviderAdapter,
    ProviderError, ResumeRequest, SpawnRequest,
};

const PENDING: &str = "adapter de Ollama pendiente (P22.A1)";

#[derive(Debug, Default, Clone)]
pub struct OllamaAdapter;

impl ProviderAdapter for OllamaAdapter {
    fn provider_id(&self) -> &'static str {
        "ollama"
    }
    fn display_name(&self) -> &'static str {
        "Ollama"
    }
    fn cli_name(&self) -> &'static str {
        "ollama"
    }
    fn detect(&self) -> Result<Detection, AdapterError> {
        Err(AdapterError::NotInstalled(self.cli_name().into()))
    }
    fn auth_status(&self) -> AuthStatus {
        AuthStatus::Unknown
    }
    fn list_models(&self) -> Vec<ModelInfo> {
        Vec::new()
    }
    fn supports_hooks(&self) -> bool {
        false
    }
    fn hooks_can_hold(&self) -> Option<bool> {
        None
    }
    fn spawn_spec(&self, _req: &SpawnRequest) -> Result<ProcessSpec, AdapterError> {
        Err(AdapterError::Invalid(PENDING.into()))
    }
    fn resume_spec(&self, _req: &ResumeRequest) -> Result<ProcessSpec, AdapterError> {
        Err(AdapterError::Invalid(PENDING.into()))
    }
    fn attach_spec(&self, _: &str, _: &str, _: &Path) -> Result<ProcessSpec, AdapterError> {
        Err(AdapterError::Invalid(PENDING.into()))
    }
    fn encode_prompt(&self, prompt: &str) -> Vec<u8> {
        prompt.as_bytes().to_vec()
    }
    fn close_stdin_after_prompt(&self) -> bool {
        true
    }
    fn encode_user_message(&self, _text: &str) -> Option<Vec<u8>> {
        None
    }
    fn parse_stream_line(&self, _line: &str) -> Vec<AgentEvent> {
        Vec::new()
    }
    fn parse_hook(&self, _payload: &Value) -> Vec<AgentEvent> {
        Vec::new()
    }
    fn parse_error(&self, _text: &str) -> Option<ProviderError> {
        None
    }
}
