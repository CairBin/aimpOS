use aimp_proto::ModelTier;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ModelError {
    #[error("http error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("provider returned error ({status}): {body}")]
    ApiError { status: u16, body: String },
    #[error("malformed provider response: {0}")]
    ParseError(String),
    #[error("no endpoint registered for tier {0:?}")]
    TierUnavailable(ModelTier),
    #[error("rate limit exceeded for tier {0:?}")]
    RateLimited(ModelTier),
    #[error("mock injected failure: {0}")]
    InjectedFailure(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("worker terminated by supervisor: {0}")]
    Terminated(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

impl ChatMessage {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: "system".into(),
            content: content.into(),
        }
    }
    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: "user".into(),
            content: content.into(),
        }
    }
    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: "assistant".into(),
            content: content.into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmRequest {
    pub model: String,
    pub tier: ModelTier,
    pub messages: Vec<ChatMessage>,
    pub temperature: Option<f32>,
    pub max_tokens: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmResponse {
    pub provider: String,
    pub model: String,
    pub tier: ModelTier,
    pub content: String,
    #[serde(default)]
    pub finish_reason: Option<String>,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub latency_ms: u64,
}

impl LlmResponse {
    /// Returns true when the provider cut off generation due to the output token limit.
    pub fn is_truncated(&self) -> bool {
        self.finish_reason.as_deref().is_some_and(|r| {
            r.eq_ignore_ascii_case("length") || r.eq_ignore_ascii_case("max_tokens")
        })
    }
}

#[async_trait]
pub trait LlmProvider: Send + Sync {
    fn name(&self) -> &str;
    async fn complete(&self, req: &LlmRequest) -> Result<LlmResponse, ModelError>;
}

/// OpenAI-compatible client (supports OpenAI, DeepSeek, OpenRouter, Ollama, vLLM, etc.).
pub struct OpenAiCompatProvider {
    pub provider_name: String,
    pub base_url: String,
    pub api_key: String,
    client: reqwest::Client,
}

impl OpenAiCompatProvider {
    pub fn new(
        provider_name: impl Into<String>,
        base_url: impl Into<String>,
        api_key: impl Into<String>,
    ) -> Self {
        Self {
            provider_name: provider_name.into(),
            base_url: base_url.into().trim_end_matches('/').to_string(),
            api_key: api_key.into(),
            client: reqwest::Client::new(),
        }
    }
}

#[async_trait]
impl LlmProvider for OpenAiCompatProvider {
    fn name(&self) -> &str {
        &self.provider_name
    }

    async fn complete(&self, req: &LlmRequest) -> Result<LlmResponse, ModelError> {
        let start = Instant::now();
        let url = format!("{}/chat/completions", self.base_url);
        let lower_model = req.model.to_ascii_lowercase();
        let is_reasoning = lower_model.contains("reasoner")
            || lower_model.contains("r1")
            || lower_model.starts_with("o1")
            || lower_model.starts_with("o3");
        let requested_max = req.max_tokens.unwrap_or(if is_reasoning { 32_768 } else { 8_192 });
        let effective_max = if is_reasoning {
            requested_max.max(16_384)
        } else {
            requested_max
        };
        let mut payload = json!({
            "model": req.model,
            "messages": req.messages,
            "max_tokens": effective_max,
        });
        if !is_reasoning {
            payload["temperature"] = json!(req.temperature.unwrap_or(0.2));
        }
        let resp = self
            .client
            .post(&url)
            .bearer_auth(&self.api_key)
            .json(&payload)
            .send()
            .await?;

        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(ModelError::ApiError {
                status: status.as_u16(),
                body: text,
            });
        }
        let body: serde_json::Value =
            serde_json::from_str(&text).map_err(|e| ModelError::ParseError(e.to_string()))?;
        let content = body["choices"][0]["message"]["content"]
            .as_str()
            .ok_or_else(|| ModelError::ParseError("missing choices[0].message.content".into()))?
            .to_string();

        let finish_reason = body["choices"][0]["finish_reason"]
            .as_str()
            .map(ToString::to_string);

        Ok(LlmResponse {
            provider: self.provider_name.clone(),
            model: req.model.clone(),
            tier: req.tier,
            content,
            finish_reason,
            prompt_tokens: body["usage"]["prompt_tokens"].as_u64().unwrap_or(0),
            completion_tokens: body["usage"]["completion_tokens"].as_u64().unwrap_or(0),
            latency_ms: start.elapsed().as_millis() as u64,
        })
    }
}

/// Anthropic Messages API client.
pub struct AnthropicProvider {
    pub base_url: String,
    pub api_key: String,
    client: reqwest::Client,
}

impl AnthropicProvider {
    pub fn new(api_key: impl Into<String>) -> Self {
        Self::with_base_url("https://api.anthropic.com", api_key)
    }

    pub fn with_base_url(base_url: impl Into<String>, api_key: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            api_key: api_key.into(),
            client: reqwest::Client::new(),
        }
    }
}

#[async_trait]
impl LlmProvider for AnthropicProvider {
    fn name(&self) -> &str {
        "anthropic"
    }

    async fn complete(&self, req: &LlmRequest) -> Result<LlmResponse, ModelError> {
        let start = Instant::now();
        let system: String = req
            .messages
            .iter()
            .filter(|m| m.role == "system")
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let messages: Vec<_> = req
            .messages
            .iter()
            .filter(|m| m.role != "system")
            .map(|m| json!({"role": m.role, "content": m.content}))
            .collect();

        let payload = json!({
            "model": req.model,
            "max_tokens": req.max_tokens.unwrap_or(2048),
            "system": system,
            "messages": messages,
        });
        let resp = self
            .client
            .post(format!("{}/v1/messages", self.base_url))
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", "2023-06-01")
            .json(&payload)
            .send()
            .await?;

        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(ModelError::ApiError {
                status: status.as_u16(),
                body: text,
            });
        }
        let body: serde_json::Value =
            serde_json::from_str(&text).map_err(|e| ModelError::ParseError(e.to_string()))?;
        let content = body["content"][0]["text"]
            .as_str()
            .ok_or_else(|| ModelError::ParseError("missing content[0].text".into()))?
            .to_string();

        let finish_reason = body["stop_reason"].as_str().map(ToString::to_string);

        Ok(LlmResponse {
            provider: "anthropic".into(),
            model: req.model.clone(),
            tier: req.tier,
            content,
            finish_reason,
            prompt_tokens: body["usage"]["input_tokens"].as_u64().unwrap_or(0),
            completion_tokens: body["usage"]["output_tokens"].as_u64().unwrap_or(0),
            latency_ms: start.elapsed().as_millis() as u64,
        })
    }
}

/// Google Gemini `generateContent` API client.
pub struct GeminiProvider {
    pub base_url: String,
    pub api_key: String,
    client: reqwest::Client,
}

impl GeminiProvider {
    pub fn new(api_key: impl Into<String>) -> Self {
        Self::with_base_url(
            "https://generativelanguage.googleapis.com/v1beta",
            api_key,
        )
    }

    pub fn with_base_url(base_url: impl Into<String>, api_key: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            api_key: api_key.into(),
            client: reqwest::Client::new(),
        }
    }
}

#[async_trait]
impl LlmProvider for GeminiProvider {
    fn name(&self) -> &str {
        "gemini"
    }

    async fn complete(&self, req: &LlmRequest) -> Result<LlmResponse, ModelError> {
        let start = Instant::now();
        let combined: String = req
            .messages
            .iter()
            .map(|m| format!("[{}]\n{}", m.role, m.content))
            .collect::<Vec<_>>()
            .join("\n\n");

        let url = format!(
            "{}/models/{}:generateContent?key={}",
            self.base_url, req.model, self.api_key
        );
        let payload = json!({
            "contents": [{ "parts": [{ "text": combined }] }]
        });
        let resp = self.client.post(&url).json(&payload).send().await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(ModelError::ApiError {
                status: status.as_u16(),
                body: text,
            });
        }
        let body: serde_json::Value =
            serde_json::from_str(&text).map_err(|e| ModelError::ParseError(e.to_string()))?;
        let content = body["candidates"][0]["content"]["parts"][0]["text"]
            .as_str()
            .ok_or_else(|| ModelError::ParseError("missing Gemini candidate text".into()))?
            .to_string();

        let finish_reason = body["candidates"][0]["finishReason"]
            .as_str()
            .map(ToString::to_string);

        Ok(LlmResponse {
            provider: "gemini".into(),
            model: req.model.clone(),
            tier: req.tier,
            content,
            finish_reason,
            prompt_tokens: body["usageMetadata"]["promptTokenCount"]
                .as_u64()
                .unwrap_or(0),
            completion_tokens: body["usageMetadata"]["candidatesTokenCount"]
                .as_u64()
                .unwrap_or(0),
            latency_ms: start.elapsed().as_millis() as u64,
        })
    }
}

type MockHandler = Box<dyn Fn(&LlmRequest) -> Result<String, String> + Send>;

/// Deterministic mock provider for offline demos and automated tests.
#[derive(Clone)]
pub struct MockLlmProvider {
    name: String,
    handler: Arc<Mutex<MockHandler>>,
    call_counts: Arc<Mutex<HashMap<ModelTier, usize>>>,
}

impl MockLlmProvider {
    pub fn new(
        name: impl Into<String>,
        handler: impl Fn(&LlmRequest) -> Result<String, String> + Send + 'static,
    ) -> Self {
        Self {
            name: name.into(),
            handler: Arc::new(Mutex::new(Box::new(handler))),
            call_counts: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn calls_for(&self, tier: ModelTier) -> usize {
        *self.call_counts.lock().unwrap().get(&tier).unwrap_or(&0)
    }
}

#[async_trait]
impl LlmProvider for MockLlmProvider {
    fn name(&self) -> &str {
        &self.name
    }

    async fn complete(&self, req: &LlmRequest) -> Result<LlmResponse, ModelError> {
        *self.call_counts.lock().unwrap().entry(req.tier).or_insert(0) += 1;
        let raw_out = (self.handler.lock().unwrap())(req).map_err(ModelError::InjectedFailure)?;
        let (out, finish_reason) = if let Some(stripped) = raw_out.strip_suffix("<<AIMP_TRUNCATED>>")
        {
            (stripped.to_string(), Some("length".to_string()))
        } else {
            (raw_out, Some("stop".to_string()))
        };
        let prompt_tokens = req
            .messages
            .iter()
            .map(|m| (m.content.len() as u64 / 4).max(1))
            .sum();
        let completion_tokens = (out.len() as u64 / 4).max(1);
        Ok(LlmResponse {
            provider: self.name.clone(),
            model: req.model.clone(),
            tier: req.tier,
            content: out,
            finish_reason,
            prompt_tokens,
            completion_tokens,
            latency_ms: 8,
        })
    }
}
