use reqwest::Url;
use strong_api_lib::mfa::submit_mfa_code;
use strong_api_lib::models::error::MfaRequiredError;
use strong_api_lib::strong_api::StrongApi;
use wiremock::matchers::{body_string_contains, header_exists, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// Form page as served by auth.strongapp.com (trimmed).
fn form_page(challenge: &str) -> String {
    format!(
        r#"<form id="verifyForm" method="post">
<input id="codeInput" type="text" name="Code" required pattern="^[0-9]{{6}}$" maxlength="6" />
<input data-val="true" id="ChallengeId" name="ChallengeId" type="hidden" value="{challenge}" />
<input data-val="true" id="RedirectUrl" name="RedirectUrl" type="hidden" value="strongapp&#x3A;&#x2F;&#x2F;mfa-redirect" />
<button id="verifyBtn" class="btn" type="submit">Verify</button>
<input name="__RequestVerificationToken" type="hidden" value="antiforgery-1" /></form>"#
    )
}

fn success_page(challenge: &str, token: &str) -> String {
    format!(
        r#"<button id="returnBtn" data-redirect="strongapp://mfa-redirect?challenge={challenge}&amp;token={token}" onclick="openStrong(); return false;">Return to Strong</button>
<script>var openStrong = function () {{ window.location = document.getElementById("returnBtn").getAttribute("data-redirect"); }};</script>"#
    )
}

async fn mount_form(server: &MockServer, challenge: &str) {
    Mock::given(method("GET"))
        .and(path(format!("/auth/mfa/{challenge}")))
        .and(query_param("redirectUrl", "strongapp://mfa-redirect"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("set-cookie", ".AspNetCore.Antiforgery.x=cookie-1; path=/")
                .set_body_string(form_page(challenge)),
        )
        .expect(1)
        .mount(server)
        .await;
}

fn mfa_error(server: &MockServer, challenge: &str) -> MfaRequiredError {
    MfaRequiredError {
        challenge: Some(challenge.to_string()),
        message_to_user: None,
        redirect_url: Some(format!("{}/auth/mfa/{challenge}", server.uri())),
        expires_at: None,
    }
}

#[tokio::test]
async fn complete_mfa_with_code_submits_form_and_verifies() {
    let server = MockServer::start().await;
    mount_form(&server, "abc").await;
    Mock::given(method("POST"))
        .and(path("/auth/mfa/abc"))
        .and(header_exists("cookie"))
        .and(body_string_contains("Code=123456"))
        .and(body_string_contains("ChallengeId=abc"))
        .and(body_string_contains(
            "RedirectUrl=strongapp%3A%2F%2Fmfa-redirect",
        ))
        .and(body_string_contains(
            "__RequestVerificationToken=antiforgery-1",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_string(success_page("abc", "tok-1")))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/auth/mfa/verify"))
        .and(wiremock::matchers::body_json(
            serde_json::json!({"challenge": "abc", "token": "tok-1"}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "accessToken": "a", "refreshToken": "r", "userId": "u"
        })))
        .expect(1)
        .mount(&server)
        .await;

    let mut api = StrongApi::new(Url::parse(&server.uri()).unwrap());
    api.complete_mfa_with_code(&mfa_error(&server, "abc"), "123456")
        .await
        .unwrap();
    assert_eq!(api.refresh_token.as_deref(), Some("r"));
    assert_eq!(api.user_id.as_deref(), Some("u"));
}

#[tokio::test]
async fn submit_mfa_code_reads_location_redirect() {
    let server = MockServer::start().await;
    mount_form(&server, "abc").await;
    Mock::given(method("POST"))
        .and(path("/auth/mfa/abc"))
        .respond_with(ResponseTemplate::new(302).insert_header(
            "location",
            "strongapp://mfa-redirect?challenge=abc&token=tok-2",
        ))
        .mount(&server)
        .await;

    let url = Url::parse(&format!(
        "{}/auth/mfa/abc?redirectUrl=strongapp%3A%2F%2Fmfa-redirect",
        server.uri()
    ))
    .unwrap();
    assert_eq!(
        submit_mfa_code(&url, "123456").await.unwrap(),
        (Some("abc".to_string()), "tok-2".to_string())
    );
}

#[tokio::test]
async fn wrong_code_returns_error() {
    let server = MockServer::start().await;
    mount_form(&server, "abc").await;
    Mock::given(method("POST"))
        .and(path("/auth/mfa/abc"))
        .respond_with(ResponseTemplate::new(200).set_body_string(form_page("abc")))
        .mount(&server)
        .await;

    let mut api = StrongApi::new(Url::parse(&server.uri()).unwrap());
    let err = api
        .complete_mfa_with_code(&mfa_error(&server, "abc"), "000000")
        .await
        .unwrap_err();
    assert!(err.to_string().contains("did not accept the code"));
    assert!(api.access_token.is_none());
}

#[tokio::test]
async fn expired_challenge_page_returns_error() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/auth/mfa/abc"))
        .respond_with(ResponseTemplate::new(200).set_body_string("<h1>Challenge expired</h1>"))
        .mount(&server)
        .await;

    let mut api = StrongApi::new(Url::parse(&server.uri()).unwrap());
    let err = api
        .complete_mfa_with_code(&mfa_error(&server, "abc"), "123456")
        .await
        .unwrap_err();
    assert!(err.to_string().contains("ChallengeId"));
}
