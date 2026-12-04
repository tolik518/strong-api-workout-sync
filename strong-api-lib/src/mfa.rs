//! Completing Strong's e-mail MFA without the Strong app.
//!
//! The app opens the MFA web page (`redirectUrl` from the `MFA_REQUIRED` login response) with
//! `?redirectUrl=strongapp://mfa-redirect`. The page is a plain HTML form; after the e-mailed
//! 6-digit code is posted, it redirects (via JavaScript) to
//! `strongapp://mfa-redirect?challenge=…&token=…`. `challenge` and `token` are then sent to
//! `auth/mfa/verify` ([`StrongApi::mfa_verify`]).

use crate::models::error::{HttpError, MfaRequiredError};
use crate::strong_api::StrongApi;
use reqwest::{Client, Url, redirect};

/// The redirect target the Strong app registers for completed MFA challenges.
pub const MFA_REDIRECT: &str = "strongapp://mfa-redirect";
const MFA_PAGE: &str = "https://auth.strongapp.com/auth/mfa/";
const BROWSER_USER_AGENT: &str = "Mozilla/5.0";

/// The MFA page for `mfa`, with `redirectUrl=strongapp://mfa-redirect` (as the Strong app opens it).
pub fn mfa_page_url(mfa: &MfaRequiredError) -> Result<Url, Box<dyn std::error::Error>> {
    let mut url = match (&mfa.redirect_url, &mfa.challenge) {
        (Some(url), _) => Url::parse(url)?,
        (None, Some(challenge)) => Url::parse(MFA_PAGE)?.join(challenge)?,
        (None, None) => {
            return Err("MFA response contained neither redirectUrl nor challenge".into());
        }
    };
    url.query_pairs_mut()
        .append_pair("redirectUrl", MFA_REDIRECT);
    Ok(url)
}

/// Extracts `(challenge, token)` from a `strongapp://mfa-redirect?challenge=…&token=…` link.
/// The link may be embedded in a longer text (e.g. a browser console message).
/// `challenge` is `None` if the link does not contain one.
pub fn parse_mfa_redirect(
    text: &str,
) -> Result<(Option<String>, String), Box<dyn std::error::Error>> {
    let start = text
        .find(MFA_REDIRECT)
        .ok_or("No strongapp://mfa-redirect link found")?;
    let link: String = text[start..]
        .chars()
        .take_while(|c| !c.is_whitespace() && !matches!(c, '"' | '\'' | '<' | '>' | '`'))
        .collect();
    let url = Url::parse(&html_decode(&link))?;

    let mut challenge = None;
    let mut token = None;
    for (key, value) in url.query_pairs() {
        match key.as_ref() {
            "challenge" if !value.is_empty() => challenge = Some(value.into_owned()),
            "token" if !value.is_empty() => token = Some(value.into_owned()),
            _ => {}
        }
    }
    Ok((challenge, token.ok_or("The MFA link contains no token")?))
}

impl StrongApi {
    /// Completes an `MFA_REQUIRED` login with the e-mailed 6-digit `code`:
    /// submits it on the MFA web page, then calls [`mfa_verify`](Self::mfa_verify).
    pub async fn complete_mfa_with_code(
        &mut self,
        mfa: &MfaRequiredError,
        code: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let (challenge, token) = submit_mfa_code(&mfa_page_url(mfa)?, code).await?;
        let challenge = challenge
            .or_else(|| mfa.challenge.clone())
            .ok_or("No MFA challenge available")?;
        self.mfa_verify(&challenge, &token).await
    }
}

/// Posts `code` on the MFA page at `page_url` like a browser would and returns
/// `(challenge, token)` from the `strongapp://mfa-redirect` link the page answers with.
pub async fn submit_mfa_code(
    page_url: &Url,
    code: &str,
) -> Result<(Option<String>, String), Box<dyn std::error::Error>> {
    let client = Client::builder()
        .cookie_store(true)
        .redirect(redirect::Policy::none())
        .user_agent(BROWSER_USER_AGENT)
        .build()?;

    let response = client.get(page_url.clone()).send().await?;
    let status = response.status();
    let page = response.text().await?;
    if !status.is_success() {
        return Err(Box::new(HttpError { status, body: page }));
    }

    let field = |name: &str| {
        hidden_input_value(&page, name)
            .ok_or_else(|| format!("MFA page has no `{name}` field; was the challenge expired?"))
    };
    let form = [
        ("Code", code.to_string()),
        ("ChallengeId", field("ChallengeId")?),
        ("RedirectUrl", field("RedirectUrl")?),
        (
            "__RequestVerificationToken",
            field("__RequestVerificationToken")?,
        ),
    ];

    let response = client.post(page_url.clone()).form(&form).send().await?;
    let status = response.status();
    let location = response
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|l| l.to_str().ok())
        .map(str::to_string);
    let body = response.text().await?;

    if let Some(location) = location.filter(|l| l.contains(MFA_REDIRECT)) {
        return parse_mfa_redirect(&location);
    }
    if let Some(redirect) = attribute_value(&body, "data-redirect") {
        return parse_mfa_redirect(&redirect);
    }
    if !status.is_success() && !status.is_redirection() {
        return Err(Box::new(HttpError { status, body }));
    }
    Err("The MFA page did not accept the code (wrong or expired code?)".into())
}

/// Value of the `value` attribute of the `<input>` with `name="{name}"`, HTML-decoded.
fn hidden_input_value(html: &str, name: &str) -> Option<String> {
    let name_attr = format!("name=\"{name}\"");
    let pos = html.find(&name_attr)?;
    let start = html[..pos].rfind('<')?;
    let end = pos + html[pos..].find('>')?;
    attribute_value(&html[start..end], "value")
}

/// Value of the first `{attribute}="…"` in `html`, HTML-decoded.
fn attribute_value(html: &str, attribute: &str) -> Option<String> {
    let needle = format!(" {attribute}=\"");
    let start = html.find(&needle)? + needle.len();
    let end = start + html[start..].find('"')?;
    Some(html_decode(&html[start..end]))
}

/// Decodes the HTML character references ASP.NET emits (`&amp;`, `&#x3A;`, `&#58;`, …).
fn html_decode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp..];
        let decoded = rest.find(';').and_then(|semi| {
            let entity = &rest[1..semi];
            let c = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ => entity
                    .strip_prefix("#x")
                    .or_else(|| entity.strip_prefix("#X"))
                    .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                    .or_else(|| entity.strip_prefix('#').and_then(|dec| dec.parse().ok()))
                    .and_then(char::from_u32),
            }?;
            Some((c, semi + 1))
        });
        match decoded {
            Some((c, len)) => {
                out.push(c);
                rest = &rest[len..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_decode_handles_named_hex_and_decimal_entities() {
        assert_eq!(
            html_decode("strongapp&#x3A;&#x2F;&#x2F;mfa-redirect?a=1&amp;b=2&#33; & x &bogus;"),
            "strongapp://mfa-redirect?a=1&b=2! & x &bogus;"
        );
    }

    #[test]
    fn hidden_input_value_finds_value_regardless_of_attribute_order() {
        let html = r#"<input id="ChallengeId" name="ChallengeId" type="hidden" value="c-1" />
            <input name="__RequestVerificationToken" type="hidden" value="af&#x2B;1" />
            <input value="strongapp&#x3A;&#x2F;&#x2F;mfa-redirect" name="RedirectUrl" type="hidden" />"#;
        assert_eq!(
            hidden_input_value(html, "ChallengeId").as_deref(),
            Some("c-1")
        );
        assert_eq!(
            hidden_input_value(html, "__RequestVerificationToken").as_deref(),
            Some("af+1")
        );
        assert_eq!(
            hidden_input_value(html, "RedirectUrl").as_deref(),
            Some("strongapp://mfa-redirect")
        );
        assert_eq!(hidden_input_value(html, "Missing"), None);
    }

    #[test]
    fn parse_mfa_redirect_handles_html_and_console_text() {
        assert_eq!(
            parse_mfa_redirect("strongapp://mfa-redirect?challenge=c1&amp;token=t1").unwrap(),
            (Some("c1".into()), "t1".into())
        );
        assert_eq!(
            parse_mfa_redirect("Failed to launch 'strongapp://mfa-redirect?token=t%2B2' because")
                .unwrap(),
            (None, "t+2".into())
        );
        assert!(parse_mfa_redirect("strongapp://mfa-redirect?challenge=c").is_err());
        assert!(parse_mfa_redirect("no link").is_err());
    }

    #[test]
    fn mfa_page_url_appends_encoded_redirect() {
        let mfa = MfaRequiredError {
            challenge: Some("abc".into()),
            message_to_user: None,
            redirect_url: None,
            expires_at: None,
        };
        assert_eq!(
            mfa_page_url(&mfa).unwrap().as_str(),
            "https://auth.strongapp.com/auth/mfa/abc?redirectUrl=strongapp%3A%2F%2Fmfa-redirect"
        );
    }
}
