mod directory;
mod groups;
use aimp_model::KernelSection;
use axum::http::header::{AUTHORIZATION, COOKIE};
use axum::http::HeaderMap;
pub(crate) use directory::matches as digest_matches;
pub(crate) use directory::{AccountChange, DirectoryError};
pub(crate) use groups::GroupChange;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};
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
    pub(crate) generation: Option<Uuid>,
    pub node_name: Option<String>,
    pub model_tiers: Vec<aimp_proto::ModelTier>,
    pub role: AuthRole,
    pub supervisor: Option<Supervisor>,
}

impl Principal {
    pub(crate) fn new(role: AuthRole) -> Self {
        Self {
            role,
            generation: None,
            node_name: None,
            model_tiers: Vec::new(),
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
    directory: Arc<RwLock<directory::Directory>>,
    registry: crate::engine::fleet::SharedRegistry,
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
        if !cfg.node_tokens.is_empty() && cfg.node_token_env.is_some() {
            return Err("choose either node_tokens or node_token_env".into());
        }
        if !(10..=3600).contains(&cfg.heartbeat_timeout_secs) {
            return Err("heartbeat_timeout_secs must be between 10 and 3600".into());
        }
        for name in cfg.node_model_tiers.keys() {
            if !cfg.node_tokens.contains_key(name) {
                return Err(format!(
                    "node_model_tiers requires a dedicated credential for {name}"
                ));
            }
        }
        for (name, env) in &cfg.node_tokens {
            if !aimp_proto::valid_account_name(name) {
                return Err(format!("invalid node name: {name}"));
            }
            let mut node = Principal::new(AuthRole::Node);
            node.node_name = Some(name.clone());
            node.model_tiers = cfg.node_model_tiers.get(name).cloned().unwrap_or_default();
            self.add_credential(&secret(env)?, node)?;
        }
        if let Some(name) = &cfg.node_token_env {
            self.add_credential(&secret(name)?, Principal::new(AuthRole::Node))?;
        }
        self.accounts = Some(cfg.supervisors.clone());
        for account in &cfg.supervisors {
            self.validate_grant(
                &account.id,
                account.allow_execution,
                &account.access,
                &account.limits,
            )?;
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
        if !directory::valid_id(id)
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
                generation: None,
                node_name: None,
                model_tiers: Vec::new(),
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
            || (role == AuthRole::Node && self.registry.read().unwrap().has_issued())
    }

    pub(crate) fn authenticate(&self, token: &str) -> Option<Principal> {
        let digest: [u8; 32] = Sha256::digest(token).into();
        let directory = self.directory.read().unwrap();
        if let Some((_, principal)) = self
            .credentials
            .iter()
            .find(|(hash, _)| directory::matches(hash, &digest))
        {
            if principal
                .node_name
                .as_ref()
                .is_some_and(|name| self.registry.read().unwrap().disabled(name))
            {
                return None;
            }
            return directory.apply(principal.clone());
        }
        directory
            .issued(&digest)
            .or_else(|| self.registry.read().unwrap().identify(&digest))
    }

    pub(crate) fn is_current(&self, principal: &Principal) -> bool {
        principal.supervisor.as_ref().is_none_or(|user| {
            let directory = self.directory.read().unwrap();
            directory.generation(&user.id) == principal.generation
        })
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
            .filter(|p| self.is_current(p))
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
