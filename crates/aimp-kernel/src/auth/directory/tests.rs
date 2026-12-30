use super::*;
use crate::{build_router_with_rbac, SqliteStateStore};
use aimp_supervisor::AuditLedger;
use reqwest::{Client, StatusCode};
use tokio::net::TcpListener;

fn engine(store: &SqliteStateStore) -> KernelEngine {
    KernelEngine::from_store(store.clone(), AuditLedger::in_memory(), None, "mock").unwrap()
}

fn policy() -> AuthPolicy {
    let mut policy = AuthPolicy::new(Some("root-test".into()), Some("read-test".into()));
    policy.add_supervisor("local", "local-test", false).unwrap();
    policy.accounts = Some(vec![SupervisorAccount {
        id: "local".into(),
        token_env: "PRIVATE_VARIABLE".into(),
        allow_execution: false,
        group_id: None,
        limits: Default::default(),
        access: Default::default(),
    }]);
    let mut node = Principal::new(AuthRole::Node);
    node.node_name = Some("linux".into());
    policy.add_credential("linux-test", node).unwrap();
    policy
}

async fn serve(e: &KernelEngine, policy: AuthPolicy) -> String {
    let app = build_router_with_rbac(e.clone(), policy);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}/api/v1")
}

fn grant() -> Value {
    json!({"enabled":true, "allow_execution":false, "access":{"nodes":["linux"]},
        "limits":{"max_concurrent":0,"worker":{"max_rpm":10}}})
}

#[tokio::test]
async fn admin_only_and_revocation_covers_token_cookie_and_restart() {
    let store = SqliteStateStore::in_memory().unwrap();
    let e = engine(&store);
    let api = serve(&e, policy()).await;
    let url = format!("{api}/admin/accounts");
    let c = Client::new();
    for token in ["read-test", "local-test", "linux-test"] {
        for req in [c.get(&url), c.post(&url)] {
            assert_eq!(
                req.bearer_auth(token).send().await.unwrap().status(),
                StatusCode::FORBIDDEN
            );
        }
    }
    let open = serve(&engine(&store), AuthPolicy::default()).await;
    assert_eq!(
        c.get(format!("{open}/admin/accounts"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    let view = c.get(&url).bearer_auth("root-test").send().await.unwrap();
    assert_eq!(view.headers()["cache-control"], "private, no-store");
    let view: Value = view.json().await.unwrap();
    assert!(!view.to_string().contains("PRIVATE_VARIABLE"));
    let post = |body: Value| c.post(&url).bearer_auth("root-test").json(&body).send();
    let create =
        json!({"action":"create","id":"test-web","grant":grant(),"revision":view["revision"]});
    let created: Value = post(create.clone())
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(post(create).await.unwrap().status(), StatusCode::CONFLICT);
    let secret = created["token"].as_str().unwrap();
    assert!(!store.account_directory().unwrap().unwrap().contains(secret));
    assert!(!serde_json::to_string(&e.audit().records())
        .unwrap()
        .contains(secret));
    let who = format!("{api}/auth/whoami");
    let login = c
        .post(format!("{api}/auth/login"))
        .json(&json!({"password":secret}))
        .send()
        .await
        .unwrap();
    let cookie = login.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let info: Value = c
        .get(&who)
        .header("cookie", cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(info["quota"]["blocked_by"], "max_concurrent");
    assert_eq!(info["access"]["nodes"], json!(["linux"]));
    assert_eq!(info["can_execute"], false);
    let rotated: Value =
        post(json!({"action":"rotate","id":"test-web","revision":created["revision"]}))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
    for req in [
        c.get(&who).header("cookie", cookie),
        c.get(&who).bearer_auth(secret),
    ] {
        assert_eq!(req.send().await.unwrap().status(), StatusCode::UNAUTHORIZED);
    }
    let new_secret = rotated["token"].as_str().unwrap();
    let restart = policy();
    let restored = engine(&store);
    restart.initialize_directory(&restored).unwrap();
    assert!(restart.authenticate(secret).is_none());
    assert_eq!(
        restart.authenticate(new_secret).unwrap().user_id(),
        "test-web"
    );
    let mut off = grant();
    off["enabled"] = json!(false);
    let disabled: Value =
        post(json!({"action":"update","id":"test-web","revision":rotated["revision"],"grant":off}))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
    assert!(disabled.get("token").is_none());
    assert_eq!(
        c.get(&who)
            .bearer_auth(new_secret)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert!(AuthPolicy::default()
        .initialize_directory(&restored)
        .is_err());
    restart.initialize_directory(&restored).unwrap();
    assert!(restart.authenticate(new_secret).is_none());
    assert_eq!(
        restored.account_quotas()[1].blocked_by.as_deref(),
        Some("account_disabled")
    );
}

#[test]
fn override_is_reversible_and_changed_config_requires_review() {
    let store = SqliteStateStore::in_memory().unwrap();
    let e = engine(&store);
    let p = policy();
    p.initialize_directory(&e).unwrap();
    let session = p.login(p.authenticate("local-test").unwrap());
    let update = |id: &str, g: Value| {
        serde_json::from_value(
            json!({"action":"update","id":id,"grant":g,"revision":p.directory_view()["revision"]}),
        )
        .unwrap()
    };
    let mut bad = grant();
    bad["access"]["nodes"] = json!(["unregistered"]);
    assert!(p.change_account(&e, update("local", bad)).is_err());
    assert!(p.session_principal(&session).is_some());
    let mut changed = grant();
    changed["allow_execution"] = json!(true);
    assert!(p.change_account(&e, update("local", changed)).is_ok());
    assert!(p.session_principal(&session).is_none());
    assert!(p.authenticate("local-test").unwrap().can_execute());
    let mut other = policy();
    other.accounts.as_mut().unwrap()[0].limits.max_concurrent = Some(2);
    other.initialize_directory(&e).unwrap();
    assert!(other.authenticate("local-test").is_none());
    let view = other.directory_view();
    assert_eq!(view["accounts"][0]["suspended"], true);
    assert!(other
        .change_account(
            &e,
            AccountChange::Reset {
                id: "local".into(),
                revision: serde_json::from_value(view["revision"].clone()).unwrap()
            }
        )
        .is_ok());
    assert!(!other.authenticate("local-test").unwrap().can_execute());
    assert_eq!(e.account_quotas()[0].limits.max_concurrent, Some(2));
}

#[test]
fn rejects_ambiguous_ids_bad_scopes_and_invalid_saved_directory() {
    let store = SqliteStateStore::in_memory().unwrap();
    let e = engine(&store);
    let p = policy();
    p.initialize_directory(&e).unwrap();
    let revision = p.directory.read().unwrap().revision;
    for id in [
        "..", "Admin", "NUL", "LOCAL", "system", "_system", "_System", "_batch", "new user",
    ] {
        assert!(p
            .change_account(
                &e,
                AccountChange::Create {
                    id: id.into(),
                    revision,
                    grant: serde_json::from_value(grant()).unwrap()
                }
            )
            .is_err());
    }
    let mut invalid = grant();
    invalid["access"]["sync_workspaces"] = json!(true);
    assert!(p
        .change_account(
            &e,
            AccountChange::Create {
                id: "new-user".into(),
                revision,
                grant: serde_json::from_value(invalid).unwrap()
            }
        )
        .is_err());
    assert!(store.account_directory().unwrap().is_none());
    store.save_account_directory("not json").unwrap();
    assert!(p.initialize_directory(&e).is_err());
}

#[test]
fn group_changes_cannot_reapprove_a_suspended_override() {
    let store = SqliteStateStore::in_memory().unwrap();
    let e = engine(&store);
    let p = policy();
    p.initialize_directory(&e).unwrap();
    let change = |p: &AuthPolicy, mut body: Value| {
        body["revision"] = p.directory_view()["revision"].clone();
        p.change_group(&e, serde_json::from_value(body).unwrap())
    };
    assert!(change(
        &p,
        json!({"action":"create","id":"dev","name":"dev","template":{"allow_execution":true}})
    )
    .is_ok());
    let apply = json!({"action":"apply","id":"dev","user_ids":["local"]});
    assert!(change(&p, apply.clone()).is_ok());
    assert!(p.authenticate("local-test").unwrap().can_execute());
    let mut p = policy();
    p.accounts.as_mut().unwrap()[0].limits.max_concurrent = Some(2);
    p.initialize_directory(&e).unwrap();
    assert!(p.authenticate("local-test").is_none());
    assert!(change(&p, apply).is_err());
    assert!(change(
        &p,
        json!({"action":"batch_status","enabled":true,"user_ids":["local"]})
    )
    .is_err());
    assert!(change(&p, json!({"action":"delete","id":"dev"})).is_ok());
    for _ in 0..2 {
        assert!(p.authenticate("local-test").is_none());
        assert!(p.directory_view()["accounts"][0]["grant"]["group_id"].is_null());
        assert!(!e.account_quotas()[0].enabled);
        p.initialize_directory(&e).unwrap();
    }
    assert_eq!(e.audit().records().len(), 3);
    let payload = serde_json::to_value(e.audit().records()).unwrap();
    assert_eq!(
        payload[1]["event"]["changes"]["members"]["local"]["after"]["allow_execution"],
        true
    );
    assert!(!payload.to_string().contains("PRIVATE_VARIABLE"));
}
