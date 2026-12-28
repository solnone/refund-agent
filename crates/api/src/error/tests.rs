use serde_json::json;

use super::*;

#[test]
fn domain_and_gateway_errors_map_status_codes_without_leaking_internals() {
    let cases: Vec<(DomainError, StatusCode, &str)> = vec![
        (
            DomainError::Unauthorized("bad token".to_owned()),
            StatusCode::UNAUTHORIZED,
            "UNAUTHORIZED",
        ),
        (
            DomainError::Forbidden("denied".to_owned()),
            StatusCode::FORBIDDEN,
            "FORBIDDEN",
        ),
        (
            DomainError::NotFound("missing".to_owned()),
            StatusCode::NOT_FOUND,
            "NOT_FOUND",
        ),
        (
            DomainError::Validation("bad field".to_owned()),
            StatusCode::BAD_REQUEST,
            "BAD_REQUEST",
        ),
        (
            DomainError::InvalidMoney("negative".to_owned()),
            StatusCode::BAD_REQUEST,
            "BAD_REQUEST",
        ),
        (
            DomainError::Conflict("dup".to_owned()),
            StatusCode::CONFLICT,
            "CONFLICT",
        ),
        (
            DomainError::InvalidStateTransition {
                from: "A".to_owned(),
                to: "B".to_owned(),
            },
            StatusCode::CONFLICT,
            "INVALID_STATE_TRANSITION",
        ),
        (
            DomainError::IdempotencyPayloadMismatch {
                scope: "s".to_owned(),
                key: "k".to_owned(),
            },
            StatusCode::CONFLICT,
            "IDEMPOTENCY_PAYLOAD_MISMATCH",
        ),
        (
            DomainError::IdempotencyInProgress {
                scope: "s".to_owned(),
                key: "k".to_owned(),
            },
            StatusCode::CONFLICT,
            "IDEMPOTENCY_IN_PROGRESS",
        ),
    ];

    for (err, expected_status, expected_code) in cases {
        let api_err = ApiError::from(err);
        assert_eq!(api_err.status, expected_status);
        assert_eq!(api_err.code, expected_code);
    }

    let infra_err = ApiError::from(DomainError::Infrastructure(
        "postgres password=secret".to_owned(),
    ));
    assert_eq!(infra_err.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(infra_err.code, "INTERNAL_ERROR");
    assert_eq!(infra_err.message, "internal server error");
    assert!(!infra_err.message.contains("secret"));
    assert!(!infra_err.message.contains("postgres"));

    let tamper_err = ApiError::from(DomainError::TamperDetected {
        audit_id: 9,
        reason: "internal hash detail".to_owned(),
    });
    assert_eq!(tamper_err.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(tamper_err.code, "AUDIT_TAMPER_DETECTED");
    assert!(!tamper_err.message.contains("internal hash detail"));

    let gw_timeout = ApiError::from(GatewayError::TimeoutUnknownOutcome("timeout".to_owned()));
    assert_eq!(gw_timeout.status, StatusCode::GATEWAY_TIMEOUT);
    assert_eq!(gw_timeout.code, "GATEWAY_TIMEOUT_RECONCILE_REQUIRED");

    let gw_unavail = ApiError::from(GatewayError::TransientUnavailable("503".to_owned()));
    assert_eq!(gw_unavail.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(gw_unavail.code, "GATEWAY_UNAVAILABLE");

    let gw_declined = ApiError::from(GatewayError::PermanentDecline("declined".to_owned()));
    assert_eq!(gw_declined.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(gw_declined.code, "GATEWAY_DECLINED");
}

#[tokio::test]
async fn into_response_formats_envelope_with_and_without_details() {
    let plain = ApiError::not_found("missing item").into_response();
    assert_eq!(plain.status(), StatusCode::NOT_FOUND);
    let plain_bytes = axum::body::to_bytes(plain.into_body(), usize::MAX)
        .await
        .unwrap();
    let plain_json: serde_json::Value = serde_json::from_slice(&plain_bytes).unwrap();
    assert_eq!(plain_json["error"]["code"], "NOT_FOUND");
    assert_eq!(plain_json["error"]["trace_id"], "unknown");
    assert!(plain_json["error"].get("details").is_none());

    let detailed = ApiError::bad_request("invalid")
        .with_trace_id("t-1")
        .with_details(json!({ "tx_id": "123" }))
        .into_response();
    assert_eq!(detailed.status(), StatusCode::BAD_REQUEST);
    let det_bytes = axum::body::to_bytes(detailed.into_body(), usize::MAX)
        .await
        .unwrap();
    let det_json: serde_json::Value = serde_json::from_slice(&det_bytes).unwrap();
    assert_eq!(det_json["error"]["code"], "BAD_REQUEST");
    assert_eq!(det_json["error"]["trace_id"], "t-1");
    assert_eq!(det_json["error"]["details"]["tx_id"], "123");
}
