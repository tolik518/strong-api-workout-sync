//! Authentication against the Strong backend.
//!
//! Strong answers password logins from unknown devices with `MFA_REQUIRED` and e-mails a
//! 6-digit code. Once a `deviceId` has completed MFA, password logins with that id were observed
//! to succeed without MFA.
//!
//! - `strong-sync-service login` (interactive, once): password login, MFA with the e-mailed
//!   code, saves tokens and the now trusted device id.
//! - Scheduled runs: refresh the stored tokens. If that fails, a password login with the trusted
//!   device id. If Strong asks for MFA again, password logins are paused (`mfa_blocked`) until
//!   `login` is run again, so a scheduled run never sends more than one MFA e-mail.

use crate::token_store::{self, AuthState};
use std::io::{BufRead, Write};
use std::path::Path;
use strong_api_lib::mfa::{mfa_page_url, parse_mfa_redirect};
use strong_api_lib::models::error::MfaRequiredError;
use strong_api_lib::strong_api::StrongApi;
use uuid::Uuid;

const RUN_LOGIN: &str = "Run `strong-sync-service login` once to sign in";

/// Authentication for scheduled runs: refresh, then password login with the trusted device.
pub async fn authenticate(
    strong_api: &mut StrongApi,
    username: &str,
    password: &str,
    token_path: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut state = token_store::load(token_path)?.unwrap_or_default();
    strong_api.device_id = state.device_id.clone();

    if has_tokens(&state) {
        match refresh(strong_api, &mut state, token_path).await {
            Ok(()) => {
                println!("Authenticated by refreshing stored tokens");
                return Ok(());
            }
            Err(e) => eprintln!("Refreshing the stored Strong tokens failed: {e}"),
        }
    }

    if state.mfa_blocked {
        return Err(format!(
            "Strong asked for MFA on the last password login, so password logins are paused. {RUN_LOGIN}."
        )
        .into());
    }
    if state.device_id.is_none() {
        return Err(format!(
            "No Strong tokens or trusted device in {}. {RUN_LOGIN}.",
            token_path.display()
        )
        .into());
    }

    println!("Trying a password login with the trusted device id");
    if let Err(e) = strong_api.login(username, password).await {
        if e.is::<MfaRequiredError>() {
            state.mfa_blocked = true;
            token_store::save(token_path, &state)?;
            return Err(format!(
                "Strong asked for MFA (and e-mailed a code), the device is no longer trusted. \
                 Password logins are paused. {RUN_LOGIN}."
            )
            .into());
        }
        return Err(e);
    }

    store_api_tokens(&mut state, strong_api);
    token_store::save(token_path, &state)?;
    println!("Authenticated with password login");
    Ok(())
}

fn has_tokens(state: &AuthState) -> bool {
    state.access_token.is_some() && state.refresh_token.is_some() && state.user_id.is_some()
}

/// Refreshes the tokens in `state` and saves the rotated ones.
async fn refresh(
    strong_api: &mut StrongApi,
    state: &mut AuthState,
    token_path: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    strong_api.access_token = state.access_token.clone();
    strong_api.refresh_token = state.refresh_token.clone();
    strong_api.user_id = state.user_id.clone();

    // Persist the key before sending, so a lost response is retried with the same key
    // (the backend then answers with the same rotated refresh token).
    let key = match &state.refresh_idempotency_key {
        Some(key) => key.clone(),
        None => {
            let key = Uuid::new_v4().to_string();
            state.refresh_idempotency_key = Some(key.clone());
            token_store::save(token_path, state)?;
            key
        }
    };

    strong_api.refresh_with_idempotency_key(Some(&key)).await?;
    store_api_tokens(state, strong_api);
    token_store::save(token_path, state)
}

/// One-time interactive login, including the MFA step. Saves the tokens to `token_path`.
pub async fn interactive_login(
    strong_api: &mut StrongApi,
    username: &str,
    password: &str,
    token_path: &Path,
    input: &mut impl BufRead,
    output: &mut impl Write,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut state = token_store::load(token_path)?.unwrap_or_default();

    // Reuse the device id across logins (it becomes trusted after MFA), and save it before
    // the request.
    let device_id = state
        .device_id
        .get_or_insert_with(generate_device_id)
        .clone();
    token_store::save(token_path, &state)?;
    strong_api.device_id = Some(device_id);

    if let Err(error) = strong_api.login(username, password).await {
        let Some(mfa) = error.downcast_ref::<MfaRequiredError>().cloned() else {
            return Err(error);
        };

        writeln!(output, "Strong sent a verification code to your e-mail.")?;
        if let Some(expires_at) = &mfa.expires_at {
            writeln!(output, "It expires at {expires_at}.")?;
        }
        writeln!(
            output,
            "(Alternatively open {} in a desktop browser, enter the code there and paste the \
             strongapp://mfa-redirect link the page tries to open.)",
            mfa_page_url(&mfa)?
        )?;
        write!(output, "Code: ")?;
        output.flush()?;

        let mut line = String::new();
        input.read_line(&mut line)?;
        let line = line.trim();

        if line.len() == 6 && line.chars().all(|c| c.is_ascii_digit()) {
            strong_api.complete_mfa_with_code(&mfa, line).await?;
        } else {
            let (challenge, token) = parse_mfa_redirect(line)
                .map_err(|e| format!("Expected the 6-digit code or a strongapp:// link: {e}"))?;
            let challenge = challenge
                .or_else(|| mfa.challenge.clone())
                .ok_or("No MFA challenge available")?;
            strong_api.mfa_verify(&challenge, &token).await?;
        }
    }

    store_api_tokens(&mut state, strong_api);
    state.mfa_blocked = false;
    token_store::save(token_path, &state)?;
    writeln!(
        output,
        "Logged in. Tokens saved to {}",
        token_path.display()
    )?;
    Ok(())
}

/// Copies the API's tokens into `state` and drops the idempotency key of the old refresh token.
fn store_api_tokens(state: &mut AuthState, strong_api: &StrongApi) {
    state.access_token = strong_api.access_token.clone();
    state.refresh_token = strong_api.refresh_token.clone();
    state.user_id = strong_api.user_id.clone();
    state.refresh_idempotency_key = None;
}

/// 12 random alphanumeric characters, the same format as the Strong app's device id.
fn generate_device_id() -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    Uuid::new_v4().as_bytes()[..12]
        .iter()
        .map(|b| ALPHABET[*b as usize % ALPHABET.len()] as char)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::Url;
    use std::fs;
    use wiremock::matchers::{body_json, body_string_contains, header_exists, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn temp_path(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("strong-auth-{}-{}.json", name, std::process::id()))
    }

    fn stored_state() -> AuthState {
        AuthState {
            access_token: Some("old-access".into()),
            refresh_token: Some("old-refresh".into()),
            user_id: Some("user-1".into()),
            device_id: Some("Dev123456789".into()),
            ..Default::default()
        }
    }

    fn api(server: &MockServer) -> StrongApi {
        StrongApi::new(Url::parse(&server.uri()).unwrap())
    }

    fn login_ok() -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "accessToken": "login-access",
            "refreshToken": "login-refresh",
            "userId": "user-1"
        }))
    }

    fn mfa_required(server: &MockServer) -> ResponseTemplate {
        ResponseTemplate::new(403).set_body_json(serde_json::json!({
            "messageToUser": "A verification code has been sent to your email.",
            "redirectUrl": format!("{}/auth/mfa/abc", server.uri()),
            "challenge": "abc",
            "expiresAt": "2026-12-04T12:00:00Z",
            "code": "MFA_REQUIRED",
            "description": "MFA required by policy"
        }))
    }

    async fn mount(
        server: &MockServer,
        verb: &str,
        route: &str,
        response: ResponseTemplate,
        n: u64,
    ) {
        Mock::given(method(verb))
            .and(path(route))
            .respond_with(response)
            .expect(n)
            .mount(server)
            .await;
    }

    async fn run(server: &MockServer, token_path: &Path) -> Result<(), Box<dyn std::error::Error>> {
        authenticate(&mut api(server), "user", "pass", token_path).await
    }

    #[tokio::test]
    async fn refresh_rotates_and_saves_tokens_without_password_login() {
        let server = MockServer::start().await;
        mount(
            &server,
            "POST",
            "/auth/login",
            ResponseTemplate::new(500),
            0,
        )
        .await;
        Mock::given(method("POST"))
            .and(path("/auth/login/refresh"))
            .and(header_exists("Idempotency-Key"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "accessToken": "new-access",
                "refreshToken": "new-refresh"
            })))
            .expect(1)
            .mount(&server)
            .await;

        let token_path = temp_path("refresh-ok");
        token_store::save(&token_path, &stored_state()).unwrap();
        run(&server, &token_path).await.unwrap();

        let requests = server.received_requests().await.unwrap();
        assert!(requests[0].headers.get("authorization").is_none());
        let saved = token_store::load(&token_path).unwrap().unwrap();
        assert_eq!(saved.access_token.as_deref(), Some("new-access"));
        assert_eq!(saved.refresh_token.as_deref(), Some("new-refresh"));
        assert_eq!(saved.user_id.as_deref(), Some("user-1"));
        assert_eq!(saved.device_id.as_deref(), Some("Dev123456789"));
        assert!(saved.refresh_idempotency_key.is_none());
        fs::remove_file(&token_path).unwrap();
    }

    #[tokio::test]
    async fn failed_refresh_falls_back_to_password_login_with_device_id() {
        let server = MockServer::start().await;
        mount(
            &server,
            "POST",
            "/auth/login/refresh",
            ResponseTemplate::new(401),
            1,
        )
        .await;
        Mock::given(method("POST"))
            .and(path("/auth/login"))
            .and(body_json(serde_json::json!({
                "usernameOrEmail": "user",
                "password": "pass",
                "deviceId": "Dev123456789"
            })))
            .respond_with(login_ok())
            .expect(1)
            .mount(&server)
            .await;

        let token_path = temp_path("fallback-ok");
        token_store::save(&token_path, &stored_state()).unwrap();
        run(&server, &token_path).await.unwrap();

        let saved = token_store::load(&token_path).unwrap().unwrap();
        assert_eq!(saved.refresh_token.as_deref(), Some("login-refresh"));
        assert!(saved.refresh_idempotency_key.is_none());
        assert!(!saved.mfa_blocked);
        fs::remove_file(&token_path).unwrap();
    }

    #[tokio::test]
    async fn failed_refresh_and_login_keep_tokens_and_idempotency_key_for_retry() {
        let server = MockServer::start().await;
        mount(
            &server,
            "POST",
            "/auth/login/refresh",
            ResponseTemplate::new(500),
            2,
        )
        .await;
        mount(
            &server,
            "POST",
            "/auth/login",
            ResponseTemplate::new(500),
            2,
        )
        .await;

        let token_path = temp_path("retry");
        token_store::save(&token_path, &stored_state()).unwrap();

        run(&server, &token_path).await.unwrap_err();
        let after_first = token_store::load(&token_path).unwrap().unwrap();
        let key = after_first.refresh_idempotency_key.clone().unwrap();
        assert_eq!(after_first.refresh_token.as_deref(), Some("old-refresh"));

        run(&server, &token_path).await.unwrap_err();
        let requests = server.received_requests().await.unwrap();
        let keys: Vec<_> = requests
            .iter()
            .filter(|r| r.url.path() == "/auth/login/refresh")
            .map(|r| {
                r.headers
                    .get("Idempotency-Key")
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .to_string()
            })
            .collect();
        assert_eq!(keys, vec![key.clone(), key]);
        fs::remove_file(&token_path).unwrap();
    }

    #[tokio::test]
    async fn mfa_on_fallback_blocks_further_password_logins() {
        let server = MockServer::start().await;
        mount(
            &server,
            "POST",
            "/auth/login/refresh",
            ResponseTemplate::new(401),
            2,
        )
        .await;
        mount(&server, "POST", "/auth/login", mfa_required(&server), 1).await;

        let token_path = temp_path("mfa-block");
        token_store::save(&token_path, &stored_state()).unwrap();

        let err = run(&server, &token_path).await.unwrap_err();
        assert!(err.to_string().contains("strong-sync-service login"));
        assert!(token_store::load(&token_path).unwrap().unwrap().mfa_blocked);

        // Second run: refresh is tried again, but no password login (no further e-mail).
        let err = run(&server, &token_path).await.unwrap_err();
        assert!(err.to_string().contains("paused"));
        fs::remove_file(&token_path).unwrap();
    }

    #[tokio::test]
    async fn without_tokens_and_device_id_no_request_is_made() {
        let server = MockServer::start().await;
        let token_path = temp_path("missing");
        let _ = fs::remove_file(&token_path);

        let err = run(&server, &token_path).await.unwrap_err();
        assert!(err.to_string().contains("strong-sync-service login"));
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn interactive_login_with_code_completes_mfa_and_clears_block() {
        let server = MockServer::start().await;
        mount(&server, "POST", "/auth/login", mfa_required(&server), 1).await;
        mount(
            &server,
            "GET",
            "/auth/mfa/abc",
            ResponseTemplate::new(200).set_body_string(
                r#"<input id="ChallengeId" name="ChallengeId" type="hidden" value="abc" />
                   <input id="RedirectUrl" name="RedirectUrl" type="hidden" value="strongapp&#x3A;&#x2F;&#x2F;mfa-redirect" />
                   <input name="__RequestVerificationToken" type="hidden" value="af-1" />"#,
            ),
            1,
        )
        .await;
        Mock::given(method("POST"))
            .and(path("/auth/mfa/abc"))
            .and(body_string_contains("Code=123456"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"<button data-redirect="strongapp://mfa-redirect?challenge=abc&amp;token=tok-1">"#,
            ))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/auth/mfa/verify"))
            .and(body_json(
                serde_json::json!({"challenge": "abc", "token": "tok-1"}),
            ))
            .respond_with(login_ok())
            .expect(1)
            .mount(&server)
            .await;

        let token_path = temp_path("interactive-code");
        token_store::save(
            &token_path,
            &AuthState {
                device_id: Some("Dev123456789".into()),
                mfa_blocked: true,
                ..Default::default()
            },
        )
        .unwrap();

        let mut output = Vec::new();
        interactive_login(
            &mut api(&server),
            "user",
            "pass",
            &token_path,
            &mut "123456\n".as_bytes(),
            &mut output,
        )
        .await
        .unwrap();

        let saved = token_store::load(&token_path).unwrap().unwrap();
        assert_eq!(saved.refresh_token.as_deref(), Some("login-refresh"));
        assert_eq!(saved.device_id.as_deref(), Some("Dev123456789"));
        assert!(!saved.mfa_blocked);
        fs::remove_file(&token_path).unwrap();
    }

    #[tokio::test]
    async fn interactive_login_accepts_pasted_redirect_link() {
        let server = MockServer::start().await;
        mount(&server, "POST", "/auth/login", mfa_required(&server), 1).await;
        Mock::given(method("POST"))
            .and(path("/auth/mfa/verify"))
            .and(body_json(
                serde_json::json!({"challenge": "abc", "token": "tok-1"}),
            ))
            .respond_with(login_ok())
            .expect(1)
            .mount(&server)
            .await;

        let token_path = temp_path("interactive-link");
        let _ = fs::remove_file(&token_path);
        let mut input = "Failed to launch 'strongapp://mfa-redirect?challenge=abc&token=tok-1' because the scheme does not have a registered handler.\n".as_bytes();
        let mut output = Vec::new();
        interactive_login(
            &mut api(&server),
            "user",
            "pass",
            &token_path,
            &mut input,
            &mut output,
        )
        .await
        .unwrap();

        let output = String::from_utf8(output).unwrap();
        assert!(output.contains("redirectUrl=strongapp%3A%2F%2Fmfa-redirect"));
        let saved = token_store::load(&token_path).unwrap().unwrap();
        assert_eq!(saved.refresh_token.as_deref(), Some("login-refresh"));
        assert_eq!(saved.device_id.unwrap().len(), 12);
        fs::remove_file(&token_path).unwrap();
    }

    #[tokio::test]
    async fn interactive_login_without_mfa_saves_tokens_and_device_id() {
        let server = MockServer::start().await;
        mount(&server, "POST", "/auth/login", login_ok(), 1).await;

        let token_path = temp_path("no-mfa");
        let _ = fs::remove_file(&token_path);
        let mut output = Vec::new();
        interactive_login(
            &mut api(&server),
            "user",
            "pass",
            &token_path,
            &mut "".as_bytes(),
            &mut output,
        )
        .await
        .unwrap();

        let saved = token_store::load(&token_path).unwrap().unwrap();
        assert_eq!(saved.refresh_token.as_deref(), Some("login-refresh"));
        let device_id = saved.device_id.unwrap();
        let requests = server.received_requests().await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(body["deviceId"], device_id);
        fs::remove_file(&token_path).unwrap();
    }

    #[test]
    fn device_id_is_12_alphanumeric_chars() {
        let id = generate_device_id();
        assert_eq!(id.len(), 12);
        assert!(id.chars().all(|c| c.is_ascii_alphanumeric()));
    }
}
