use crate::models::auth::LoginResponse;
use crate::models::error::error_from_response;
use crate::models::measurement::MeasurementsResponse;
use crate::models::workout::UserResponse;
use reqwest::{
    Client, Url,
    header::{HeaderMap, HeaderName, HeaderValue},
};
use serde_json::json;
use std::fmt;

#[derive(Debug)]
pub struct StrongApi {
    url: Url,
    headers: HeaderMap,
    client: Client,
    pub refresh_token: Option<String>,
    pub access_token: Option<String>,
    pub user_id: Option<String>,
    /// Stable per-installation id sent with `login` (the Strong app generates one per install).
    pub device_id: Option<String>,
}

#[derive(Debug)]
pub enum Includes {
    Log,
    Measurement,
    Tag,
    Widget,
    Template,
    Folder,
    MeasuredValue,
}

impl fmt::Display for Includes {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let value = match self {
            Includes::Log => "log",
            Includes::Measurement => "measurement",
            Includes::Tag => "tag",
            Includes::Widget => "widget",
            Includes::Template => "template",
            Includes::Folder => "folder",
            Includes::MeasuredValue => "measuredValue",
        };
        write!(f, "{}", value)
    }
}

impl StrongApi {
    /// Creates a new StrongApi instance with the provided backend URL.
    pub fn new(url: Url) -> Self {
        Self {
            url,
            headers: Self::default_headers(),
            client: Client::new(),
            refresh_token: None,
            access_token: None,
            user_id: None,
            device_id: None,
        }
    }

    /// Creates the default headers used for API requests.
    fn default_headers() -> HeaderMap {
        let mut headers = HeaderMap::with_capacity(5);
        headers.insert(
            HeaderName::from_static("user-agent"),
            HeaderValue::from_static("Strong Android"),
        );
        headers.insert(
            HeaderName::from_static("content-type"),
            HeaderValue::from_static("application/json"),
        );
        headers.insert(
            HeaderName::from_static("accept"),
            HeaderValue::from_static("application/json"),
        );
        headers.insert(
            HeaderName::from_static("x-client-build"),
            HeaderValue::from_static("600013"),
        );
        headers.insert(
            HeaderName::from_static("x-client-platform"),
            HeaderValue::from_static("android"),
        );
        headers
    }

    /// Logs in to the Strong backend using the provided username/e-mail and password.
    ///
    /// Sends `device_id` as `deviceId` if it is set, like the Strong app does.
    /// If the backend requires MFA, this returns a
    /// [`MfaRequiredError`](crate::models::error::MfaRequiredError); finish the login with
    /// [`mfa_verify`](Self::mfa_verify).
    pub async fn login(
        &mut self,
        username: &str,
        password: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let url = self
            .url
            .join("auth/login")
            .expect("joining auth/login has failed, check the base URL");
        let mut body = json!({
            "usernameOrEmail": username,
            "password": password
        });
        if let Some(device_id) = &self.device_id {
            body["deviceId"] = json!(device_id);
        }

        let parsed = self.post_auth(url, &body, None).await?;
        self.apply_login(parsed)
    }

    /// Completes an MFA login. `challenge` comes from the `MFA_REQUIRED` login response,
    /// `token` from the `strongapp://mfa-redirect?challenge=…&token=…` link that the
    /// MFA web page redirects to after the e-mailed code has been entered.
    pub async fn mfa_verify(
        &mut self,
        challenge: &str,
        token: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let url = self
            .url
            .join("auth/mfa/verify")
            .expect("joining auth/mfa/verify has failed, check the base URL");
        let body = json!({
            "challenge": challenge,
            "token": token
        });

        let parsed = self.post_auth(url, &body, None).await?;
        self.apply_login(parsed)
    }

    /// Refreshes the access token using tokens obtained during login.
    pub async fn refresh(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        self.refresh_with_idempotency_key(None).await
    }

    /// Refreshes the access token using tokens obtained during login.
    ///
    /// Like the Strong app, this sends no `Authorization` header (the access token is usually
    /// expired by now). Refresh tokens appear to be single-use: pass the same `idempotency_key`
    /// when retrying a refresh with the same refresh token, so a lost response can be replayed.
    pub async fn refresh_with_idempotency_key(
        &mut self,
        idempotency_key: Option<&str>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let url = self
            .url
            .join("auth/login/refresh")
            .expect("joining auth/login/refresh has failed, check the base URL");
        let access_token = self.access_token.as_ref().ok_or("Missing access token")?;
        let refresh_token = self.refresh_token.as_ref().ok_or("Missing refresh token")?;
        let body = json!({
            "accessToken": access_token,
            "refreshToken": refresh_token
        });

        let parsed = self.post_auth(url, &body, idempotency_key).await?;
        self.apply_refresh(parsed)
    }

    /// Refreshes the access token using tokens passed as parameters.
    #[cfg(feature = "full")]
    pub async fn refresh_by_tokens(
        &mut self,
        access_token: String,
        refresh_token: String,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let url = self
            .url
            .join("auth/login/refresh")
            .expect("joining auth/login/refresh has failed, check the base URL");
        let body = json!({
            "accessToken": access_token,
            "refreshToken": refresh_token,
        });

        let parsed = self.post_auth(url, &body, None).await?;
        self.apply_refresh(parsed)
    }

    /// Stores the tokens returned by `auth/login` or `auth/mfa/verify`.
    fn apply_login(&mut self, parsed: LoginResponse) -> Result<(), Box<dyn std::error::Error>> {
        let access_token = parsed
            .access_token
            .ok_or("Login response contained no access token")?;
        let user_id = parsed
            .user_id
            .ok_or("Login response contained no user id")?;

        self.access_token = Some(access_token);
        self.refresh_token = parsed.refresh_token;
        self.user_id = Some(user_id);
        Ok(())
    }

    /// Stores the tokens returned by `auth/login/refresh`.
    /// `user_id` is only overwritten if the response contains one.
    fn apply_refresh(&mut self, parsed: LoginResponse) -> Result<(), Box<dyn std::error::Error>> {
        let access_token = parsed
            .access_token
            .ok_or("Refresh response contained no access token")?;
        self.access_token = Some(access_token);
        if parsed.refresh_token.is_some() {
            self.refresh_token = parsed.refresh_token;
        }
        if parsed.user_id.is_some() {
            self.user_id = parsed.user_id;
        }
        Ok(())
    }

    /// POSTs to an unauthenticated auth endpoint and parses the `LoginResponse`.
    /// Non-2xx responses (e.g. HTTP 403 `MFA_REQUIRED`) are returned as errors.
    async fn post_auth(
        &self,
        url: Url,
        body: &serde_json::Value,
        idempotency_key: Option<&str>,
    ) -> Result<LoginResponse, Box<dyn std::error::Error>> {
        let mut request = self.client.post(url).headers(self.headers.clone());
        if let Some(key) = idempotency_key {
            request = request.header("Idempotency-Key", key);
        }
        let response = request.json(body).send().await?;

        let status = response.status();
        let response_text = response.text().await?;

        if !status.is_success() {
            return Err(error_from_response(status, &response_text));
        }

        Ok(serde_json::from_str(&response_text)?)
    }

    /// Gets the user data for the currently logged-in user.
    /// The `continuation` parameter is used to paginate the results.
    /// The `limit` parameter specifies the number of results to return.
    /// The `includes` parameter specifies which related entities to include in the response. See the `Includes` enum for possible values.
    pub async fn get_user(
        &self,
        continuation: &str,
        limit: i16,
        includes: Vec<Includes>,
    ) -> Result<UserResponse, Box<dyn std::error::Error>> {
        let user_id = self
            .user_id
            .as_ref()
            .ok_or("Missing user id. Use `login` before calling `get_user`")?;
        let mut url = self
            .url
            .join(&format!("api/users/{user_id}"))
            .expect("joining api/users/{user_id} has failed, check the base URL");

        {
            // Use query_pairs_mut to build the query string.
            let mut query_pairs = url.query_pairs_mut();
            query_pairs.append_pair("limit", &limit.to_string());
            query_pairs.append_pair("continuation", continuation);
            for include in includes {
                query_pairs.append_pair("include", &include.to_string());
            }
        }

        let response = self
            .client
            .get(url)
            .bearer_auth(self.access_token.as_ref().ok_or("Missing access token")?)
            .headers(self.headers.clone())
            .send()
            .await?;

        // Capture the status before consuming the response.
        let status = response.status();
        let response_text = response.text().await.expect("failed to read response body");

        if !status.is_success() {
            return Err(error_from_response(status, &response_text));
        }

        let parsed: UserResponse = serde_json::from_str(&response_text)?;
        Ok(parsed)
    }

    /// Measurements are exercises that are available in the Strong app.
    /// This function retrieves a list of measurements.
    /// The `page` parameter is used to paginate the results.
    /// Check the measurements.total and the length of measurements.embedded.measurements to determine if there are more pages.
    pub async fn get_measurements(
        &self,
        page: i8,
    ) -> Result<MeasurementsResponse, Box<dyn std::error::Error>> {
        let mut url = self
            .url
            .join("api/measurements")
            .expect("joining api/measurements has failed, check the base URL");

        {
            let mut query_pairs = url.query_pairs_mut();
            query_pairs.append_pair("page", &page.to_string());
        }

        let response = self
            .client
            .get(url)
            .headers(Self::default_headers())
            .send()
            .await?;
        let response_text = response.text().await.expect("failed to read response body");

        let response: MeasurementsResponse = serde_json::from_str(&response_text)?;

        Ok(response)
    }

    pub async fn get_logs_raw(&self) -> Result<String, Box<dyn std::error::Error>> {
        let user_id = self.user_id.as_ref().ok_or("Missing user id")?;
        let url = self
            .url
            .join(&format!("api/logs/{user_id}"))
            .expect("joining api/logs/{user_id} has failed, check the base URL");
        let response = self
            .client
            .get(url)
            .bearer_auth(self.access_token.as_ref().ok_or("Missing access token")?)
            .headers(self.headers.clone())
            .send()
            .await?;
        let response_text = response.text().await.expect("failed to read response body");

        Ok(response_text)
    }
}
