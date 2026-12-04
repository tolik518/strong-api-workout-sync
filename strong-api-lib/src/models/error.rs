use reqwest::StatusCode;
use serde::Deserialize;
use std::fmt;

#[derive(Debug, Deserialize)]
pub struct ApiErrorResponse {
    pub code: String,
    pub description: String,
}

impl fmt::Display for ApiErrorResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.description)
    }
}

impl std::error::Error for ApiErrorResponse {}

/// Returned by `auth/login` (HTTP 403, `code: "MFA_REQUIRED"`) when the Strong backend
/// requires an e-mailed verification code before it hands out tokens.
/// Every such response triggers a new e-mail to the account owner.
#[derive(Debug, Clone, Deserialize)]
pub struct MfaRequiredError {
    pub challenge: Option<String>,
    #[serde(rename = "messageToUser")]
    pub message_to_user: Option<String>,
    #[serde(rename = "redirectUrl")]
    pub redirect_url: Option<String>,
    #[serde(rename = "expiresAt")]
    pub expires_at: Option<String>,
}

impl fmt::Display for MfaRequiredError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "MFA_REQUIRED: Strong requires an e-mailed verification code for password login"
        )?;
        if let Some(challenge) = &self.challenge {
            write!(f, " (challenge {challenge})")?;
        }
        Ok(())
    }
}

impl std::error::Error for MfaRequiredError {}

/// Non-2xx response whose body is not a recognised Strong error object.
#[derive(Debug)]
pub struct HttpError {
    pub status: StatusCode,
    pub body: String,
}

impl fmt::Display for HttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "HTTP {}: {}", self.status, self.body)
    }
}

impl std::error::Error for HttpError {}

/// Builds the most specific error available for a non-2xx response.
pub(crate) fn error_from_response(status: StatusCode, body: &str) -> Box<dyn std::error::Error> {
    if let Ok(api_error) = serde_json::from_str::<ApiErrorResponse>(body) {
        if api_error.code == "MFA_REQUIRED"
            && let Ok(mfa) = serde_json::from_str::<MfaRequiredError>(body)
        {
            return Box::new(mfa);
        }
        return Box::new(api_error);
    }
    Box::new(HttpError {
        status,
        body: body.to_string(),
    })
}
