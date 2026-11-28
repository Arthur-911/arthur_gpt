use anyhow::Result;
use async_trait::async_trait;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionLevel {
    Safe,
    Confirm,
}

#[async_trait]
pub trait Confirmer: Send + Sync {
    async fn confirm(&self, action: &str, details: &str) -> Result<bool>;
}

#[async_trait]
pub trait InputSource: Send + Sync {
    async fn read_input(&mut self) -> Result<Option<String>>;
}

#[async_trait]
pub trait OutputSink: Send + Sync {
    async fn write_output(&mut self, text: &str) -> Result<()>;
    async fn write_error(&mut self, text: &str) -> Result<()>;
}
