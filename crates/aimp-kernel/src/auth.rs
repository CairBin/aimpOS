use aimp_model::KernelSection;
use axum::http::header::{AUTHORIZATION, COOKIE};
use axum::http::HeaderMap;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

pub(crate) const SESSION_COOKIE_NAME: &str = "aimp_session";
pub(crate) const SESSION_SECONDS: u64 = 7 * 24 * 3600;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthRole {
    Admin,
    ReadOnly,
    Supervisor,
    Node,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Supervisor {
    pub id: String,
    pub allow_execution: bool,
}

#[derive(Clone)]
pub(crate) struct Principal {
    pub role: AuthRole,
    pub supervisor: Option<Supervisor>,
}

impl Principal {
    fn new(role: AuthRole) -> Self {
        Self {
            role,
            supervisor: None,
        }
    }

    pub fn user_id(&self) -> &str {
        match &self.supervisor {
            Some(s) => &s.id,
            None => match self.role {
                AuthRole::Admin => "admin",
                AuthRole::ReadOnly => "readonly",
                AuthRole::Node => "node",
                AuthRole::Supervisor => unreachable!(),
            },
        }
    }

    pub fn can_write(&self) -> bool {
        matches!(self.role, AuthRole::Admin | AuthRole::Supervisor)
    }

    pub fn can_execute(&self) -> bool {
        self.role == AuthRole::Admin || self.supervisor.as_ref().is_some_and(|s| s.allow_execution)
    }
}

#[derive(Clone, Default)]
pub struct AuthPolicy {
    pub(crate) accounts: Option<Vec<aimp_model::SupervisorAccount>>,
    credentials: Vec<([u8; 32], Principal)>,
    sessions: Arc<Mutex<HashMap<String, (Instant, Principal)>>>,
}

impl AuthPolicy {
    pub fn new(admin_token: Option<String>, readonly_token: Option<String>) -> Self {
        let mut policy = Self::default();
        for (token, role) in [
            (admin_token, AuthRole::Admin),
            (readonly_token, AuthRole::ReadOnly),
        ] {
            if let Some(token) = token.filter(|t| !t.trim().is_empty()) {
                policy
                    .credentials
                    .push((Sha256::digest(token.trim()).into(), Principal::new(role)));
            }
        }
        policy
    }

    /// Resolve the configured secrets once. Missing or ambiguous credentials must fail startup.
    pub fn with_accounts(mut self, cfg: &KernelSection) -> Result<Self, String> {
        fn secret(name: &str) -> Result<String, String> {
            std::env::var(name)
                .ok()
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_graphic()))
                .ok_or_else(|| {
                    format!("missing or invalid credential in environment variable {name}")
                })
        }
        if self.credentials.len() == 2 && self.credentials[0].0 == self.credentials[1].0 {
            return Err("admin and observer credentials must be different".into());
        }
        if let Some(name) = &cfg.node_token_env {
            self.add_credential(&secret(name)?, Principal::new(AuthRole::Node))?;
        }
        self.accounts = Some(cfg.supervisors.clone());
        for account in &cfg.supervisors {
            if account
                .limits
                .monthly_cost_usd
                .is_some_and(|v| !v.is_finite() || v < 0.0)
            {
                return Err(format!("invalid monthly_cost_usd for {}", account.id));
            }
            self.add_supervisor(
                &account.id,
                &secret(&account.token_env)?,
                account.allow_execution,
            )?;
        }
        Ok(self)
    }

    fn add_credential(&mut self, token: &str, principal: Principal) -> Result<(), String> {
        if token.trim().is_empty() || self.authenticate(token).is_some() {
            return Err("credentials must be nonempty and unique across all roles".into());
        }
        self.credentials
            .push((Sha256::digest(token).into(), principal));
        Ok(())
    }

    pub(crate) fn add_supervisor(
        &mut self,
        id: &str,
        token: &str,
        allow_execution: bool,
    ) -> Result<(), String> {
        if !(1..=64).contains(&id.len())
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
            || ["admin", "readonly", "node", "system"]
                .iter()
                .any(|s| s.eq_ignore_ascii_case(id))
            || self
                .credentials
                .iter()
                .any(|(_, p)| p.user_id().eq_ignore_ascii_case(id))
        {
            return Err(format!(
                "invalid, reserved or duplicate supervisor id: {id}"
            ));
        }
        self.add_credential(
            token,
            Principal {
                role: AuthRole::Supervisor,
                supervisor: Some(Supervisor {
                    id: id.to_owned(),
                    allow_execution,
                }),
            },
        )
    }

    pub fn is_protected(&self) -> bool {
        !self.credentials.is_empty()
    }

    pub(crate) fn has_role(&self, role: AuthRole) -> bool {
        self.credentials.iter().any(|(_, p)| p.role == role)
    }

    pub(crate) fn authenticate(&self, token: &str) -> Option<Principal> {
        let digest: [u8; 32] = Sha256::digest(token).into();
        self.credentials
            .iter()
            .find(|(hash, _)| {
                hash.iter()
                    .zip(digest)
                    .fold(0u8, |diff, (a, b)| diff | (a ^ b))
                    == 0
            })
            .map(|(_, p)| p.clone())
    }

    pub(crate) fn resolve(&self, headers: &HeaderMap) -> Option<Principal> {
        if !self.is_protected() {
            return Some(Principal::new(AuthRole::Admin));
        }
        // Never retry a rejected explicit credential with an ambient browser session.
        if let Some(header) = headers.get(AUTHORIZATION) {
            return self.authenticate(header.to_str().ok()?.strip_prefix("Bearer ")?);
        }
        self.session_principal(session_cookie(headers)?)
    }

    pub(crate) fn session_principal(&self, key: &str) -> Option<Principal> {
        self.sessions
            .lock()
            .unwrap()
            .get(key)
            .filter(|(expires, _)| *expires > Instant::now())
            .map(|(_, principal)| principal.clone())
    }

    pub(crate) fn login(&self, principal: Principal) -> String {
        let key = Uuid::new_v4().simple().to_string();
        let now = Instant::now();
        let mut sessions = self.sessions.lock().unwrap();
        sessions.retain(|_, (expires, _)| *expires > now);
        if sessions.len() >= 1024 {
            if let Some(oldest) = sessions
                .iter()
                .min_by_key(|(_, (exp, _))| *exp)
                .map(|(k, _)| k.clone())
            {
                sessions.remove(&oldest);
            }
        }
        sessions.insert(
            key.clone(),
            (now + Duration::from_secs(SESSION_SECONDS), principal),
        );
        key
    }

    pub(crate) fn logout(&self, headers: &HeaderMap) {
        if let Some(key) = session_cookie(headers) {
            self.sessions.lock().unwrap().remove(key);
        }
    }
}

pub(crate) fn session_cookie(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|raw| raw.split(';'))
        .filter_map(|part| part.trim().split_once('='))
        .find(|(name, _)| *name == SESSION_COOKIE_NAME)
        .map(|(_, value)| value)
}
