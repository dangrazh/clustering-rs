use super::*;
use jsonwebtoken::{encode, EncodingKey, Header};
use serde_json::{json, Value};

#[tokio::test]
async fn allowlist_identity_reload_and_validation() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::open(dir.path().join("data"), 4).await?;
    let path = dir.path().join("users.json");
    std::fs::write(
        &path,
        r#"[{"email":" Alice@Example.invalid ","name":" Alice Reviewer "}]"#,
    )?;
    let config = AllowlistConfig {
        path: path.clone(),
        session_seconds: 3600,
        secure_cookie: true,
    };
    let auth = Auth::with_allowlist(store.clone(), config.clone()).await?;
    assert!(store.users().await?.is_empty());
    assert!(auth.email_login("unknown@example.invalid").await.is_err());
    let first = auth.email_login("ALICE@example.invalid ").await?;
    assert!(first.contains("; Secure;"));
    let a = auth.cookie_session(&first).await?;
    assert_eq!(a.role, Role::User);
    for role in ["SysAdmin", "Read Only User"] {
        std::fs::write(&path, serde_json::to_vec(&json!([{"email":"alice@example.invalid","name":"Alice Reviewer","role":role}]))?)?;
        assert_eq!(serde_json::to_value(auth.cookie_session(&first).await?.role)?, role);
    }
    let second = auth.email_login("alice@example.invalid").await?;
    assert_eq!(a.user.id, auth.cookie_session(&second).await?.user.id);
    assert_eq!(a.user.name, "Alice Reviewer");
    std::fs::write(
        &path,
        r#"[{"email":"alice@example.invalid","name":"Updated Name"}]"#,
    )?;
    assert_eq!(auth.cookie_session(&first).await?.user.name, "Updated Name");
    assert_eq!(
        auth.cookie_session(&auth.email_login("alice@example.invalid").await?)
            .await?
            .user
            .id,
        a.user.id
    );
    std::fs::write(&path, "[]")?;
    assert!(auth.cookie_session(&first).await.is_err());
    for invalid in [
        r#"[{"email":"a@example.invalid","name":"A"},{"email":"A@example.invalid","name":"B"}]"#,
        r#"[{"email":"bad","name":"Name"}]"#,
        r#"[{"email":"a@example.invalid","name":" "}]"#,
        "not JSON",
        r#"[{"email":"a@example.invalid","name":"A","role":"Administrator"}]"#,
    ] {
        std::fs::write(&path, invalid)?;
        assert!(Auth::with_allowlist(store.clone(), config.clone())
            .await
            .is_err());
        assert!(auth.cookie_session(&first).await.is_err());
    }
    std::fs::remove_file(&path)?;
    assert!(auth.email_login("alice@example.invalid").await.is_err());
    Ok(())
}

#[test]
fn roles_enforce_read_only_exceptions_and_admin_boundary() {
    use http::Method;
    for role in [Role::User, Role::ReadOnly] {
        for method in [Method::GET,Method::POST] { assert!(!role.permits(&method,"/api/admin/export")); }
    }
    for action in ["commands", "review/save", "review/prepare", "review/commit", "save-central", "cancel", "resubmit"] {
        assert!(!Role::ReadOnly.permits(&Method::POST,&format!("/api/jobs/id/{action}")));
        assert!(!Role::ReadOnly.permits(&Method::POST,&format!("/api/analyses/id/{action}")));
    }
    for path in ["/api/import","/api/analyze","/api/sessions","/api/series/id/delete","/api/series/id/commands"] {
        assert!(!Role::ReadOnly.permits(&Method::POST,path)); assert!(Role::User.permits(&Method::POST,path));
    }
    for path in ["/api/analyses/id/pivot","/api/analyses/id/pivot/export","/api/analyses/id/cluster-view/export","/api/analyses/id/session/save","/api/analyses/id/view","/api/analyses/id/presence","/api/dashboard/preferences"] {
        assert!(Role::ReadOnly.permits(&Method::POST,path));
    }
    assert!(Role::SysAdmin.permits(&Method::POST,"/api/admin/activate"));
}

fn config() -> EntraConfig {
    EntraConfig {
        tenant: "00000000-0000-4000-8000-000000000001".into(),
        client: "00000000-0000-4000-8000-000000000002".into(),
        secret: "test-only".into(),
        redirect: "https://fixture.invalid/auth/callback".into(),
        allow_guests: false,
        session_seconds: 3600,
    }
}
fn claims(cfg: &EntraConfig) -> Value {
    json!({"tid":cfg.tenant,"aud":cfg.client,"iss":format!("https://login.microsoftonline.com/{}/v2.0",cfg.tenant),
        "oid":"00000000-0000-4000-8000-000000000003","nonce":"expected-nonce",
        "name":"Fixture Reviewer","email":"reviewer@example.invalid","acct":0,"nbf":now()-10,"exp":now()+300})
}
fn validate(value: &Value, cfg: &EntraConfig) -> Result<(Claims, String)> {
    let private = EncodingKey::from_rsa_pem(include_bytes!("auth_fixtures/test-only-private.pem"))?;
    let public = DecodingKey::from_rsa_pem(include_bytes!("auth_fixtures/test-only-public.pem"))?;
    validate_identity(
        &encode(&Header::new(Algorithm::RS256), value, &private)?,
        &public,
        cfg,
        "expected-nonce",
    )
}
#[test]
fn signed_identity_requires_company_claims_and_valid_protocol_values() {
    let cfg = config();
    let good = claims(&cfg);
    assert!(validate(&good, &cfg).is_ok());
    for (field, bad) in [
        ("tid", json!(id())),
        ("aud", json!(id())),
        ("iss", json!("https://attacker.invalid")),
        ("nonce", json!("wrong")),
        ("oid", json!("not-an-object-id")),
        ("exp", json!(now() - 120)),
        ("nbf", json!(now() + 120)),
        ("acct", json!(1)),
        ("name", json!("")),
        ("email", json!("invalid")),
    ] {
        let mut value = good.clone();
        value[field] = bad;
        assert!(validate(&value, &cfg).is_err(), "accepted invalid {field}");
    }
    for field in ["exp", "nbf", "aud", "iss", "acct"] {
        let mut value = good.clone();
        value.as_object_mut().unwrap().remove(field);
        assert!(validate(&value, &cfg).is_err(), "accepted missing {field}");
    }
}
#[tokio::test]
async fn sessions_are_opaque_revocable_and_independent_of_email_changes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::open(dir.path(), 4).await?;
    let user = store
        .user("test:stable-id", "Alice", "alice@example.invalid")
        .await?;
    let auth = Auth::new(store.clone(), None)?;
    assert!(auth.login().is_err());
    let token = auth.issue(&user, 300).await?;
    let cookies = format!("app_session={token}");
    let session = auth.cookie_session(&cookies).await?;
    assert_eq!(session.user.id, user.id);
    assert!(!session.csrf.is_empty());
    let updated = store
        .user("test:stable-id", "Alice New", "new@example.invalid")
        .await?;
    assert_eq!(updated.id, user.id);
    assert_eq!(
        auth.cookie_session(&cookies).await?.user.email,
        "new@example.invalid"
    );
    assert!(auth.cookie_session("app_session=forged").await.is_err());
    let expired = auth.issue(&user, -1).await?;
    assert!(auth
        .cookie_session(&format!("app_session={expired}"))
        .await
        .is_err());
    auth.logout(&cookies).await?;
    assert!(auth.cookie_session(&cookies).await.is_err());
    Ok(())
}

/// The JWKS of auth_fixtures/test-only-public.pem, as an issuer would publish it.
const TEST_JWKS: &str = r#"{"keys":[{"kty":"RSA","use":"sig","alg":"RS256","kid":"test-only-key","n":"pwFVnjMP2eLtf_Lmt6Zfn1sbo8VJYgVc43bezr-iNb_Ymi4FyzB9KtGABki2M90bDOWjFzwlP8coaqNojfirSX6nBKWClUqLbNXmuf8gMTebwF7kC7d4KdwRZTSgSKU61a8aNNC5TtjfwTufllQnSSeMWEFvMOX59csXe29kTLMxKreYqdSQ337Qy-BZ7dhtATgtwFrYZdy1YvAAlmCptf2sBpxxzcut1ssmeqGJjq8OMkwFJ9tF8ADdMfgwHPKze_2VwVDvymaBjUfTUbp5QETloZFxbvnC-1ARFJw4fyvuvOavl08XH3JDaRlJGS053uoP1Ryo8Z_-HkPFo3w0GQ","e":"AQAB"}]}"#;
/// Serves the test-only JWKS like an issuer, counting how often it is fetched.
async fn jwks_server() -> Result<(String, Arc<std::sync::atomic::AtomicUsize>)> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/keys", listener.local_addr()?);
    let fetched = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = fetched.clone();
    tokio::spawn(async move {
        let body = TEST_JWKS;
        while let Ok((mut stream, _)) = listener.accept().await {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut request = [0u8; 4096];
            let _ = stream.read(&mut request).await;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes()).await;
        }
    });
    Ok((url, fetched))
}
fn proxy_config(jwks_url: String) -> ProxyJwtConfig {
    ProxyJwtConfig {
        issuer: "https://issuer.example".into(),
        audience: "00000000-0000-4000-8000-000000000009".into(),
        jwks_url,
        user_list: None,
        listed_only: false,
    }
}
fn proxy_claims() -> Value {
    json!({"iss":"https://issuer.example","aud":"00000000-0000-4000-8000-000000000009",
        "email":" Alice@Example.invalid ","given_name":"Alice","family_name":"Example",
        "roles":["ignored"],"nbf":now()-10,"exp":now()+300})
}
fn bearer(claims: &Value, kid: &str, alg: Algorithm) -> Result<http::HeaderMap> {
    let mut header = Header::new(alg);
    header.kid = Some(kid.into());
    let key = match alg {
        Algorithm::HS256 => EncodingKey::from_secret(b"guessed"),
        _ => EncodingKey::from_rsa_pem(include_bytes!("auth_fixtures/test-only-private.pem"))?,
    };
    let mut headers = http::HeaderMap::new();
    headers.insert(
        http::header::AUTHORIZATION,
        format!("Bearer {}", encode(&header, claims, &key)?).parse()?,
    );
    Ok(headers)
}
#[tokio::test]
async fn proxy_tokens_sign_users_in_with_a_stable_csrf_token() -> Result<()> {
    use std::sync::atomic::Ordering::SeqCst;
    let dir = tempfile::tempdir()?;
    let store = Store::open(dir.path(), 4).await?;
    let (url, fetched) = jwks_server().await?;
    let auth = Auth::with_proxy(store.clone(), proxy_config(url.clone()), None)?;
    let first = auth.session(&bearer(&proxy_claims(), "test-only-key", Algorithm::RS256)?).await?;
    assert_eq!(first.user.email, "alice@example.invalid");
    assert_eq!(first.user.name, "Alice Example");
    assert!(first.by_proxy);
    assert_eq!(serde_json::to_value(&first)?["signedInByProxy"], json!(true));
    // A renewed token is the same user with the same CSRF token, also after a restart.
    let mut renewed = proxy_claims();
    renewed["exp"] = json!(now() + 600);
    renewed["given_name"] = json!("Alicia");
    let second = auth.session(&bearer(&renewed, "test-only-key", Algorithm::RS256)?).await?;
    assert_eq!((second.user.id.as_str(), second.csrf.as_str()), (first.user.id.as_str(), first.csrf.as_str()));
    assert_eq!(second.user.name, "Alicia Example");
    let restarted = Auth::with_proxy(store.clone(), proxy_config(url.clone()), None)?;
    let third = restarted.session(&bearer(&renewed, "test-only-key", Algorithm::RS256)?).await?;
    assert_eq!(third.csrf, first.csrf);
    assert_eq!(fetched.load(SeqCst), 2, "keys are fetched once per process");
    // The name falls back to the email address.
    let mut nameless = proxy_claims();
    nameless["email"] = json!("bob@example.invalid");
    nameless.as_object_mut().unwrap().remove("given_name");
    nameless.as_object_mut().unwrap().remove("family_name");
    assert_eq!(
        auth.session(&bearer(&nameless, "test-only-key", Algorithm::RS256)?).await?.user.name,
        "bob@example.invalid"
    );

    let unauthorized = |result: Result<Session>| {
        matches!(result.err().and_then(|e| e.downcast::<AppError>().ok()), Some(AppError::Unauthorized))
    };
    assert!(unauthorized(auth.session(&http::HeaderMap::new()).await));
    let mut cookie_only = http::HeaderMap::new();
    cookie_only.insert(http::header::COOKIE, "app_session=forged".parse()?);
    assert!(unauthorized(auth.session(&cookie_only).await));
    let mut garbage = http::HeaderMap::new();
    garbage.insert(http::header::AUTHORIZATION, "Bearer not-a-token".parse()?);
    assert!(unauthorized(auth.session(&garbage).await));
    for (field, bad) in [
        ("iss", json!("https://attacker.invalid")),
        ("aud", json!("00000000-0000-4000-8000-000000000001")),
        ("exp", json!(now() - 120)),
        ("nbf", json!(now() + 120)),
        ("email", json!("not-an-email")),
    ] {
        let mut claims = proxy_claims();
        claims[field] = bad;
        assert!(unauthorized(auth.session(&bearer(&claims, "test-only-key", Algorithm::RS256)?).await), "accepted invalid {field}");
    }
    for field in ["iss", "aud", "exp", "email"] {
        let mut claims = proxy_claims();
        claims.as_object_mut().unwrap().remove(field);
        assert!(unauthorized(auth.session(&bearer(&claims, "test-only-key", Algorithm::RS256)?).await), "accepted missing {field}");
    }
    assert!(unauthorized(auth.session(&bearer(&proxy_claims(), "test-only-key", Algorithm::HS256)?).await));
    // An unknown key refreshes the keys, at most once a minute.
    let before = fetched.load(SeqCst);
    assert!(unauthorized(auth.session(&bearer(&proxy_claims(), "other-key", Algorithm::RS256)?).await));
    assert_eq!(fetched.load(SeqCst), before, "keys fetched less than a minute ago");
    auth.keys.write().await.as_mut().unwrap().fetched -= 120;
    assert!(unauthorized(auth.session(&bearer(&proxy_claims(), "other-key", Algorithm::RS256)?).await));
    assert!(unauthorized(auth.session(&bearer(&proxy_claims(), "third-key", Algorithm::RS256)?).await));
    assert_eq!(fetched.load(SeqCst), before + 1);
    Ok(())
}
#[tokio::test]
async fn unreachable_proxy_keys_are_an_error_not_a_sign_out() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::open(dir.path(), 4).await?;
    let auth = Auth::with_proxy(store, proxy_config("http://127.0.0.1:9/keys".into()), None)?;
    let result = auth.session(&bearer(&proxy_claims(), "test-only-key", Algorithm::RS256)?).await;
    let error = result.err().context("signed in without keys")?;
    assert!(error.downcast_ref::<AppError>().is_none(), "{error}");
    assert!(error.to_string().contains("Cannot load the signing keys"));
    Ok(())
}

#[tokio::test]
async fn the_user_list_gives_proxy_users_roles_and_can_limit_access() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::open(dir.path().join("data"), 4).await?;
    let path = dir.path().join("allowed-users.json");
    std::fs::write(&path, r#"[{"email":"alice@example.invalid","name":"Listed Name","role":"SysAdmin"}]"#)?;
    let (url, _) = jwks_server().await?;
    let token = |email: &str| {
        let mut claims = proxy_claims();
        claims["email"] = json!(email);
        bearer(&claims, "test-only-key", Algorithm::RS256)
    };
    let refused = |result: Result<Session>| match result {
        Err(e) => match e.downcast::<AppError>() {
            Ok(AppError::NoAccess(message)) => message,
            other => panic!("unexpected {other:?}"),
        },
        Ok(_) => panic!("signed in"),
    };

    // Without APP_JWT_LISTED_ONLY the list only gives roles; everyone else is a User.
    let mut cfg = proxy_config(url.clone());
    cfg.user_list = Some(path.clone());
    let open = Auth::with_proxy(store.clone(), cfg.clone(), None)?;
    let alice = open.session(&token("alice@example.invalid")?).await?;
    assert_eq!((alice.role, alice.user.name.as_str()), (Role::SysAdmin, "Alice Example"));
    assert_eq!(open.session(&token("bob@example.invalid")?).await?.role, Role::User);

    // With it, unlisted people are refused and not registered.
    cfg.listed_only = true;
    let listed = Auth::with_proxy(store.clone(), cfg, None)?;
    assert_eq!(listed.session(&token("alice@example.invalid")?).await?.role, Role::SysAdmin);
    let message = refused(listed.session(&token("carol@example.invalid")?).await);
    assert!(message.contains("carol@example.invalid has no access"), "{message}");
    assert!(store.users().await?.iter().all(|u| u.email != "carol@example.invalid"));
    // Removing someone from the list refuses their next request, also with a verified token.
    std::fs::write(&path, r#"[{"email":"bob@example.invalid","name":"Bob"}]"#)?;
    refused(listed.session(&token("alice@example.invalid")?).await);
    assert_eq!(listed.session(&token("bob@example.invalid")?).await?.role, Role::User);
    Ok(())
}
