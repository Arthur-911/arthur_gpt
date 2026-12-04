use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCall>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

impl ChatMessage {
    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: "user".to_string(),
            content: content.into(),
            tool_calls: None,
            name: None,
        }
    }

    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: "system".to_string(),
            content: content.into(),
            tool_calls: None,
            name: None,
        }
    }

    pub fn tool_response(tool_name: impl Into<String>, content: impl Into<String>) -> Self {
        let name = tool_name.into();
        Self {
            role: "tool".to_string(),
            content: content.into(),
            tool_calls: None,
            name: Some(name),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub function: ToolCallFunction,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCallFunction {
    pub name: String,
    pub arguments: serde_json::Value,
}

#[derive(Debug, Serialize)]
struct OllamaChatPayload<'a> {
    model: &'a str,
    messages: &'a [ChatMessage],
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<serde_json::Value>,
    stream: bool,
}

#[derive(Debug, Deserialize)]
struct OllamaChatResponse {
    message: ChatMessage,
}

#[derive(Debug, Serialize)]
struct OllamaEmbedPayload<'a> {
    model: &'a str,
    input: &'a [String],
}

#[derive(Debug, Deserialize)]
struct OllamaEmbedResponse {
    embeddings: Vec<Vec<f32>>,
}

#[derive(Clone)]
pub struct OllamaClient {
    client: reqwest::Client,
    base_url: String,
    model: String,
}

impl OllamaClient {
    pub fn new(base_url: &str, model: &str) -> Self {
        let trimmed = base_url.trim_end_matches('/');
        let lower = trimmed.to_lowercase();
        let is_loopback = lower.starts_with("http://127.0.0.1")
            || lower.starts_with("http://localhost")
            || lower.starts_with("http://[::1]");
        if lower.starts_with("http://") && !is_loopback {
            tracing::warn!(
                "Ollama URL '{}' uses unencrypted HTTP to a non-loopback host; prompts and file excerpts will be sent in plaintext.",
                trimmed
            );
        }

        let mut builder = reqwest::Client::builder().timeout(std::time::Duration::from_secs(120));
        if is_loopback {
            builder = builder.no_proxy();
        }

        Self {
            client: builder.build().unwrap_or_default(),
            base_url: trimmed.to_string(),
            model: model.to_string(),
        }
    }

    pub fn model_name(&self) -> &str {
        &self.model
    }

    pub async fn chat(
        &self,
        messages: &[ChatMessage],
        tool_schemas: Vec<serde_json::Value>,
    ) -> Result<ChatMessage> {
        let endpoint = format!("{}/api/chat", self.base_url);
        let payload = OllamaChatPayload {
            model: &self.model,
            messages,
            tools: tool_schemas,
            stream: false,
        };

        let response = self
            .client
            .post(&endpoint)
            .json(&payload)
            .send()
            .await
            .map_err(|e| {
                if e.is_timeout() {
                    anyhow::anyhow!(
                        "Ollama request timed out at {} while running '{}'. The model may still be loading or overloaded.",
                        self.base_url,
                        self.model
                    )
                } else if e.is_connect() {
                    anyhow::anyhow!(
                        "Cannot connect to Ollama at {} (engine not running or crashed). Start it with 'ollama serve'. Error: {}",
                        self.base_url,
                        e
                    )
                } else {
                    anyhow::anyhow!(
                        "Ollama communication error at {} ({}). Error: {}",
                        self.base_url,
                        self.model,
                        e
                    )
                }
            })?;

        let status = response.status();
        if !status.is_success() {
            let error_text = response.text().await.unwrap_or_default();
            let lower_err = error_text.to_lowercase();
            if status.as_u16() == 404 || lower_err.contains("not found") {
                bail!(
                    "Model '{}' was not found in Ollama (HTTP {}). Install it with 'ollama pull {}'. Details: {}",
                    self.model,
                    status,
                    self.model,
                    error_text.trim()
                );
            }
            bail!(
                "Ollama server error (HTTP {}) for model '{}': {}",
                status,
                self.model,
                error_text.trim()
            );
        }

        let parsed: OllamaChatResponse = response
            .json()
            .await
            .context("Failed to parse Ollama JSON response")?;

        Ok(parsed.message)
    }

    /// Generate dense embedding vectors using Ollama's `/api/embed` endpoint.
    pub async fn embed(&self, embed_model: &str, inputs: &[String]) -> Result<Vec<Vec<f32>>> {
        if inputs.is_empty() {
            return Ok(Vec::new());
        }

        let endpoint = format!("{}/api/embed", self.base_url);
        let payload = OllamaEmbedPayload {
            model: embed_model,
            input: inputs,
        };

        let response = self
            .client
            .post(&endpoint)
            .json(&payload)
            .send()
            .await
            .map_err(|e| {
                if e.is_timeout() {
                    anyhow::anyhow!(
                        "Ollama embeddings request timed out at {} for '{}'.",
                        self.base_url,
                        embed_model
                    )
                } else if e.is_connect() {
                    anyhow::anyhow!(
                        "Cannot connect to Ollama embeddings endpoint at {} (Ollama may not be running). Error: {}",
                        self.base_url,
                        e
                    )
                } else {
                    anyhow::anyhow!(
                        "Ollama embeddings error at {}. Error: {}",
                        self.base_url,
                        e
                    )
                }
            })?;

        let status = response.status();
        if !status.is_success() {
            let error_text = response.text().await.unwrap_or_default();
            let lower_err = error_text.to_lowercase();
            if status.as_u16() == 404 || lower_err.contains("not found") {
                bail!(
                    "Embedding model '{}' was not found in Ollama (HTTP {}). Install it with 'ollama pull {}'.",
                    embed_model,
                    status,
                    embed_model
                );
            }
            bail!(
                "Ollama embed error (HTTP {}) for '{}': {}",
                status,
                embed_model,
                error_text.trim()
            );
        }

        let parsed: OllamaEmbedResponse = response
            .json()
            .await
            .context("Failed to parse Ollama embed JSON response")?;

        Ok(parsed.embeddings)
    }
}
