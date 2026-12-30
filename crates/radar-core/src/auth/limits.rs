use super::Auth;
use anyhow::{Result, ensure};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

pub(crate) const FIVE_HOUR_SECONDS: u64 = 18_000;
pub(crate) const WEEKLY_SECONDS: u64 = 604_800;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Window {
    pub remaining: u8,
    pub resets_at: Option<u64>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountLimits {
    pub plan_type: Option<String>,
    pub five_hour: Option<Window>,
    pub weekly: Option<Window>,
}

impl AccountLimits {
    pub fn has_windows(&self) -> bool {
        self.five_hour.is_some() || self.weekly.is_some()
    }
}

#[derive(Deserialize)]
struct Usage {
    plan_type: Option<String>,
    rate_limit: Option<Windows>,
}
#[derive(Deserialize)]
struct Windows {
    primary_window: Option<WireWindow>,
    secondary_window: Option<WireWindow>,
}
#[derive(Deserialize)]
struct WireWindow {
    used_percent: u8,
    limit_window_seconds: u64,
    reset_at: Option<u64>,
}

impl Usage {
    fn limits(self) -> Result<AccountLimits> {
        let mut limits = AccountLimits {
            plan_type: self.plan_type,
            ..AccountLimits::default()
        };
        if let Some(windows) = self.rate_limit {
            for window in [windows.primary_window, windows.secondary_window]
                .into_iter()
                .flatten()
            {
                let slot = match window.limit_window_seconds {
                    FIVE_HOUR_SECONDS => &mut limits.five_hour,
                    WEEKLY_SECONDS => &mut limits.weekly,
                    _ => continue,
                };
                ensure!(window.used_percent <= 100, "Invalid used percentage");
                *slot = Some(Window {
                    remaining: 100 - window.used_percent,
                    resets_at: window.reset_at,
                });
            }
        }
        Ok(limits)
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct ResetCredit {
    pub id: String,
    pub title: Option<String>,
    pub expires_at: Option<DateTime<Utc>>,
    status: String,
}

impl ResetCredit {
    pub fn redeemed(&self) -> bool {
        self.status == "redeemed"
    }

    pub fn available_at(&self, now: DateTime<Utc>) -> bool {
        self.status == "available" && self.expires_at.is_none_or(|expiry| expiry > now)
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct ResetCredits {
    credits: Vec<ResetCredit>,
}

impl ResetCredits {
    pub fn get(&self, id: &str) -> Option<&ResetCredit> {
        self.credits.iter().find(|c| c.id == id)
    }

    pub fn into_available(mut self) -> Vec<ResetCredit> {
        let now = Utc::now();
        self.credits.retain(|credit| credit.available_at(now));
        self.credits
            .sort_by_key(|credit| (credit.expires_at.is_none(), credit.expires_at));
        self.credits
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResetOutcome {
    Reset,
    AlreadyRedeemed,
    NothingToReset,
    NoCredit,
}

impl Auth {
    pub async fn account_limits(self: &Arc<Self>) -> Result<AccountLimits> {
        self.account_request(|| self.client.get(format!("{}/usage", self.wham)))
            .await?
            .json::<Usage>()
            .await?
            .limits()
    }

    pub async fn reset_credits(self: &Arc<Self>) -> Result<ResetCredits> {
        Ok(self
            .account_request(|| {
                self.client
                    .get(format!("{}/rate-limit-reset-credits", self.wham))
            })
            .await?
            .json()
            .await?)
    }

    pub async fn use_reset(
        self: &Arc<Self>,
        credit_id: &str,
        request_id: &str,
    ) -> Result<ResetOutcome> {
        #[derive(Deserialize)]
        struct Outcome {
            code: ResetOutcome,
        }
        Ok(self
            .account_request(|| {
                self.client
                    .post(format!("{}/rate-limit-reset-credits/consume", self.wham))
                    .json(&serde_json::json!({
                        "credit_id": credit_id,
                        "redeem_request_id": request_id,
                    }))
            })
            .await?
            .json::<Outcome>()
            .await?
            .code)
    }

    async fn account_request(
        self: &Arc<Self>,
        request: impl Fn() -> reqwest::RequestBuilder,
    ) -> Result<reqwest::Response> {
        let (response, credentials) = self.chatgpt_request(request).await?;
        let status = response.status();
        if !status.is_success() {
            let bytes = response.bytes().await?;
            anyhow::bail!(
                "Account request failed ({status}): {}",
                credentials.service_error(&bytes)
            );
        }
        Ok(response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        auth::Credentials,
        store::{Store, now},
        test_support::{authenticated_store, header, server},
    };

    #[tokio::test]
    async fn account_usage_refreshes_rejected_login_and_maps_windows_by_duration() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(temp.path().into()).unwrap();
        store
            .write(
                "auth.json",
                &Credentials {
                    access_token: "old".into(),
                    refresh_token: "refresh".into(),
                    account_id: Some("workspace".into()),
                    email: None,
                    expires_at: now() + 3600,
                },
            )
            .unwrap();
        let (url, mut received, task) = server([
            (401, "{}".into()),
            (200, r#"{"access_token":"new","expires_in":3600}"#.into()),
            (200, r#"{"rate_limit":{"primary_window":{"limit_window_seconds":604800,"used_percent":82,"reset_at":1234},"secondary_window":{"limit_window_seconds":18000,"used_percent":36,"reset_at":5678}}}"#.into()),
            (200, r#"{"rate_limit":{"primary_window":{"limit_window_seconds":86400,"used_percent":20},"secondary_window":{"limit_window_seconds":604800,"used_percent":100}}}"#.into()),
        ]).await;
        let auth = Auth::fixture(store, url);
        let limits = auth.account_limits().await.unwrap();
        let skipped = auth.account_limits().await.unwrap();
        task.await.unwrap();
        let first = received.recv().await.unwrap();
        assert_eq!(header(&first, "authorization"), Some("Bearer old"));
        assert_eq!(header(&first, "chatgpt-account-id"), Some("workspace"));
        let refresh = received.recv().await.unwrap();
        assert!(refresh.contains("grant_type=refresh_token"));
        let retried = received.recv().await.unwrap();
        assert_eq!(header(&retried, "authorization"), Some("Bearer new"));
        let second = received.recv().await.unwrap();
        assert_eq!(header(&second, "authorization"), Some("Bearer new"));
        assert_eq!(
            limits.five_hour,
            Some(Window {
                remaining: 64,
                resets_at: Some(5678)
            })
        );
        assert_eq!(
            limits.weekly,
            Some(Window {
                remaining: 18,
                resets_at: Some(1234)
            })
        );
        assert_eq!(skipped.five_hour, None);
        assert_eq!(
            skipped.weekly,
            Some(Window {
                remaining: 0,
                resets_at: None
            })
        );
    }

    #[tokio::test]
    async fn lists_usable_resets_by_expiry() {
        let temp = tempfile::tempdir().unwrap();
        let (url, _received, task) = server([(
            200,
            r#"{"credits":[
                {"id":"permanent","status":"available","expires_at":null},
                {"id":"used","status":"redeemed"},
                {"id":"later","status":"available","expires_at":"2099-09-01T00:00:00Z"},
                {"id":"earlier","status":"available","title":"Full reset","expires_at":"2099-08-30T15:00:00+03:00"},
                {"id":"expired","status":"available","expires_at":"2000-01-01T00:00:00Z"}
            ]}"#
            .into(),
        )])
        .await;
        let auth = Auth::fixture(authenticated_store(temp.path().into()), url);
        let credits = auth.reset_credits().await.unwrap();
        task.await.unwrap();
        assert!(credits.get("used").unwrap().redeemed());
        assert!(!credits.get("expired").unwrap().redeemed());
        let credits = credits.into_available();
        assert_eq!(
            credits.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
            ["earlier", "later", "permanent"]
        );
    }
}
