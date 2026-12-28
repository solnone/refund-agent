use super::*;

struct FailingRateLimitStore;

#[async_trait::async_trait]
impl RateLimitStore for FailingRateLimitStore {
    async fn check_and_record_many(
        &self,
        _buckets: &[(&str, u32)],
        _window_secs: u64,
    ) -> Result<RateLimitDecision, domain::DomainError> {
        Err(domain::DomainError::Infrastructure(
            "db connection lost".to_owned(),
        ))
    }

    async fn purge_expired(
        &self,
        _now: chrono::DateTime<chrono::Utc>,
        _batch_limit: u64,
    ) -> Result<u64, domain::DomainError> {
        Ok(0)
    }
}

#[tokio::test]
async fn login_rate_limiter_blocks_after_max_attempts() {
    let limiter = LoginRateLimiter::new(2, Duration::from_secs(60));
    assert!(
        limiter
            .check_and_record_login("10.0.0.1", "user@example.com")
            .await
            .is_ok()
    );
    assert!(
        limiter
            .check_and_record_login("10.0.0.1", "user@example.com")
            .await
            .is_ok()
    );
    assert!(matches!(
        limiter
            .check_and_record_login("10.0.0.1", "user@example.com")
            .await,
        Err(RateLimitError::Limited { .. })
    ));
    assert!(
        limiter
            .check_and_record_login("10.0.0.1", "other@example.com")
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn login_rate_limiter_fails_closed_when_store_is_unavailable() {
    let limiter = LoginRateLimiter::with_default_limits(Arc::new(FailingRateLimitStore));
    assert_eq!(
        limiter
            .check_and_record_login("10.0.0.1", "alice@example.com")
            .await,
        Err(RateLimitError::StoreUnavailable)
    );
    let api_err = RateLimitError::StoreUnavailable.into_api_error("trace-rl");
    assert_eq!(api_err.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(api_err.code, "RATE_LIMIT_UNAVAILABLE");
    assert_eq!(
        api_err.retry_after_secs,
        Some(STORE_UNAVAILABLE_RETRY_AFTER_SECS)
    );
}

#[tokio::test]
async fn login_rate_limiter_composite_isolates_ips_and_blocks_ip_stuffing() {
    let limiter = LoginRateLimiter::new(2, Duration::from_secs(60));

    // 2 attempts for (10.0.0.1, alice@example.com) pass, 3rd is blocked.
    assert!(
        limiter
            .check_and_record_login("10.0.0.1", "alice@example.com")
            .await
            .is_ok()
    );
    assert!(
        limiter
            .check_and_record_login("10.0.0.1", "alice@example.com")
            .await
            .is_ok()
    );
    assert!(matches!(
        limiter
            .check_and_record_login("10.0.0.1", "alice@example.com")
            .await,
        Err(RateLimitError::Limited { .. })
    ));

    // Same email from a different IP is unaffected.
    assert!(
        limiter
            .check_and_record_login("10.0.0.2", "alice@example.com")
            .await
            .is_ok()
    );

    // Credential stuffing from 10.0.0.3 hits ip limit (2 * 3 = 6 total).
    for email in ["u1@example.com", "u2@example.com", "u3@example.com"] {
        assert!(
            limiter
                .check_and_record_login("10.0.0.3", email)
                .await
                .is_ok()
        );
        assert!(
            limiter
                .check_and_record_login("10.0.0.3", email)
                .await
                .is_ok()
        );
    }
    assert!(matches!(
        limiter
            .check_and_record_login("10.0.0.3", "u4@example.com")
            .await,
        Err(RateLimitError::Limited { .. })
    ));
}

#[tokio::test]
async fn login_rate_limiter_blocks_distributed_multi_ip_account_attack() {
    let limiter = LoginRateLimiter::new(2, Duration::from_secs(60));
    // Account limit is 2 * 2 = 4 across distinct IPs.
    for ip in ["10.1.0.1", "10.1.0.2", "10.1.0.3", "10.1.0.4"] {
        assert!(
            limiter
                .check_and_record_login(ip, "victim@example.com")
                .await
                .is_ok()
        );
    }
    assert!(matches!(
        limiter
            .check_and_record_login("10.1.0.5", "victim@example.com")
            .await,
        Err(RateLimitError::Limited { .. })
    ));
}

#[tokio::test]
async fn webhook_rate_limiter_isolates_customers_and_fails_closed() {
    let limiter = CustomerWebhookRateLimiter::new(2, Duration::from_secs(60));
    assert!(limiter.check_and_record_customer("U-CUST-A").await.is_ok());
    assert!(limiter.check_and_record_customer("U-CUST-A").await.is_ok());
    assert!(matches!(
        limiter.check_and_record_customer("U-CUST-A").await,
        Err(RateLimitError::Limited { .. })
    ));
    assert!(limiter.check_and_record_customer("U-CUST-B").await.is_ok());

    let failing = CustomerWebhookRateLimiter::with_default_limits(Arc::new(FailingRateLimitStore));
    assert_eq!(
        failing.check_and_record_customer("U-CUST-A").await,
        Err(RateLimitError::StoreUnavailable)
    );
    let webhook_err = RateLimitError::StoreUnavailable.into_webhook_api_error("trace-wh");
    assert_eq!(webhook_err.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(webhook_err.code, "RATE_LIMIT_UNAVAILABLE");
    assert_eq!(
        webhook_err.retry_after_secs,
        Some(STORE_UNAVAILABLE_RETRY_AFTER_SECS)
    );
}

#[tokio::test]
async fn mfa_rate_limiter_limits_per_user_and_fails_closed() {
    let limiter = MfaRateLimiter::new(2, Duration::from_secs(60));
    let user_a = uuid::Uuid::new_v4();
    let user_b = uuid::Uuid::new_v4();

    assert!(
        limiter
            .check_and_record_mfa("203.0.113.1", user_a)
            .await
            .is_ok()
    );
    assert!(
        limiter
            .check_and_record_mfa("203.0.113.2", user_a)
            .await
            .is_ok()
    );
    assert!(matches!(
        limiter.check_and_record_mfa("203.0.113.3", user_a).await,
        Err(RateLimitError::Limited { .. })
    ));
    assert!(
        limiter
            .check_and_record_mfa("203.0.113.1", user_b)
            .await
            .is_ok()
    );

    let failing = MfaRateLimiter::with_default_limits(Arc::new(FailingRateLimitStore));
    assert_eq!(
        failing.check_and_record_mfa("203.0.113.1", user_a).await,
        Err(RateLimitError::StoreUnavailable)
    );
    let api_err = RateLimitError::StoreUnavailable.into_mfa_api_error("trace-mfa");
    assert_eq!(api_err.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(api_err.code, "RATE_LIMIT_UNAVAILABLE");
}
