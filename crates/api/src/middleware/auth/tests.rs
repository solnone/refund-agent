use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
    routing::get,
};
use domain::UserRepository;
use tower::ServiceExt;
use uuid::Uuid;

use super::*;

fn sample_claims(role: UserRole) -> AuthClaims {
    AuthClaims {
        iss: "refund-agent-api".to_owned(),
        aud: "refund-agent".to_owned(),
        sub: Uuid::new_v4(),
        email: "user@example.com".to_owned(),
        role,
        jti: None,
        token_version: Some(1),
        mfa_verified: false,
        mfa_setup_required: false,
        iat: 1,
        exp: 9_999_999_999,
    }
}

#[test]
fn require_role_allows_and_forbids_with_trace_id() {
    let claims = sample_claims(UserRole::RefundReviewer);
    assert!(require_role(&claims, &[UserRole::RefundReviewer, UserRole::Admin], "t-1").is_ok());

    let err = require_role(&claims, &[UserRole::Admin], "t-2").unwrap_err();
    assert_eq!(err.status, StatusCode::FORBIDDEN);
    assert_eq!(err.trace_id.as_deref(), Some("t-2"));
}

#[tokio::test]
async fn authenticated_user_extractor_validates_bearer_schemes() {
    async fn protected(AuthenticatedUser(claims): AuthenticatedUser) -> String {
        claims.email
    }

    let ctx = AppState::in_memory_for_test(
        "test-jwt-secret-must-be-at-least-32-bytes-long",
        "test-line-secret",
        false,
    )
    .unwrap();
    let user = ctx
        .users
        .create("op@example.com", "hashed", UserRole::Admin)
        .await
        .unwrap();
    let token = ctx
        .state
        .jwt_service
        .issue_token(user.id, &user.email, user.role, 3600)
        .unwrap();

    let app = Router::new()
        .route("/check", get(protected))
        .with_state(ctx.state);

    let missing = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/check")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::UNAUTHORIZED);

    let basic = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/check")
                .header(header::AUTHORIZATION, "Basic abc")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(basic.status(), StatusCode::UNAUTHORIZED);

    let blank = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/check")
                .header(header::AUTHORIZATION, "Bearer   ")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(blank.status(), StatusCode::UNAUTHORIZED);

    let ok = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/check")
                .header(header::AUTHORIZATION, format!("bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok.status(), StatusCode::OK);

    let ok_upper = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/check")
                .header(header::AUTHORIZATION, format!("BEARER {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok_upper.status(), StatusCode::OK);

    ctx.users.set_active(user.id, false).unwrap();
    let disabled = app
        .oneshot(
            Request::builder()
                .uri("/check")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(disabled.status(), StatusCode::FORBIDDEN);
}
