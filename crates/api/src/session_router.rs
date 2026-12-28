//! Multi-session workflow router enabling concurrent per-order refund workflows per LINE customer.

use domain::{DomainError, RefundCase, extract_order_no};
use tracing::{debug, warn};
use workflows::{DEFAULT_REFUND_SESSION_KEY, deterministic_refund_workflow_id};

use crate::state::AppState;

/// Maximum number of concurrent non-terminal refund cases allowed per LINE customer
/// before explicit order references fall back to an existing workflow.
pub const MAX_ACTIVE_CASES_PER_CUSTOMER: usize = 5;

/// Resolves the target `Temporal` workflow ID for an incoming LINE customer text message.
///
/// Returns the default intake workflow ID for `customer_line_id`.
pub fn default_workflow_id(customer_line_id: &str) -> String {
    deterministic_refund_workflow_id(customer_line_id, DEFAULT_REFUND_SESSION_KEY)
}

/// Routing rules:
/// 1. If the message explicitly contains an `ORD-...` order number:
///    - Verify the order exists and belongs to `customer_line_id`; otherwise fall back to an
///      existing awaiting case or the default `active` workflow (preventing spoofed/unbounded spawns).
///    - Reuse the existing open workflow if that order already has a non-terminal case for this customer.
///    - Otherwise, reuse the default `active` workflow if it is currently awaiting initial order intake
///      (`Analyzing` or `WaitingCustomerInfo` with `order_no == None`).
///    - Otherwise, if the customer has reached [`MAX_ACTIVE_CASES_PER_CUSTOMER`], fall back to an
///      existing awaiting case or `active` workflow instead of spawning another concurrent workflow.
///    - Otherwise, start/signal a dedicated order-scoped workflow `refund-{customer_line_id}-{order_no}`.
/// 2. If the message does not contain an order number:
///    - Route to the most recently updated case awaiting customer input (`WaitingCustomerInfo` or `Analyzing`).
///    - Otherwise, fall back to the default `refund-{customer_line_id}-active` workflow.
pub async fn resolve_workflow_id(
    state: &AppState,
    customer_line_id: &str,
    text: &str,
) -> Result<String, DomainError> {
    let default_active_wf = default_workflow_id(customer_line_id);
    let active_cases = state
        .cases
        .list_active_by_customer(customer_line_id)
        .await?;

    if let Some(order_no) = extract_order_no(text) {
        return resolve_for_explicit_order(
            state,
            customer_line_id,
            &order_no,
            &active_cases,
            &default_active_wf,
        )
        .await;
    }

    Ok(fallback_workflow_id(&active_cases, &default_active_wf))
}

fn fallback_workflow_id(active_cases: &[RefundCase], default_active_wf: &str) -> String {
    active_cases
        .iter()
        .find(|case| case.status.is_awaiting_customer_input())
        .map_or_else(
            || default_active_wf.to_owned(),
            |case| case.workflow_id.clone(),
        )
}

async fn resolve_for_explicit_order(
    state: &AppState,
    customer_line_id: &str,
    order_no: &str,
    active_cases: &[RefundCase],
    default_active_wf: &str,
) -> Result<String, DomainError> {
    let Some(order) = state
        .orders
        .find_by_order_no_for_customer(order_no, customer_line_id)
        .await?
    else {
        debug!(
            customer_line_id,
            order_no, "referenced order not found for customer; routing to fallback workflow"
        );
        return Ok(fallback_workflow_id(active_cases, default_active_wf));
    };

    if let Some(existing_case) = active_cases
        .iter()
        .find(|case| case.order_id == Some(order.id))
    {
        return Ok(existing_case.workflow_id.clone());
    }

    if is_unassigned_active_intake(state, default_active_wf).await {
        return Ok(default_active_wf.to_owned());
    }

    if active_cases.len() >= MAX_ACTIVE_CASES_PER_CUSTOMER {
        warn!(
            customer_line_id,
            order_no,
            active_case_count = active_cases.len(),
            max_active = MAX_ACTIVE_CASES_PER_CUSTOMER,
            "active refund case limit reached for customer; routing to fallback workflow"
        );
        metrics::counter!("line_webhook_session_capped_total").increment(1);
        return Ok(fallback_workflow_id(active_cases, default_active_wf));
    }

    Ok(deterministic_refund_workflow_id(customer_line_id, order_no))
}

async fn is_unassigned_active_intake(state: &AppState, default_active_wf: &str) -> bool {
    match state
        .workflow_dispatcher
        .query_status(default_active_wf)
        .await
    {
        Ok(Some(snapshot)) => {
            snapshot.phase.is_awaiting_customer_input() && snapshot.order_no.is_none()
        }
        Ok(None) => false,
        Err(err) => {
            warn!(
                workflow_id = default_active_wf,
                error = %err,
                "failed to inspect default active workflow; routing to order-scoped workflow"
            );
            false
        }
    }
}

#[cfg(test)]
mod tests;
