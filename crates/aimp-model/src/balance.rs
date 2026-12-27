use crate::config::{AimpConfig, ModelSlotConfig, ProviderKind};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BalanceStatus {
    Available,
    LowBalance,
    Depleted,
    Unsupported,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderBalanceInfo {
    pub provider_label: String,
    pub endpoint: String,
    pub models: Vec<String>,
    pub status: BalanceStatus,
    pub currency: Option<String>,
    pub total_balance: Option<f64>,
    pub granted_balance: Option<f64>,
    pub topped_up_balance: Option<f64>,
    pub is_available: Option<bool>,
    pub latency_ms: Option<u64>,
    pub message: String,
    pub checked_at: DateTime<Utc>,
}

/// Derives `https://host[:port]` origin from a configured API base URL (stripping `/v1` etc.).
pub fn extract_origin(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if let Some(scheme_pos) = trimmed.find("://") {
        let rest = &trimmed[scheme_pos + 3..];
        if let Some(slash_pos) = rest.find('/') {
            return trimmed[..scheme_pos + 3 + slash_pos].to_string();
        }
    }
    trimmed.to_string()
}

/// Parses DeepSeek's `GET /user/balance` response JSON.
pub fn parse_deepseek_balance_json(
    raw: &str,
    endpoint: String,
    models: Vec<String>,
    latency_ms: u64,
) -> Result<ProviderBalanceInfo, String> {
    let v: Value = serde_json::from_str(raw).map_err(|e| format!("invalid JSON: {e}"))?;
    let is_available = v.get("is_available").and_then(Value::as_bool);
    let infos = v
        .get("balance_infos")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    // Prefer CNY entry if present, otherwise first entry.
    let chosen = infos
        .iter()
        .find(|item| item.get("currency").and_then(Value::as_str) == Some("CNY"))
        .or_else(|| infos.first());

    let parse_f64 = |val: Option<&Value>| -> Option<f64> {
        val.and_then(|x| {
            x.as_f64()
                .or_else(|| x.as_str().and_then(|s| s.parse::<f64>().ok()))
        })
    };

    let currency = chosen
        .and_then(|c| c.get("currency"))
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let total_balance = chosen.and_then(|c| parse_f64(c.get("total_balance")));
    let granted_balance = chosen.and_then(|c| parse_f64(c.get("granted_balance")));
    let topped_up_balance = chosen.and_then(|c| parse_f64(c.get("topped_up_balance")));

    let status = match (is_available, total_balance, currency.as_deref()) {
        (Some(false), _, _) => BalanceStatus::Depleted,
        (_, Some(total), _) if total <= 0.0 => BalanceStatus::Depleted,
        (_, Some(total), Some("CNY")) if total < 5.0 => BalanceStatus::LowBalance,
        (_, Some(total), _) if total < 1.0 => BalanceStatus::LowBalance,
        _ => BalanceStatus::Available,
    };

    let sym = match currency.as_deref() {
        Some("CNY") => "¥",
        Some("USD") => "$",
        _ => "",
    };
    let message = match (total_balance, currency.as_deref(), is_available) {
        (Some(total), Some(cur), Some(avail)) => {
            format!("DeepSeek balance {sym}{total:.2} {cur} (available={avail})")
        }
        (Some(total), _, _) => format!("DeepSeek balance {sym}{total:.2}"),
        _ => "DeepSeek balance retrieved".to_string(),
    };

    Ok(ProviderBalanceInfo {
        provider_label: "DeepSeek".to_string(),
        endpoint,
        models,
        status,
        currency,
        total_balance,
        granted_balance,
        topped_up_balance,
        is_available,
        latency_ms: Some(latency_ms),
        message,
        checked_at: Utc::now(),
    })
}

/// Parses OpenRouter's `GET /api/v1/auth/key` response JSON.
pub fn parse_openrouter_key_json(
    raw: &str,
    endpoint: String,
    models: Vec<String>,
    latency_ms: u64,
) -> Result<ProviderBalanceInfo, String> {
    let v: Value = serde_json::from_str(raw).map_err(|e| format!("invalid JSON: {e}"))?;
    let data = v.get("data").unwrap_or(&v);
    let limit_remaining = data.get("limit_remaining").and_then(Value::as_f64);
    let limit = data.get("limit").and_then(Value::as_f64);
    let usage = data.get("usage").and_then(Value::as_f64);

    let (status, message) = match limit_remaining {
        Some(rem) if rem <= 0.0 => (
            BalanceStatus::Depleted,
            format!("OpenRouter key limit depleted (usage=${:.4})", usage.unwrap_or(0.0)),
        ),
        Some(rem) if rem < 1.0 => (
            BalanceStatus::LowBalance,
            format!("OpenRouter remaining ${rem:.2} USD (usage=${:.4})", usage.unwrap_or(0.0)),
        ),
        Some(rem) => (
            BalanceStatus::Available,
            format!("OpenRouter remaining ${rem:.2} USD (limit=${:.2})", limit.unwrap_or(rem)),
        ),
        None => (
            BalanceStatus::Available,
            format!(
                "OpenRouter key active (unlimited cap, usage=${:.4} USD)",
                usage.unwrap_or(0.0)
            ),
        ),
    };

    Ok(ProviderBalanceInfo {
        provider_label: "OpenRouter".to_string(),
        endpoint,
        models,
        status,
        currency: Some("USD".to_string()),
        total_balance: limit_remaining,
        granted_balance: None,
        topped_up_balance: limit,
        is_available: Some(!matches!(status, BalanceStatus::Depleted)),
        latency_ms: Some(latency_ms),
        message,
        checked_at: Utc::now(),
    })
}

#[derive(Debug, Clone)]
struct UniqueAccountTarget {
    provider: ProviderKind,
    base_url: String,
    api_key: Option<String>,
    models: Vec<String>,
}

fn collect_unique_targets(cfg: &AimpConfig) -> Vec<UniqueAccountTarget> {
    let sup_fallback = cfg.supervisor.as_ref().and_then(|s| {
        s.resolve_api_key()
            .map(|k| (s.provider, s.base_url.clone(), k))
    });

    let mut all_slots: Vec<&ModelSlotConfig> = Vec::new();
    if let Some(s) = &cfg.supervisor {
        all_slots.push(s);
    }
    if let Some(s) = &cfg.models.weak {
        all_slots.push(s);
    }
    if let Some(s) = &cfg.models.medium {
        all_slots.push(s);
    }
    if let Some(s) = &cfg.models.strong {
        all_slots.push(s);
    }

    let mut map: BTreeMap<(String, String, String), UniqueAccountTarget> = BTreeMap::new();
    for slot in all_slots {
        let base_url = slot
            .base_url
            .clone()
            .unwrap_or_else(|| match slot.provider {
                ProviderKind::OpenaiCompat => "https://api.openai.com/v1".to_string(),
                ProviderKind::Anthropic => "https://api.anthropic.com".to_string(),
                ProviderKind::Gemini => {
                    "https://generativelanguage.googleapis.com/v1beta".to_string()
                }
                ProviderKind::Mock => "mock://local".to_string(),
            });
        let inherited = sup_fallback.as_ref().and_then(|(p, b, k)| {
            if *p == slot.provider && *b == slot.base_url {
                Some(k.clone())
            } else {
                None
            }
        });
        let key = slot.resolve_api_key().or(inherited);
        let key_tag = key
            .as_deref()
            .map(|k| format!("{}:{}", k.len(), k.chars().take(6).collect::<String>()))
            .unwrap_or_else(|| "none".to_string());
        let dedup_key = (
            format!("{:?}", slot.provider),
            base_url.trim_end_matches('/').to_lowercase(),
            key_tag,
        );
        let entry = map.entry(dedup_key).or_insert_with(|| UniqueAccountTarget {
            provider: slot.provider,
            base_url: base_url.clone(),
            api_key: key.clone(),
            models: Vec::new(),
        });
        if !entry.models.contains(&slot.model) {
            entry.models.push(slot.model.clone());
        }
    }

    map.into_values().collect()
}

/// Queries live upstream provider balance/quota APIs (DeepSeek, OpenRouter, etc.)
/// for all unique accounts configured in `AimpConfig`. Never exposes raw API keys.
pub async fn fetch_provider_balances(cfg: &AimpConfig) -> Vec<ProviderBalanceInfo> {
    let targets = collect_unique_targets(cfg);
    if targets.is_empty() {
        return Vec::new();
    }

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(8))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());

    let mut results = Vec::with_capacity(targets.len());
    for target in targets {
        let lower_base = target.base_url.to_lowercase();
        let origin = extract_origin(&target.base_url);

        if target.provider == ProviderKind::Mock {
            results.push(ProviderBalanceInfo {
                provider_label: "Mock".to_string(),
                endpoint: origin,
                models: target.models,
                status: BalanceStatus::Available,
                currency: None,
                total_balance: None,
                granted_balance: None,
                topped_up_balance: None,
                is_available: Some(true),
                latency_ms: Some(0),
                message: "Mock local provider (unlimited)".to_string(),
                checked_at: Utc::now(),
            });
            continue;
        }

        let Some(api_key) = target.api_key else {
            results.push(ProviderBalanceInfo {
                provider_label: format!("{:?}", target.provider),
                endpoint: origin,
                models: target.models,
                status: BalanceStatus::Error,
                currency: None,
                total_balance: None,
                granted_balance: None,
                topped_up_balance: None,
                is_available: Some(false),
                latency_ms: None,
                message: "API key not configured".to_string(),
                checked_at: Utc::now(),
            });
            continue;
        };

        if lower_base.contains("deepseek.com") {
            let url = format!("{origin}/user/balance");
            let started = Instant::now();
            match client.get(&url).bearer_auth(&api_key).send().await {
                Ok(resp) => {
                    let latency_ms = started.elapsed().as_millis() as u64;
                    let status_code = resp.status();
                    let body = resp.text().await.unwrap_or_default();
                    if !status_code.is_success() {
                        results.push(ProviderBalanceInfo {
                            provider_label: "DeepSeek".to_string(),
                            endpoint: origin,
                            models: target.models,
                            status: BalanceStatus::Error,
                            currency: None,
                            total_balance: None,
                            granted_balance: None,
                            topped_up_balance: None,
                            is_available: None,
                            latency_ms: Some(latency_ms),
                            message: format!(
                                "HTTP {} from /user/balance: {}",
                                status_code.as_u16(),
                                body.chars().take(160).collect::<String>()
                            ),
                            checked_at: Utc::now(),
                        });
                    } else {
                        match parse_deepseek_balance_json(&body, origin.clone(), target.models.clone(), latency_ms) {
                            Ok(info) => results.push(info),
                            Err(err) => results.push(ProviderBalanceInfo {
                                provider_label: "DeepSeek".to_string(),
                                endpoint: origin,
                                models: target.models,
                                status: BalanceStatus::Error,
                                currency: None,
                                total_balance: None,
                                granted_balance: None,
                                topped_up_balance: None,
                                is_available: None,
                                latency_ms: Some(latency_ms),
                                message: format!("Failed to parse DeepSeek balance: {err}"),
                                checked_at: Utc::now(),
                            }),
                        }
                    }
                }
                Err(err) => {
                    results.push(ProviderBalanceInfo {
                        provider_label: "DeepSeek".to_string(),
                        endpoint: origin,
                        models: target.models,
                        status: BalanceStatus::Error,
                        currency: None,
                        total_balance: None,
                        granted_balance: None,
                        topped_up_balance: None,
                        is_available: None,
                        latency_ms: Some(started.elapsed().as_millis() as u64),
                        message: format!("Network error querying /user/balance: {err}"),
                        checked_at: Utc::now(),
                    });
                }
            }
        } else if lower_base.contains("openrouter.ai") {
            let url = format!("{origin}/api/v1/auth/key");
            let started = Instant::now();
            match client.get(&url).bearer_auth(&api_key).send().await {
                Ok(resp) => {
                    let latency_ms = started.elapsed().as_millis() as u64;
                    let status_code = resp.status();
                    let body = resp.text().await.unwrap_or_default();
                    if !status_code.is_success() {
                        results.push(ProviderBalanceInfo {
                            provider_label: "OpenRouter".to_string(),
                            endpoint: origin,
                            models: target.models,
                            status: BalanceStatus::Error,
                            currency: Some("USD".to_string()),
                            total_balance: None,
                            granted_balance: None,
                            topped_up_balance: None,
                            is_available: None,
                            latency_ms: Some(latency_ms),
                            message: format!("HTTP {} from /api/v1/auth/key", status_code.as_u16()),
                            checked_at: Utc::now(),
                        });
                    } else {
                        match parse_openrouter_key_json(&body, origin.clone(), target.models.clone(), latency_ms) {
                            Ok(info) => results.push(info),
                            Err(err) => results.push(ProviderBalanceInfo {
                                provider_label: "OpenRouter".to_string(),
                                endpoint: origin,
                                models: target.models,
                                status: BalanceStatus::Error,
                                currency: Some("USD".to_string()),
                                total_balance: None,
                                granted_balance: None,
                                topped_up_balance: None,
                                is_available: None,
                                latency_ms: Some(latency_ms),
                                message: format!("Failed to parse OpenRouter balance: {err}"),
                                checked_at: Utc::now(),
                            }),
                        }
                    }
                }
                Err(err) => {
                    results.push(ProviderBalanceInfo {
                        provider_label: "OpenRouter".to_string(),
                        endpoint: origin,
                        models: target.models,
                        status: BalanceStatus::Error,
                        currency: Some("USD".to_string()),
                        total_balance: None,
                        granted_balance: None,
                        topped_up_balance: None,
                        is_available: None,
                        latency_ms: Some(started.elapsed().as_millis() as u64),
                        message: format!("Network error querying OpenRouter: {err}"),
                        checked_at: Utc::now(),
                    });
                }
            }
        } else {
            let label = match target.provider {
                ProviderKind::Anthropic => "Anthropic",
                ProviderKind::Gemini => "Gemini",
                ProviderKind::OpenaiCompat => "OpenAI-Compat",
                ProviderKind::Mock => "Mock",
            };
            results.push(ProviderBalanceInfo {
                provider_label: label.to_string(),
                endpoint: origin,
                models: target.models,
                status: BalanceStatus::Unsupported,
                currency: None,
                total_balance: None,
                granted_balance: None,
                topped_up_balance: None,
                is_available: Some(true),
                latency_ms: None,
                message: "Provider has no standard balance API; cost is tracked in AIMP local ledger."
                    .to_string(),
                checked_at: Utc::now(),
            });
        }
    }

    results
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::mask_secret;

    #[test]
    fn parses_deepseek_balance_available_and_low_balance() {
        let ok_json = r#"{
            "is_available": true,
            "balance_infos": [
                {
                    "currency": "CNY",
                    "total_balance": "42.50",
                    "granted_balance": "10.00",
                    "topped_up_balance": "32.50"
                }
            ]
        }"#;
        let info = parse_deepseek_balance_json(
            ok_json,
            "https://api.deepseek.com".into(),
            vec!["deepseek-chat".into(), "deepseek-reasoner".into()],
            120,
        )
        .unwrap();
        assert_eq!(info.status, BalanceStatus::Available);
        assert_eq!(info.currency.as_deref(), Some("CNY"));
        assert_eq!(info.total_balance, Some(42.5));
        assert_eq!(info.topped_up_balance, Some(32.5));

        let low_json = r#"{
            "is_available": true,
            "balance_infos": [{"currency": "CNY", "total_balance": "3.20"}]
        }"#;
        let low = parse_deepseek_balance_json(
            low_json,
            "https://api.deepseek.com".into(),
            vec!["deepseek-chat".into()],
            85,
        )
        .unwrap();
        assert_eq!(low.status, BalanceStatus::LowBalance);

        let empty_json = r#"{
            "is_available": false,
            "balance_infos": [{"currency": "CNY", "total_balance": "0.00"}]
        }"#;
        let dep = parse_deepseek_balance_json(
            empty_json,
            "https://api.deepseek.com".into(),
            vec!["deepseek-chat".into()],
            90,
        )
        .unwrap();
        assert_eq!(dep.status, BalanceStatus::Depleted);
    }

    #[test]
    fn parses_openrouter_key_balance_and_origin() {
        assert_eq!(
            extract_origin("https://api.deepseek.com/v1/"),
            "https://api.deepseek.com"
        );
        let raw = r#"{"data":{"limit":25.0,"usage":24.4,"limit_remaining":0.6}}"#;
        let info = parse_openrouter_key_json(
            raw,
            "https://openrouter.ai".into(),
            vec!["openai/gpt-4o".into()],
            150,
        )
        .unwrap();
        assert_eq!(info.status, BalanceStatus::LowBalance);
        assert_eq!(info.total_balance, Some(0.6));
    }

    #[test]
    fn masks_secrets_safely() {
        assert_eq!(mask_secret(""), "");
        assert_eq!(mask_secret("short"), "***");
        assert_eq!(mask_secret("sk-1234567890abcdef"), "sk-1***ef");
    }
}
