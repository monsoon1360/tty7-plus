//! Factory uses the WorkOS public-client device grant for browser authorization.
use super::{Balance, Provider, within};
use crate::ui::i18n::L10nKey;
use gpui::http_client::{AsyncBody, HttpClient, HttpRequestExt, RedirectPolicy, Request};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use smol::io::AsyncReadExt;
use std::{sync::Arc, time::Duration};

const CLIENT: &str = "client_01HNM792M5G5G1A2THWPXKFMXB";
const DEVICE: &str = "https://api.workos.com/user_management/authorize/device";
const ORGANIZATIONS: &str = "https://api.factory.ai/api/cli/org";
const TOKEN: &str = "https://api.workos.com/user_management/authenticate";
// WorkOS rotates refresh tokens. Serialize refresh, account replacement and removal.
static SESSION: smol::lock::Mutex<()> = smol::lock::Mutex::new(());

async fn post(
    http: &dyn HttpClient,
    url: &str,
    params: &[(&str, &str)],
) -> Result<(u16, Value), L10nKey> {
    let body = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("client_id", CLIENT)
        .extend_pairs(params.iter().copied())
        .finish();
    let req = Request::post(url)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .follow_redirects(RedirectPolicy::NoFollow)
        .body(AsyncBody::from(body.into_bytes()))
        .map_err(|_| L10nKey::QuotaNoData)?;
    send_json(http, req).await
}

async fn send_json(
    http: &dyn HttpClient,
    req: Request<AsyncBody>,
) -> Result<(u16, Value), L10nKey> {
    within(20, async {
        let mut res = http.send(req).await.map_err(|_| L10nKey::AiNetworkError)?;
        let mut data = Vec::new();
        res.body_mut()
            .take(65537)
            .read_to_end(&mut data)
            .await
            .map_err(|_| L10nKey::AiNetworkError)?;
        if data.len() > 65536 {
            return Err(L10nKey::QuotaNoData);
        }
        Ok((
            res.status().as_u16(),
            serde_json::from_slice(&data).map_err(|_| L10nKey::QuotaNoData)?,
        ))
    })
    .await
}

#[derive(Serialize, Deserialize)]
struct Tokens {
    access_token: String,
    refresh_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    organization_id: Option<String>,
}
impl Tokens {
    async fn save(response: Value, organization: Option<&str>) -> Result<Self, L10nKey> {
        let mut tokens: Self =
            serde_json::from_value(response).map_err(|_| L10nKey::QuotaRejected)?;
        if tokens.access_token.is_empty() || tokens.refresh_token.is_empty() {
            return Err(L10nKey::QuotaRejected);
        }
        if let Some(org) = organization {
            tokens.organization_id = Some(org.to_owned());
        }
        let json = serde_json::to_string(&tokens).map_err(|_| L10nKey::QuotaNoData)?;
        smol::unblock(move || Provider::Droid.store(Some(&json))).await?;
        Ok(tokens)
    }

    async fn refresh(
        &self,
        http: &dyn HttpClient,
        organization: Option<&str>,
    ) -> Result<Self, L10nKey> {
        let mut params = vec![
            ("grant_type", "refresh_token"),
            ("refresh_token", self.refresh_token.as_str()),
        ];
        if let Some(org) = organization {
            params.push(("organization_id", org));
        }
        let (status, response) = post(http, TOKEN, &params).await?;
        if !(200..300).contains(&status) {
            return Err(if status >= 500 || status == 429 {
                L10nKey::AiNetworkError
            } else {
                L10nKey::QuotaRejected
            });
        }
        Self::save(response, organization).await
    }

    async fn membership(&self, http: &dyn HttpClient) -> Result<String, L10nKey> {
        let req = Request::get(ORGANIZATIONS)
            .header("Authorization", format!("Bearer {}", self.access_token))
            .header("Accept", "application/json")
            .follow_redirects(RedirectPolicy::NoFollow)
            .body(AsyncBody::empty())
            .map_err(|_| L10nKey::QuotaRejected)?;
        let (status, response) = send_json(http, req).await?;
        match status {
            // Factory CLI selects the first membership returned by this endpoint.
            200 => response["workosOrgIds"]
                .as_array()
                .ok_or(L10nKey::QuotaNoData)?
                .iter()
                .filter_map(Value::as_str)
                .find(|id| !id.is_empty())
                .map(str::to_owned)
                .ok_or(L10nKey::QuotaNoOrganization),
            401 | 403 => Err(L10nKey::QuotaRejected),
            _ => Err(L10nKey::AiNetworkError),
        }
    }

    async fn renew_for_billing(mut self, http: &dyn HttpClient) -> Result<Self, L10nKey> {
        if self.organization_id.is_none() {
            self.organization_id = Some(match self.membership(http).await {
                Ok(org) => org,
                Err(L10nKey::QuotaRejected) => {
                    // The previous login may predate organization selection and already
                    // be expired. Persist the rotated pair before the next network call.
                    self = self.refresh(http, None).await?;
                    if self.organization_id.is_some() {
                        return Ok(self);
                    }
                    self.membership(http).await?
                }
                Err(err) => return Err(err),
            });
        }
        self.refresh(http, self.organization_id.as_deref()).await
    }
}

#[derive(Deserialize)]
pub(super) struct Grant {
    pub(super) user_code: String,
    device_code: String,
    expires_in: u64,
    interval: u64,
}
impl Grant {
    pub(super) async fn begin(http: &dyn HttpClient) -> Result<(String, Self), L10nKey> {
        let (status, response) = post(http, DEVICE, &[]).await?;
        if !(200..300).contains(&status) {
            return Err(L10nKey::QuotaNoData);
        }
        let url = response["verification_uri_complete"]
            .as_str()
            .ok_or(L10nKey::QuotaNoData)?
            .to_owned();
        let grant = serde_json::from_value(response).map_err(|_| L10nKey::QuotaNoData)?;
        Ok((url, grant))
    }
    pub(super) async fn finish(self, http: &dyn HttpClient) -> Result<(), L10nKey> {
        within(self.expires_in.min(900), async {
            let mut interval = self.interval.clamp(1, 60);
            loop {
                smol::Timer::after(Duration::from_secs(interval)).await;
                let (status, response) = post(
                    http,
                    TOKEN,
                    &[
                        ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                        ("device_code", &self.device_code),
                    ],
                )
                .await?;
                if (200..300).contains(&status) {
                    let _guard = SESSION.lock().await;
                    Tokens::save(response, None).await?;
                    return Ok(());
                }
                match response["error"].as_str() {
                    Some("authorization_pending") => {}
                    Some("slow_down") => interval = (interval + 5).min(60),
                    _ => return Err(L10nKey::QuotaRejected),
                }
            }
        })
        .await
    }
}

pub(super) async fn balance(http: Arc<dyn HttpClient>) -> Result<Balance, L10nKey> {
    let _guard = SESSION.lock().await;
    let stored = Provider::Droid
        .stored()
        .await?
        .ok_or(L10nKey::QuotaLoginNeeded)?;
    // Older releases stored one manually supplied access token.
    let Ok(session) = serde_json::from_str::<Tokens>(&stored) else {
        return Provider::Droid.fetch_with_token(http, &stored).await;
    };
    match Provider::Droid
        .fetch_with_token(http.clone(), &session.access_token)
        .await
    {
        Err(L10nKey::QuotaRejected) => {
            let renewed = session.renew_for_billing(http.as_ref()).await?;
            Provider::Droid
                .fetch_with_token(http, &renewed.access_token)
                .await
        }
        result => result,
    }
}
pub(super) async fn disconnect() -> Result<(), L10nKey> {
    let _guard = SESSION.lock().await;
    smol::unblock(|| Provider::Droid.store(None)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::agent_quota::BrowserLogin;
    use gpui::http_client::{FakeHttpClient, Response};

    #[test]
    fn legacy_login_resolves_membership_before_refresh() {
        let http = FakeHttpClient::create(|mut req| async move {
            if req.uri() == ORGANIZATIONS {
                assert_eq!(req.headers()["Authorization"], "Bearer access");
                return Ok(Response::builder().status(200).body(AsyncBody::from(
                    br#"{"workosOrgIds":["org_first","org_second"]}"#.to_vec(),
                ))?);
            }
            assert_eq!(req.uri(), TOKEN);
            let mut body = String::new();
            req.body_mut().read_to_string(&mut body).await?;
            assert!(
                url::form_urlencoded::parse(body.as_bytes())
                    .any(|(k, v)| k == "organization_id" && v == "org_first")
            );
            Ok(Response::builder()
                .status(400)
                .body(AsyncBody::from(b"{}".to_vec()))?)
        });
        let session: Tokens =
            serde_json::from_str(r#"{"access_token":"access","refresh_token":"refresh"}"#).unwrap();
        assert!(matches!(
            smol::block_on(session.renew_for_billing(http.as_ref())),
            Err(L10nKey::QuotaRejected)
        ));
    }

    #[test]
    fn browser_login_displays_only_the_user_code_and_expires() {
        let http = FakeHttpClient::create(|req| async move {
            assert_eq!(req.uri(), DEVICE);
            let reply = serde_json::json!({"user_code":"ABCD","device_code":"private","interval":5,"expires_in":0,
                "verification_uri_complete":"https://auth.factory.ai/device?user_code=ABCD"});
            Ok(Response::builder()
                .status(200)
                .body(AsyncBody::from(reply.to_string().into_bytes()))?)
        });
        smol::block_on(async {
            let login = BrowserLogin::begin(Provider::Droid, http.as_ref())
                .await
                .unwrap();
            assert_eq!(login.user_code(), Some("ABCD"));
            assert_eq!(
                login.finish(http.as_ref()).await,
                Err(L10nKey::QuotaTimedOut)
            );
        });
    }
    #[test]
    fn rejects_an_unexpected_browser_destination() {
        let http = FakeHttpClient::create(|_| async move {
            let reply = serde_json::json!({"user_code":"ABCD","device_code":"private","interval":5,"expires_in":300,
                "verification_uri_complete":"https://auth.factory.ai.example.org/device"});
            Ok(Response::builder()
                .status(200)
                .body(AsyncBody::from(reply.to_string().into_bytes()))?)
        });
        assert!(matches!(
            smol::block_on(BrowserLogin::begin(Provider::Droid, http.as_ref())),
            Err(L10nKey::QuotaRejected)
        ));
    }
}
