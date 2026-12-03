mod codex;
mod droid;
use super::config::Config;
use super::keychain::{CredentialStore, OsCredentialStore};
use crate::ui::i18n::L10nKey;
use gpui::http_client::{AsyncBody, HttpClient, HttpRequestExt as _, RedirectPolicy, Request};
use serde_json::Value;
use smol::io::AsyncReadExt as _;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Provider {
    Codex,
    Droid,
}

pub(crate) const PROVIDERS: [Provider; 2] = [Provider::Codex, Provider::Droid];
static REVISIONS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

impl Provider {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::Droid => "Droid",
        }
    }
    pub(crate) fn visible(self, cfg: &Config) -> bool {
        match self {
            Self::Codex => cfg.show_codex_quota,
            Self::Droid => cfg.show_droid_quota,
        }
    }
    pub(crate) fn set_visible(self, cfg: &mut Config, on: bool) {
        match self {
            Self::Codex => cfg.show_codex_quota = on,
            Self::Droid => cfg.show_droid_quota = on,
        }
    }
    pub(crate) fn revision(self) -> u64 {
        REVISIONS[self as usize].load(Ordering::Acquire)
    }

    fn account(self) -> Result<String, L10nKey> {
        let dir = super::config::config_dir_path().ok_or(L10nKey::SettingsAiConfigDirError)?;
        Ok(format!("{}:{}", self.name(), dir.display()))
    }

    fn store(self, token: Option<&str>) -> Result<(), L10nKey> {
        let account = self.account()?;
        match token {
            Some(secret) => OsCredentialStore.set("tty7-agent-quota", &account, secret),
            None => OsCredentialStore.delete("tty7-agent-quota", &account),
        }
        .map_err(|_| L10nKey::AiCredentialError)?;

        Ok(())
    }
    async fn stored(self) -> Result<Option<String>, L10nKey> {
        smol::unblock(move || {
            OsCredentialStore
                .get("tty7-agent-quota", &self.account()?)
                .map_err(|_| L10nKey::AiCredentialError)
        })
        .await
    }
    pub(crate) async fn fetch(self, http: Arc<dyn HttpClient>) -> Result<Balance, L10nKey> {
        if self == Self::Droid {
            return droid::balance(http).await;
        }
        match within(20, codex::balance()).await {
            Ok(balance) => Ok(balance),
            Err(error) => match self.stored().await? {
                Some(legacy) => self.fetch_with_token(http, &legacy).await,
                None => Err(error),
            },
        }
    }
    pub(crate) async fn disconnect(self) -> Result<(), L10nKey> {
        if self == Self::Codex {
            within(20, codex::disconnect()).await?;
            smol::unblock(move || self.store(None)).await?;
        } else {
            droid::disconnect().await?;
        }
        self.changed();
        Ok(())
    }
    fn changed(self) {
        REVISIONS[self as usize].fetch_add(1, Ordering::Release);
    }
    async fn fetch_with_token(
        self,
        http: Arc<dyn HttpClient>,
        token: &str,
    ) -> Result<Balance, L10nKey> {
        let url = match self {
            Self::Codex => "https://chatgpt.com/backend-api/wham/usage",
            Self::Droid => "https://api.factory.ai/api/billing/limits",
        };
        let request = Request::get(url)
            .header("Authorization", format!("Bearer {token}"))
            .header("Accept", "application/json")
            .follow_redirects(RedirectPolicy::NoFollow)
            .body(AsyncBody::empty())
            .map_err(|_| L10nKey::QuotaRejected)?;
        smol::future::race(
            async {
                let mut response = http
                    .send(request)
                    .await
                    .map_err(|_| L10nKey::AiNetworkError)?;
                if !response.status().is_success() {
                    return Err(match response.status().as_u16() {
                        401 | 403 => L10nKey::QuotaRejected,
                        _ => L10nKey::QuotaNoData,
                    });
                }
                const MAX: u64 = 128 * 1024;
                let mut data = Vec::new();
                response
                    .body_mut()
                    .take(MAX + 1)
                    .read_to_end(&mut data)
                    .await
                    .map_err(|_| L10nKey::AiNetworkError)?;
                if data.len() as u64 > MAX {
                    return Err(L10nKey::QuotaNoData);
                }
                self.balance(&serde_json::from_slice(&data).map_err(|_| L10nKey::QuotaNoData)?)
                    .ok_or(L10nKey::QuotaNoData)
            },
            async {
                smol::Timer::after(Duration::from_secs(15)).await;
                Err(L10nKey::AiNetworkError)
            },
        )
        .await
    }

    fn balance(self, data: &Value) -> Option<Balance> {
        let mut rows = Vec::new();
        match self {
            Self::Codex => {
                let limits = data.get("rate_limit")?;
                for (key, fallback) in [
                    ("primary_window", Period::Primary),
                    ("secondary_window", Period::Secondary),
                ] {
                    let Some(window) = limits.get(key).filter(|w| w.is_object()) else {
                        continue;
                    };
                    let period = window["limit_window_seconds"]
                        .as_u64()
                        .filter(|s| *s > 0)
                        .map(Period::Seconds)
                        .unwrap_or(fallback);
                    if let Some(remaining) = remaining(&window["used_percent"]) {
                        rows.push(QuotaWindow {
                            period,
                            remaining,
                            reset: window["reset_at"].as_i64(),
                            pool: None,
                        });
                    }
                }
            }
            Self::Droid => {
                use time::{OffsetDateTime, format_description::well_known::Rfc3339};
                for (group, pool) in [("standard", None), ("core", Some("Core"))] {
                    for (key, period) in [
                        ("fiveHour", Period::Seconds(18000)),
                        ("weekly", Period::Seconds(604800)),
                        ("monthly", Period::Monthly),
                    ] {
                        let window = &data["limits"][group][key];
                        if !window.is_object() {
                            continue;
                        }
                        let end = window["windowEnd"]
                            .as_str()
                            .and_then(|s| OffsetDateTime::parse(s, &Rfc3339).ok());
                        let inactive = window.get("windowEnd") == Some(&Value::Null)
                            || end.is_some_and(|t| t <= OffsetDateTime::now_utc());
                        let available = if window["unlimited"] == true {
                            Remaining::Unlimited
                        } else if inactive {
                            Remaining::Percent(100)
                        } else if let Some(n) = remaining(&window["usedPercent"]) {
                            n
                        } else {
                            continue;
                        };
                        rows.push(QuotaWindow {
                            period,
                            remaining: available,
                            reset: end
                                .filter(|_| !inactive && available != Remaining::Unlimited)
                                .map(|d| d.unix_timestamp()),
                            pool: pool.map(str::to_owned),
                        });
                    }
                }
            }
        }
        (!rows.is_empty()).then_some(rows)
    }
}

async fn within<T>(
    seconds: u64,
    work: impl std::future::Future<Output = Result<T, L10nKey>>,
) -> Result<T, L10nKey> {
    smol::future::race(work, async move {
        smol::Timer::after(Duration::from_secs(seconds)).await;
        Err(L10nKey::QuotaTimedOut)
    })
    .await
}

pub(crate) struct BrowserLogin {
    pub url: String,
    flow: Flow,
}
enum Flow {
    Codex(codex::Login),
    Droid(droid::Grant),
}
impl BrowserLogin {
    pub(crate) fn user_code(&self) -> Option<&str> {
        match &self.flow {
            Flow::Codex(_) => None,
            Flow::Droid(grant) => Some(&grant.user_code),
        }
    }
    pub(crate) async fn begin(provider: Provider, http: &dyn HttpClient) -> Result<Self, L10nKey> {
        let (url, flow) = match provider {
            Provider::Codex => {
                let (url, pending) = within(20, codex::Login::begin()).await?;
                (url, Flow::Codex(pending))
            }
            Provider::Droid => {
                let (url, pending) = droid::Grant::begin(http).await?;
                (url, Flow::Droid(pending))
            }
        };
        let parsed = url::Url::parse(&url).map_err(|_| L10nKey::QuotaRejected)?;
        let host = match provider {
            Provider::Codex => "auth.openai.com",
            Provider::Droid => "auth.factory.ai",
        };
        if parsed.origin().ascii_serialization() != format!("https://{host}")
            || !parsed.username().is_empty()
            || parsed.password().is_some()
        {
            return Err(L10nKey::QuotaRejected);
        }
        Ok(Self { url, flow })
    }
    pub(crate) async fn finish(self, http: &dyn HttpClient) -> Result<(), L10nKey> {
        let provider = match self.flow {
            Flow::Codex(login) => {
                within(600, login.finish()).await?;
                Provider::Codex
            }
            Flow::Droid(grant) => {
                grant.finish(http).await?;
                Provider::Droid
            }
        };
        provider.changed();
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Remaining {
    Percent(u8),
    Unlimited,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Period {
    Seconds(u64),
    Monthly,
    Primary,
    Secondary,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct QuotaWindow {
    pub period: Period,
    pub remaining: Remaining,
    pub reset: Option<i64>,
    pub pool: Option<String>,
}

pub(crate) type Balance = Vec<QuotaWindow>;

fn remaining(value: &Value) -> Option<Remaining> {
    let used = value.as_f64()?;
    (0.0..=100.0)
        .contains(&used)
        .then(|| Remaining::Percent((100.0 - used).round() as u8))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn preserves_each_reported_window_and_reset() {
        let data = json!({"rate_limit":{
            "primary_window":{"limit_window_seconds":18000,"used_percent":10,"reset_at":1900000000},
            "secondary_window":{"limit_window_seconds":604800,"used_percent":92}
        }});
        let rows = Provider::Codex.balance(&data).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(
            (rows[0].period, rows[0].remaining, rows[0].reset),
            (
                Period::Seconds(18000),
                Remaining::Percent(90),
                Some(1900000000)
            )
        );
        assert_eq!(
            (rows[1].period, rows[1].remaining),
            (Period::Seconds(604800), Remaining::Percent(8))
        );
        let droid = json!({"limits":{"standard":{
            "fiveHour":{"unlimited":true},"weekly":{"usedPercent":100},
            "monthly":{"windowEnd":"2000-01-01T00:00:00Z","usedPercent":100}
        },"core":{"monthly":{"usedPercent":3}}}});
        let rows = Provider::Droid.balance(&droid).unwrap();
        assert_eq!(
            rows.iter().map(|r| r.remaining).collect::<Vec<_>>(),
            [
                Remaining::Unlimited,
                Remaining::Percent(0),
                Remaining::Percent(100),
                Remaining::Percent(97)
            ]
        );
        assert_eq!(rows[2].period, Period::Monthly);
        assert_eq!(rows[3].pool.as_deref(), Some("Core"));
        assert!(Provider::Codex.balance(&json!({})).is_none());
    }

    #[test]
    fn rejected_subscription_token() {
        use gpui::http_client::{FakeHttpClient, Response};
        for (provider, host) in [
            (Provider::Codex, "chatgpt.com"),
            (Provider::Droid, "api.factory.ai"),
        ] {
            let http = FakeHttpClient::create(move |request| async move {
                assert_eq!(request.uri().host(), Some(host));
                assert_eq!(request.headers()["Authorization"], "Bearer test");
                Ok(Response::builder().status(401).body(AsyncBody::empty())?)
            });
            assert_eq!(
                smol::block_on(provider.fetch_with_token(http, "test")),
                Err(L10nKey::QuotaRejected)
            );
        }
    }
}
