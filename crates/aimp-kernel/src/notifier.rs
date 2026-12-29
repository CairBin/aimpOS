use aimp_model::{mask_secret, NotificationProviderKind, NotificationSection};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationEventKind {
    GraphCompleted,
    GraphFailed,
    NodeOffline,
    ApprovalRequired,
    LowBalance,
    Test,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotificationPayload {
    pub event: NotificationEventKind,
    pub title: String,
    pub body: String,
    #[serde(default)]
    pub link: Option<String>,
    pub timestamp: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotificationDeliveryResult {
    pub ok: bool,
    pub provider: NotificationProviderKind,
    pub status_code: Option<u16>,
    pub latency_ms: u64,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MaskedNotificationConfigView {
    pub enabled: bool,
    pub provider: NotificationProviderKind,
    pub webhook_configured: bool,
    pub webhook_masked: Option<String>,
    pub notify_on_complete: bool,
    pub notify_on_failure: bool,
    pub notify_on_approval: bool,
    pub notify_on_low_balance: bool,
    pub notify_on_node_offline: bool,
}

impl MaskedNotificationConfigView {
    pub fn from_section(cfg: &NotificationSection) -> Self {
        let resolved = cfg.resolve_webhook_url();
        Self {
            enabled: cfg.enabled,
            provider: cfg.provider,
            webhook_configured: resolved.is_some(),
            webhook_masked: resolved.as_deref().map(mask_webhook_url),
            notify_on_complete: cfg.notify_on_complete,
            notify_on_failure: cfg.notify_on_failure,
            notify_on_approval: cfg.notify_on_approval,
            notify_on_low_balance: cfg.notify_on_low_balance,
            notify_on_node_offline: cfg.notify_on_node_offline,
        }
    }
}

/// Masks query/token path components of a webhook URL while keeping the scheme & host readable.
pub fn mask_webhook_url(url: &str) -> String {
    let trimmed = url.trim();
    if let Some(scheme_pos) = trimmed.find("://") {
        let rest = &trimmed[scheme_pos + 3..];
        if let Some(slash_pos) = rest.find('/') {
            let host = &trimmed[..scheme_pos + 3 + slash_pos];
            let tail = &rest[slash_pos..];
            return format!("{host}/{}", mask_secret(tail));
        }
    }
    mask_secret(trimmed)
}

/// Formats an AIMP notification payload for Feishu, DingTalk, WeCom, Discord, Telegram, or Generic JSON.
pub fn build_provider_webhook_body(
    provider: NotificationProviderKind,
    payload: &NotificationPayload,
) -> Value {
    let text_msg = match &payload.link {
        Some(link) if !link.trim().is_empty() => {
            format!("[AIMP OS] {}\n{}\nConsole: {}", payload.title, payload.body, link)
        }
        _ => format!("[AIMP OS] {}\n{}", payload.title, payload.body),
    };

    match provider {
        NotificationProviderKind::Feishu => json!({
            "msg_type": "text",
            "content": { "text": text_msg }
        }),
        NotificationProviderKind::Dingtalk => json!({
            "msgtype": "text",
            "text": { "content": text_msg }
        }),
        NotificationProviderKind::Wecom => json!({
            "msgtype": "markdown",
            "markdown": { "content": format!("**{}**\n> {}\n{}", payload.title, payload.body, payload.link.as_deref().unwrap_or("")) }
        }),
        NotificationProviderKind::Discord => json!({
            "content": text_msg
        }),
        NotificationProviderKind::Telegram => json!({
            "text": text_msg
        }),
        NotificationProviderKind::Generic => json!({
            "service": "aimp-os",
            "event": payload.event,
            "title": payload.title,
            "body": payload.body,
            "link": payload.link,
            "timestamp": payload.timestamp
        }),
    }
}

/// Dispatches an outbound Webhook notification with an 8-second timeout.
pub async fn send_webhook_notification(
    cfg: &NotificationSection,
    payload: &NotificationPayload,
) -> NotificationDeliveryResult {
    let Some(url) = cfg.resolve_webhook_url() else {
        return NotificationDeliveryResult {
            ok: false,
            provider: cfg.provider,
            status_code: None,
            latency_ms: 0,
            detail: "webhook_url is not configured".to_string(),
        };
    };

    let body = build_provider_webhook_body(cfg.provider, payload);
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(8))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());

    let started = Instant::now();
    match client.post(&url).json(&body).send().await {
        Ok(resp) => {
            let status = resp.status();
            let latency_ms = started.elapsed().as_millis() as u64;
            let resp_text = resp.text().await.unwrap_or_default();
            NotificationDeliveryResult {
                ok: status.is_success(),
                provider: cfg.provider,
                status_code: Some(status.as_u16()),
                latency_ms,
                detail: if status.is_success() {
                    format!("HTTP {} delivered ({latency_ms}ms)", status.as_u16())
                } else {
                    format!(
                        "HTTP {}: {}",
                        status.as_u16(),
                        resp_text.chars().take(160).collect::<String>()
                    )
                },
            }
        }
        Err(err) => NotificationDeliveryResult {
            ok: false,
            provider: cfg.provider,
            status_code: None,
            latency_ms: started.elapsed().as_millis() as u64,
            detail: format!("network error: {err}"),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_provider_payloads_and_masks_webhook_urls() {
        let payload = NotificationPayload {
            event: NotificationEventKind::GraphCompleted,
            title: "未白镇 v2 已交付".into(),
            body: "4/4 小组全部完成".into(),
            link: Some("http://127.0.0.1:7070/".into()),
            timestamp: Utc::now(),
        };

        let feishu = build_provider_webhook_body(NotificationProviderKind::Feishu, &payload);
        assert_eq!(feishu["msg_type"], "text");
        assert!(feishu["content"]["text"]
            .as_str()
            .unwrap()
            .contains("未白镇 v2"));

        let ding = build_provider_webhook_body(NotificationProviderKind::Dingtalk, &payload);
        assert_eq!(ding["msgtype"], "text");

        let wecom = build_provider_webhook_body(NotificationProviderKind::Wecom, &payload);
        assert_eq!(wecom["msgtype"], "markdown");

        let discord = build_provider_webhook_body(NotificationProviderKind::Discord, &payload);
        assert!(discord["content"].as_str().unwrap().contains("AIMP OS"));

        let masked = mask_webhook_url("https://open.feishu.cn/open-apis/bot/v2/hook/secret-token-xyz");
        assert!(masked.starts_with("https://open.feishu.cn/"));
        assert!(!masked.contains("secret-token"));
    }
}
