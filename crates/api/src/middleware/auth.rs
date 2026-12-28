//! JWT authentication extractors and RBAC role enforcement.

use axum::{
    extract::FromRequestParts,
    http::{StatusCode, header},
};
use domain::{User, UserRole};
use infrastructure::AuthClaims;

use crate::{
    error::{ApiError, ResultExt as _},
    state::AppState,
};

use super::http::trace_id_from_extensions;

/// Authenticated operator or internal service principal extracted from `Authorization: Bearer`.
#[derive(Debug, Clone)]
pub struct AuthenticatedUser(pub AuthClaims);

/// Authenticated principal bundled with the already-loaded [`User`] row to avoid redundant DB lookups.
#[derive(Debug, Clone)]
pub struct AuthenticatedOperator {
    pub claims: AuthClaims,
    pub user: User,
}

impl FromRequestParts<AppState> for AuthenticatedUser {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let operator = extract_authenticated_operator(parts, state).await?;
        Ok(Self(operator.claims))
    }
}

impl FromRequestParts<AppState> for AuthenticatedOperator {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        extract_authenticated_operator(parts, state).await
    }
}

async fn extract_authenticated_operator(
    parts: &axum::http::request::Parts,
    state: &AppState,
) -> Result<AuthenticatedOperator, ApiError> {
    let trace_id = trace_id_from_extensions(&parts.extensions, &parts.headers);

    let auth_header = parts
        .headers
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .ok_or_else(|| {
            ApiError::unauthorized("missing Authorization header").with_trace_id(&trace_id)
        })?;

    let token = auth_header
        .split_once(' ')
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
        .map(|(_, tok)| tok.trim())
        .filter(|t| !t.is_empty())
        .ok_or_else(|| ApiError::unauthorized("expected Bearer token").with_trace_id(&trace_id))?;

    let mut claims = state
        .jwt_service
        .verify_token(token)
        .map_api_err(&trace_id)?;

    if let Some(jti) = claims.jti
        && state
            .token_revocations
            .is_revoked(jti)
            .await
            .map_api_err(&trace_id)?
    {
        return Err(ApiError::unauthorized("token has been revoked").with_trace_id(&trace_id));
    }

    let user = state
        .users
        .find_by_id(claims.sub)
        .await
        .map_api_err(&trace_id)?
        .ok_or_else(|| {
            ApiError::unauthorized("authenticated user no longer exists").with_trace_id(&trace_id)
        })?;

    if !user.is_active {
        return Err(ApiError::forbidden("account is disabled").with_trace_id(&trace_id));
    }

    if user.role != claims.role {
        return Err(
            ApiError::unauthorized("token role no longer matches account role")
                .with_trace_id(&trace_id),
        );
    }

    if claims.token_version.unwrap_or(1) != user.token_version {
        return Err(
            ApiError::unauthorized("token has been invalidated by credential update")
                .with_trace_id(&trace_id),
        );
    }

    if user.mfa_enabled && !claims.mfa_verified {
        return Err(ApiError::unauthorized(
            "multi-factor authentication is required for this session",
        )
        .with_trace_id(&trace_id));
    }

    claims.mfa_setup_required = state.is_mfa_setup_required(&user);

    Ok(AuthenticatedOperator { claims, user })
}

/// Enforces RBAC role membership (and pending MFA enrollment guard) on a handler.
pub fn require_role(
    claims: &AuthClaims,
    allowed: &[UserRole],
    trace_id: &str,
) -> Result<(), ApiError> {
    if claims.mfa_setup_required {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "MFA_ENROLLMENT_REQUIRED",
            "MFA enrollment is required for this role; complete setup via /api/v1/auth/mfa/enroll and /api/v1/auth/mfa/verify",
        )
        .with_trace_id(trace_id));
    }
    if allowed.contains(&claims.role) {
        return Ok(());
    }
    Err(ApiError::forbidden(format!(
        "role '{}' is not permitted for this operation",
        claims.role
    ))
    .with_trace_id(trace_id))
}

#[cfg(test)]
mod tests;
