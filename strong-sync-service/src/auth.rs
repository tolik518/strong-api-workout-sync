//! Authentication against the Strong backend.
//!
//! Strong requires an e-mailed MFA code for every password login. The Strong app completes it
//! by opening the MFA web page with `redirectUrl=strongapp://mfa-redirect`; after the code is
//! entered there, the page redirects to `strongapp://mfa-redirect?challenge=…&token=…` and the
//! app posts `{challenge, token}` to `auth/mfa/verify`.
//!
//! `strong-sync-service login` runs that flow once, interactively. Scheduled runs only refresh
//! the stored tokens and never fall back to a password login, which would e-mail a new code.

use crate::token_store::{self, AuthState};
use reqwest::Url;
use std::io::{BufRead, Write};
use std::path::Path;
use strong_api_lib::models::error::MfaRequiredError;
use strong_api_lib::strong_api::StrongApi;
use uuid::Uuid;

const MFA_REDIRECT: &str = "strongapp://mfa-redirect";
const MFA_PAGE: &str = "https://auth.strongapp.com/auth/mfa/";

/// Loads the stored tokens and refreshes them. Used by scheduled runs.
pub async fn refresh_stored_tokens(
    strong_api: &mut StrongApi,
    token_path: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut state = token_store::load(token_path)?.unwrap_or_default();
    let (Some(access_token), Some(refresh_token), Some(user_id)) = (
        state.access_token.clone(),
        state.refresh_token.clone(),
        state.user_id.clone(),
    ) else {
        return Err(format!(
            "No Strong tokens in {}. Run `strong-sync-service login` once to sign in (MFA).",
            token_path.display()
        )
        .into());
    };

    strong_api.access_token = Some(access_token);
    strong_api.refresh_token = Some(refresh_token);
    strong_api.user_id = Some(user_id);
    strong_api.device_id = state.device_id.clone();

    // Persist the key before sending, so a lost response is retried with the same key.
    let key = match &state.refresh_idempotency_key {
        Some(key) => key.clone(),
        None => {
            let key = Uuid::new_v4().to_string();
            state.refresh_idempotency_key = Some(key.clone());
            token_store::save(token_path, &state)?;
            key
        }
    };

    strong_api
        .refresh_with_idempotency_key(Some(&key))
        .await
        .map_err(|e| {
            format!(
                "Refreshing the Strong tokens failed: {e}. \
                 If this keeps happening, run `strong-sync-service login` again."
            )
        })?;

    store_api_tokens(&mut state, strong_api);
    token_store::save(token_path, &state)?;
    println!("Authenticated by refreshing stored tokens");
    Ok(())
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

    // Reuse the device id across logins, and save it before the request.
    let device_id = state
        .device_id
        .get_or_insert_with(generate_device_id)
        .clone();
    token_store::save(token_path, &state)?;
    strong_api.device_id = Some(device_id);

    if let Err(error) = strong_api.login(username, password).await {
        let Some(mfa) = error.downcast_ref::<MfaRequiredError>() else {
            return Err(error);
        };
        let challenge = mfa
            .challenge
            .clone()
            .ok_or("MFA response contained no challenge")?;
        let link = mfa_link(mfa.redirect_url.as_deref(), &challenge)?;

        writeln!(
            output,
            "\nStrong sent a verification code to your e-mail.\n\
             1. Open this link in a DESKTOP browser (not on the phone, the Strong app would use up the link):\n\n   {link}\n\n\
             2. Open the developer tools (F12), Network tab, enable \"Preserve log\".\n\
             3. Enter the code from the e-mail on the page.\n\
             4. The browser then fails to open a `{MFA_REDIRECT}?challenge=…&token=…` link.\n   \
             Copy that link (from the Network tab, the console or the address bar) and paste it here."
        )?;
        if let Some(expires_at) = &mfa.expires_at {
            writeln!(output, "   The challenge expires at {expires_at}.")?;
        }
        write!(output, "\n> ")?;
        output.flush()?;

        let mut line = String::new();
        input.read_line(&mut line)?;
        let (challenge, token) = parse_mfa_input(&line, &challenge)?;
        strong_api.mfa_verify(&challenge, &token).await?;
    }

    store_api_tokens(&mut state, strong_api);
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

/// The MFA page URL with `redirectUrl=strongapp://mfa-redirect`, as the Strong app opens it.
fn mfa_link(
    redirect_url: Option<&str>,
    challenge: &str,
) -> Result<Url, Box<dyn std::error::Error>> {
    let mut url = match redirect_url {
        Some(url) => Url::parse(url)?,
        None => Url::parse(MFA_PAGE)?.join(challenge)?,
    };
    url.query_pairs_mut()
        .append_pair("redirectUrl", MFA_REDIRECT);
    Ok(url)
}

/// Extracts `(challenge, token)` from pasted input: a `strongapp://mfa-redirect?…` link
/// (also inside a longer line, e.g. a console message) or a bare token.
fn parse_mfa_input(
    input: &str,
    default_challenge: &str,
) -> Result<(String, String), Box<dyn std::error::Error>> {
    let input = input.trim();
    let Some(start) = input.find(MFA_REDIRECT) else {
        if input.is_empty() || input.contains(char::is_whitespace) {
            return Err("Expected a strongapp://mfa-redirect link or a token".into());
        }
        return Ok((default_challenge.to_string(), input.to_string()));
    };

    let link: String = input[start..]
        .chars()
        .take_while(|c| !c.is_whitespace() && !matches!(c, '"' | '\'' | '<' | '>' | '`'))
        .collect();
    let url = Url::parse(&link)?;
    let mut challenge = None;
    let mut token = None;
    for (key, value) in url.query_pairs() {
        match key.as_ref() {
            "challenge" => challenge = Some(value.into_owned()),
            "token" => token = Some(value.into_owned()),
            _ => {}
        }
    }
    let token = token
        .filter(|t| !t.is_empty())
        .ok_or("The pasted link contains no token")?;
    let challenge = challenge
        .filter(|c| !c.is_empty())
        .unwrap_or_else(|| default_challenge.to_string());
    Ok((challenge, token))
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
    use std::fs;
    use wiremock::matchers::{body_json, header, header_exists, method, path};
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
            refresh_idempotency_key: None,
        }
    }

    fn api(server: &MockServer) -> StrongApi {
        StrongApi::new(Url::parse(&server.uri()).unwrap())
    }

    async fn never_password_login(server: &MockServer) {
        Mock::given(method("POST"))
            .and(path("/auth/login"))
            .respond_with(ResponseTemplate::new(500))
            .expect(0)
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn refresh_rotates_and_saves_tokens_without_password_login() {
        let server = MockServer::start().await;
        never_password_login(&server).await;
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
        let mut strong_api = api(&server);
        refresh_stored_tokens(&mut strong_api, &token_path)
            .await
            .unwrap();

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
    async fn failed_refresh_keeps_tokens_and_idempotency_key_for_retry() {
        let server = MockServer::start().await;
        never_password_login(&server).await;
        Mock::given(method("POST"))
            .and(path("/auth/login/refresh"))
            .respond_with(ResponseTemplate::new(500))
            .expect(2)
            .mount(&server)
            .await;

        let token_path = temp_path("refresh-retry");
        token_store::save(&token_path, &stored_state()).unwrap();

        let err = refresh_stored_tokens(&mut api(&server), &token_path)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("strong-sync-service login"));
        let after_first = token_store::load(&token_path).unwrap().unwrap();
        let key = after_first.refresh_idempotency_key.clone().unwrap();
        assert_eq!(after_first.refresh_token.as_deref(), Some("old-refresh"));

        refresh_stored_tokens(&mut api(&server), &token_path)
            .await
            .unwrap_err();
        let requests = server.received_requests().await.unwrap();
        for request in &requests {
            assert_eq!(
                request
                    .headers
                    .get("Idempotency-Key")
                    .unwrap()
                    .to_str()
                    .unwrap(),
                key
            );
        }
        fs::remove_file(&token_path).unwrap();
    }

    #[tokio::test]
    async fn missing_tokens_returns_error_without_any_request() {
        let server = MockServer::start().await;
        never_password_login(&server).await;
        let token_path = temp_path("missing");
        let _ = fs::remove_file(&token_path);

        let err = refresh_stored_tokens(&mut api(&server), &token_path)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("strong-sync-service login"));
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn interactive_login_completes_mfa_and_saves_tokens() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/auth/login"))
            .and(body_json(serde_json::json!({
                "usernameOrEmail": "user",
                "password": "pass",
                "deviceId": "Dev123456789"
            })))
            .respond_with(ResponseTemplate::new(403).set_body_json(serde_json::json!({
                "messageToUser": "A verification code has been sent to your email.",
                "redirectUrl": "https://auth.strongapp.com/auth/mfa/abc",
                "challenge": "abc",
                "expiresAt": "2026-12-04T12:00:00Z",
                "code": "MFA_REQUIRED",
                "description": "MFA required by policy"
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/auth/mfa/verify"))
            .and(body_json(
                serde_json::json!({"challenge": "abc", "token": "tok-1"}),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "accessToken": "mfa-access",
                "refreshToken": "mfa-refresh",
                "userId": "user-1"
            })))
            .expect(1)
            .mount(&server)
            .await;

        let token_path = temp_path("interactive");
        token_store::save(
            &token_path,
            &AuthState {
                device_id: Some("Dev123456789".into()),
                ..Default::default()
            },
        )
        .unwrap();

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
        assert!(output.contains(
            "https://auth.strongapp.com/auth/mfa/abc?redirectUrl=strongapp%3A%2F%2Fmfa-redirect"
        ));
        let saved = token_store::load(&token_path).unwrap().unwrap();
        assert_eq!(saved.access_token.as_deref(), Some("mfa-access"));
        assert_eq!(saved.refresh_token.as_deref(), Some("mfa-refresh"));
        assert_eq!(saved.user_id.as_deref(), Some("user-1"));
        assert_eq!(saved.device_id.as_deref(), Some("Dev123456789"));
        fs::remove_file(&token_path).unwrap();
    }

    #[tokio::test]
    async fn interactive_login_without_mfa_saves_tokens_and_device_id() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/auth/login"))
            .and(header("content-type", "application/json"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "accessToken": "a",
                "refreshToken": "r",
                "userId": "u"
            })))
            .expect(1)
            .mount(&server)
            .await;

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
        assert_eq!(saved.refresh_token.as_deref(), Some("r"));
        let device_id = saved.device_id.unwrap();
        assert_eq!(device_id.len(), 12);
        let requests = server.received_requests().await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(body["deviceId"], device_id);
        fs::remove_file(&token_path).unwrap();
    }

    #[test]
    fn parse_mfa_input_accepts_link_console_line_and_bare_token() {
        assert_eq!(
            parse_mfa_input("strongapp://mfa-redirect?challenge=c1&token=t1\n", "d").unwrap(),
            ("c1".to_string(), "t1".to_string())
        );
        assert_eq!(
            parse_mfa_input(
                "Failed to launch 'strongapp://mfa-redirect?token=t%2B2&challenge=c2' because",
                "d"
            )
            .unwrap(),
            ("c2".to_string(), "t+2".to_string())
        );
        assert_eq!(
            parse_mfa_input("strongapp://mfa-redirect?token=t3", "d").unwrap(),
            ("d".to_string(), "t3".to_string())
        );
        assert_eq!(
            parse_mfa_input("  bare-token \n", "d").unwrap(),
            ("d".to_string(), "bare-token".to_string())
        );
        assert!(parse_mfa_input("\n", "d").is_err());
        assert!(parse_mfa_input("strongapp://mfa-redirect?challenge=c", "d").is_err());
    }

    #[test]
    fn mfa_link_appends_encoded_redirect() {
        assert_eq!(
            mfa_link(None, "abc").unwrap().as_str(),
            "https://auth.strongapp.com/auth/mfa/abc?redirectUrl=strongapp%3A%2F%2Fmfa-redirect"
        );
    }

    #[test]
    fn device_id_is_12_alphanumeric_chars() {
        let id = generate_device_id();
        assert_eq!(id.len(), 12);
        assert!(id.chars().all(|c| c.is_ascii_alphanumeric()));
    }
}
