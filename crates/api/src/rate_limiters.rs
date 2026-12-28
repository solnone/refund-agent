//! Pluggable rate limiters protecting authentication and LINE webhook ingress.

use std::{sync::Arc, time::Duration};

use axum::http::StatusCode;
use domain::{RateLimitDecision, RateLimitStore};
use infrastructure::InMemoryRateLimitStore;
use tracing::error;

use crate::error::ApiError;

const DEFAULT_LOGIN_MAX_ATTEMPTS: u32 = 30;
const DEFAULT_LOGIN_WINDOW_SECS: u64 = 60;
const ACCOUNT_RATE_LIMIT_MULTIPLIER: u32 = 2;
const IP_RATE_LIMIT_MULTIPLIER: u32 = 3;

const DEFAULT_WEBHOOK_MAX_EVENTS: u32 = 20;
const DEFAULT_WEBHOOK_WINDOW_SECS: u64 = 60;

const DEFAULT_MFA_MAX_ATTEMPTS: u32 = 10;
const DEFAULT_MFA_WINDOW_SECS: u64 = 60;
const MFA_IP_RATE_LIMIT_MULTIPLIER: u32 = 3;

const STORE_UNAVAILABLE_RETRY_AFTER_SECS: u64 = 5;

/// Failure reason returned by rate limiters when a request cannot proceed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RateLimitError {
    /// Caller exceeded the configured attempt budget and should retry after `retry_after_secs`.
    Limited { retry_after_secs: u64 },
    /// Backing rate-limit store failed; ingress fails closed to preserve abuse protection.
    StoreUnavailable,
}

impl RateLimitError {
    /// Maps this failure to a client-safe HTTP error for login endpoints.
    pub fn into_api_error(self, trace_id: &str) -> ApiError {
        self.into_http_error(
            trace_id,
            "too many login attempts; please retry later",
            "authentication service temporarily unavailable; please retry later",
        )
    }

    /// Maps this failure to a client-safe HTTP error for webhook/simulator endpoints.
    pub fn into_webhook_api_error(self, trace_id: &str) -> ApiError {
        self.into_http_error(
            trace_id,
            "too many LINE messages; please retry later",
            "webhook rate-limit service temporarily unavailable; please retry later",
        )
    }

    /// Maps this failure to a client-safe HTTP error for MFA verification/disable endpoints.
    pub fn into_mfa_api_error(self, trace_id: &str) -> ApiError {
        self.into_http_error(
            trace_id,
            "too many MFA attempts; please retry later",
            "authentication service temporarily unavailable; please retry later",
        )
    }

    fn into_http_error(
        self,
        trace_id: &str,
        limited_message: &'static str,
        unavailable_message: &'static str,
    ) -> ApiError {
        match self {
            Self::Limited { retry_after_secs } => ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "RATE_LIMITED",
                limited_message,
            )
            .with_trace_id(trace_id)
            .with_retry_after(retry_after_secs),
            Self::StoreUnavailable => ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "RATE_LIMIT_UNAVAILABLE",
                unavailable_message,
            )
            .with_trace_id(trace_id)
            .with_retry_after(STORE_UNAVAILABLE_RETRY_AFTER_SECS),
        }
    }
}

async fn evaluate_buckets(
    store: &dyn RateLimitStore,
    buckets: &[(&str, u32)],
    window_secs: u64,
) -> Result<(), RateLimitError> {
    match store.check_and_record_many(buckets, window_secs).await {
        Ok(RateLimitDecision::Allowed) => Ok(()),
        Ok(RateLimitDecision::Limited { retry_after_secs }) => {
            Err(RateLimitError::Limited { retry_after_secs })
        }
        Err(err) => {
            error!(error = %err, "rate-limit store unavailable; failing closed");
            Err(RateLimitError::StoreUnavailable)
        }
    }
}

#[derive(Clone)]
struct FixedWindowLimiter {
    store: Arc<dyn RateLimitStore>,
    max_requests: u32,
    window_secs: u64,
}

impl FixedWindowLimiter {
    fn new(store: Arc<dyn RateLimitStore>, max_requests: u32, window: Duration) -> Self {
        Self {
            store,
            max_requests: max_requests.max(1),
            window_secs: window.as_secs().max(1),
        }
    }

    async fn evaluate(&self, buckets: &[(&str, u32)]) -> Result<(), RateLimitError> {
        evaluate_buckets(self.store.as_ref(), buckets, self.window_secs).await
    }
}

macro_rules! impl_fixed_window_limiter_ctors {
    ($name:ident, $default_max:expr, $default_window_secs:expr) => {
        impl Default for $name {
            fn default() -> Self {
                Self::with_default_limits(Arc::new(InMemoryRateLimitStore::new()))
            }
        }

        impl $name {
            /// Creates an in-memory limiter allowing `max_requests` per `window`.
            pub fn new(max_requests: u32, window: Duration) -> Self {
                Self::with_store(
                    Arc::new(InMemoryRateLimitStore::new()),
                    max_requests,
                    window,
                )
            }

            /// Creates a limiter backed by a shared [`RateLimitStore`] using default limits.
            pub fn with_default_limits(store: Arc<dyn RateLimitStore>) -> Self {
                Self::with_store(
                    store,
                    $default_max,
                    Duration::from_secs($default_window_secs),
                )
            }

            fn with_store(
                store: Arc<dyn RateLimitStore>,
                max_requests: u32,
                window: Duration,
            ) -> Self {
                Self {
                    inner: FixedWindowLimiter::new(store, max_requests, window),
                }
            }
        }
    };
}

/// Pluggable fixed-window rate limiter protecting login endpoints against brute-force attempts.
///
/// Uses `InMemoryRateLimitStore` in tests and `PgRateLimitStore` in multi-replica production.
#[derive(Clone)]
pub struct LoginRateLimiter {
    inner: FixedWindowLimiter,
}

impl_fixed_window_limiter_ctors!(
    LoginRateLimiter,
    DEFAULT_LOGIN_MAX_ATTEMPTS,
    DEFAULT_LOGIN_WINDOW_SECS
);

impl LoginRateLimiter {
    /// Applies composite rate limiting on `(client_ip, email_hash)`, `email_hash`
    /// (`2 * max_attempts`), and `client_ip` (`3 * max_attempts`) without incrementing
    /// any bucket when a request is rejected.
    pub async fn check_and_record_login(
        &self,
        client_ip: &str,
        email: &str,
    ) -> Result<(), RateLimitError> {
        let ip = client_ip.trim();
        let normalized_email = email.trim().to_ascii_lowercase();
        let email_hash = infrastructure::sha256_hex(normalized_email.as_bytes());
        let pair_key = format!("pair:{ip}:{email_hash}");
        let acct_key = format!("acct:{email_hash}");
        let ip_key = format!("ip:{ip}");
        let acct_limit = self
            .inner
            .max_requests
            .saturating_mul(ACCOUNT_RATE_LIMIT_MULTIPLIER);
        let ip_limit = self
            .inner
            .max_requests
            .saturating_mul(IP_RATE_LIMIT_MULTIPLIER);

        self.inner
            .evaluate(&[
                (&pair_key, self.inner.max_requests),
                (&acct_key, acct_limit),
                (&ip_key, ip_limit),
            ])
            .await
    }
}

/// Pluggable fixed-window rate limiter protecting LINE webhook/simulator ingress per customer.
#[derive(Clone)]
pub struct CustomerWebhookRateLimiter {
    inner: FixedWindowLimiter,
}

impl_fixed_window_limiter_ctors!(
    CustomerWebhookRateLimiter,
    DEFAULT_WEBHOOK_MAX_EVENTS,
    DEFAULT_WEBHOOK_WINDOW_SECS
);

impl CustomerWebhookRateLimiter {
    /// Checks and records one inbound message event for `customer_line_id`.
    pub async fn check_and_record_customer(
        &self,
        customer_line_id: &str,
    ) -> Result<(), RateLimitError> {
        let key = format!("webhook:customer:{}", customer_line_id.trim());
        self.inner
            .evaluate(&[(&key, self.inner.max_requests)])
            .await
    }
}

/// Pluggable fixed-window rate limiter protecting TOTP MFA verification and disable endpoints.
#[derive(Clone)]
pub struct MfaRateLimiter {
    inner: FixedWindowLimiter,
}

impl_fixed_window_limiter_ctors!(
    MfaRateLimiter,
    DEFAULT_MFA_MAX_ATTEMPTS,
    DEFAULT_MFA_WINDOW_SECS
);

impl MfaRateLimiter {
    /// Applies composite rate limiting on `user_id` (`max_attempts`) and `client_ip`
    /// (`3 * max_attempts`) without incrementing any bucket when a request is rejected.
    pub async fn check_and_record_mfa(
        &self,
        client_ip: &str,
        user_id: uuid::Uuid,
    ) -> Result<(), RateLimitError> {
        let user_key = format!("mfa:user:{user_id}");
        let ip_key = format!("mfa:ip:{}", client_ip.trim());
        let ip_limit = self
            .inner
            .max_requests
            .saturating_mul(MFA_IP_RATE_LIMIT_MULTIPLIER);

        self.inner
            .evaluate(&[(&user_key, self.inner.max_requests), (&ip_key, ip_limit)])
            .await
    }
}

#[cfg(test)]
mod tests;
