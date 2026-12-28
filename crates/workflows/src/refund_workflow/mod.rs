//! Role 2: Durable `RefundWorkflow` managing conversation signals, HITL updates, SLA timers, and timeout reconciliation.

mod approval;
mod intent;
mod notify;
mod payment;

use std::{
    collections::{BTreeSet, VecDeque},
    time::Duration,
};

use agent::ConversationTurn;
use domain::{ApprovalDecisionKind, EligibilityOutcome, Money, RefundCaseStatus};
use temporalio_common::RetryPolicy;
use temporalio_macros::{workflow, workflow_methods};
use temporalio_sdk::{
    ActivityOptions, SyncWorkflowContext, WorkflowContext, WorkflowContextView, WorkflowResult,
};
use uuid::Uuid;

use crate::types::{
    CustomerMessageSignal, HumanDecisionAck, HumanDecisionUpdate, RefundWorkflowInput,
    RefundWorkflowOutput, RefundWorkflowTimings, WorkflowStatusSnapshot,
};

use approval::{evaluate_case, handle_human_review_step};
use intent::{IntentLoopOutcome, collect_and_analyze_intent};
use notify::{WorkflowCompletion, finish_with_notification};
use payment::execute_and_reconcile_refund;

pub(super) const STANDARD_ACTIVITY_TIMEOUT_SECS: u64 = 30;
pub(super) const NOTIFY_ACTIVITY_TIMEOUT_SECS: u64 = 30;
const DB_ACTIVITY_RETRY_INITIAL_SECS: u64 = 1;
const DB_ACTIVITY_RETRY_MAX_INTERVAL_SECS: u64 = 30;
const DB_ACTIVITY_RETRY_MAX_ATTEMPTS: u32 = 10;
pub(super) const IMAGE_INGEST_UNAVAILABLE_REPLY: &str = "目前圖片附件服務暫時忙碌，無法下載您的圖片，請稍後再重新傳送圖片，或先以文字提供您的訂單編號與退款原因。";
const LLM_ACTIVITY_TIMEOUT_SECS: u64 = 180;
const LLM_ACTIVITY_HEARTBEAT_TIMEOUT_SECS: u64 = 60;
const LLM_ACTIVITY_RETRY_INITIAL_SECS: u64 = 2;
const LLM_ACTIVITY_RETRY_MAX_INTERVAL_SECS: u64 = 30;
const LLM_ACTIVITY_RETRY_MAX_ATTEMPTS: u32 = 4;
pub(super) const MAX_CONSECUTIVE_LLM_FAILURES: u32 = 3;
pub(super) const LLM_TEMPORARY_UNAVAILABLE_REPLY: &str = "目前 AI 客服系統較為忙碌，暫時無法處理您的訊息，請稍候片刻再重新傳送一次，我們將盡快為您協助。";
pub(super) const LLM_CONSECUTIVE_FAILURE_EXPIRE_REPLY: &str = "目前 AI 客服系統持續忙碌中，本次退款諮詢暫時關閉；請稍後重新傳送訊息發起新案件，或聯繫人工客服協助。";
const MAX_PENDING_MESSAGES: usize = 32;
const MAX_WORKFLOW_HISTORY_TURNS: usize = 40;

pub(super) fn push_history_turn(history: &mut Vec<ConversationTurn>, turn: ConversationTurn) {
    history.push(turn);
    if history.len() > MAX_WORKFLOW_HISTORY_TURNS {
        let excess = history.len() - MAX_WORKFLOW_HISTORY_TURNS;
        history.drain(0..excess);
    }
}

/// Durable refund lifecycle workflow for one customer refund request.
#[workflow]
pub struct RefundWorkflow {
    pub(super) workflow_id: String,
    /// Execution run ID used to derive deterministic case numbers on replay.
    run_id: String,
    pub(super) customer_line_id: String,
    pub(super) trace_id: String,
    pub(super) traceparent: Option<String>,
    pub(super) timings: RefundWorkflowTimings,
    pub(super) phase: RefundCaseStatus,
    pub(super) history: Vec<ConversationTurn>,
    seen_event_ids: BTreeSet<String>,
    pub(super) pending_messages: VecDeque<CustomerMessageSignal>,
    pub(super) last_reply_token: Option<String>,
    pub(super) case_id: Option<Uuid>,
    pub(super) approval_task_id: Option<Uuid>,
    pub(super) order_no: Option<String>,
    pub(super) requested_amount: Option<Money>,
    pub(super) pending_decision: Option<HumanDecisionUpdate>,
    pub(super) sla_escalated: bool,
    pub(super) clarification_turns: u32,
    pub(super) consecutive_llm_failures: u32,
    pub(super) request_info_rounds: u32,
    pub(super) reconcile_attempts: u32,
    pub(super) last_message: Option<String>,
}

#[workflow_methods]
impl RefundWorkflow {
    pub(super) fn update_traceparent(&mut self, raw: Option<&str>) {
        if let Some(tp) = non_empty_trimmed(raw) {
            self.traceparent = Some(tp.to_owned());
        }
    }

    /// Initializes deterministic workflow state from `RefundWorkflowInput`.
    #[init]
    pub fn new(ctx: &WorkflowContextView, input: RefundWorkflowInput) -> Self {
        Self {
            workflow_id: ctx.workflow_id().to_owned(),
            run_id: ctx.run_id().to_owned(),
            customer_line_id: input.customer_line_id,
            trace_id: input.trace_id,
            traceparent: input.traceparent,
            timings: input.timings,
            phase: RefundCaseStatus::Analyzing,
            history: Vec::new(),
            seen_event_ids: BTreeSet::new(),
            pending_messages: VecDeque::new(),
            last_reply_token: None,
            case_id: None,
            approval_task_id: None,
            order_no: None,
            requested_amount: None,
            pending_decision: None,
            sla_escalated: false,
            clarification_turns: 0,
            consecutive_llm_failures: 0,
            request_info_rounds: 0,
            reconcile_attempts: 0,
            last_message: None,
        }
    }

    /// Receives an incoming customer `LINE` message asynchronously via `Temporal` signal, deduplicated by `event_id`.
    #[signal]
    pub fn customer_message(
        &mut self,
        ctx: &mut SyncWorkflowContext<Self>,
        msg: CustomerMessageSignal,
    ) {
        if self.seen_event_ids.contains(&msg.event_id) {
            return;
        }
        if self.pending_messages.len() >= MAX_PENDING_MESSAGES {
            if !ctx.is_replaying() {
                tracing::warn!(
                    workflow_id = %self.workflow_id,
                    event_id = %msg.event_id,
                    max_pending = MAX_PENDING_MESSAGES,
                    "dropping customer message signal because pending queue is full"
                );
            }
            return;
        }
        self.seen_event_ids.insert(msg.event_id.clone());
        self.pending_messages.push_back(msg);
    }

    /// Validates that human approval update targets an awaiting approval task.
    #[update_validator(submit_human_decision)]
    fn validate_human_decision(
        &self,
        _ctx: &WorkflowContextView,
        input: &HumanDecisionUpdate,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.validate_human_decision_state(input)
            .map_err(Into::into)
    }

    fn validate_human_decision_state(&self, input: &HumanDecisionUpdate) -> Result<(), String> {
        if !matches!(
            self.phase,
            RefundCaseStatus::PendingHumanApproval | RefundCaseStatus::EscalatedApproval
        ) {
            return Err(format!(
                "workflow is in phase {}, not awaiting human approval",
                self.phase
            ));
        }
        if self.pending_decision.is_some() {
            return Err("human decision has already been submitted".to_owned());
        }
        if self.approval_task_id != Some(input.task_id) {
            return Err(format!(
                "approval task mismatch: expected {:?}, got {}",
                self.approval_task_id, input.task_id
            ));
        }
        if input.decision == ApprovalDecisionKind::RequestInfo
            && self.request_info_rounds >= self.timings.max_request_info_rounds
        {
            return Err(
                "maximum request-info rounds exceeded; approve or reject this case".to_owned(),
            );
        }
        Ok(())
    }

    /// Accepts a validated human reviewer decision update and wakes the workflow run loop.
    #[update]
    pub fn submit_human_decision(
        &mut self,
        _ctx: &mut SyncWorkflowContext<Self>,
        decision: HumanDecisionUpdate,
    ) -> HumanDecisionAck {
        let current_phase = self.phase;
        let msg = format!("recorded human decision {}", decision.decision);
        self.pending_decision = Some(decision);
        HumanDecisionAck {
            accepted: true,
            workflow_phase: current_phase,
            message: msg,
        }
    }

    /// Returns a read-only point-in-time snapshot of workflow progress.
    #[query]
    pub fn get_status(&self, _ctx: &WorkflowContextView) -> WorkflowStatusSnapshot {
        WorkflowStatusSnapshot {
            workflow_id: self.workflow_id.clone(),
            customer_line_id: self.customer_line_id.clone(),
            phase: self.phase,
            case_id: self.case_id,
            approval_task_id: self.approval_task_id,
            order_no: self.order_no.clone(),
            requested_amount_minor: self.requested_amount.map(Money::minor),
            currency: self.requested_amount.map(Money::currency),
            sla_escalated: self.sla_escalated,
            clarification_turns: self.clarification_turns,
            reconcile_attempts: self.reconcile_attempts,
            pending_message_count: self.pending_messages.len(),
            last_message: self.last_message.clone(),
        }
    }

    /// Orchestrates Role 1 (LLM clarification), Role 3 (rules/payment), and Role 4 (HITL approval).
    #[run]
    pub async fn run(ctx: &mut WorkflowContext<Self>) -> WorkflowResult<RefundWorkflowOutput> {
        loop {
            let ready = match collect_and_analyze_intent(ctx).await? {
                IntentLoopOutcome::Ready(ready) => ready,
                IntentLoopOutcome::Finished(output) => return Ok(output),
            };

            let eval = evaluate_case(ctx, &ready).await?;
            match &eval.eligibility {
                EligibilityOutcome::Ineligible { reason, .. } => {
                    return finish_with_notification(
                        ctx,
                        WorkflowCompletion::for_case(
                            RefundCaseStatus::AutoRejected,
                            eval.case_id,
                            &eval.order_no,
                            None,
                            &eval.customer_message,
                            reason.clone(),
                        ),
                    )
                    .await;
                }
                EligibilityOutcome::EligibleAutoApprove { .. } => {
                    return execute_and_reconcile_refund(ctx, &eval, &ready.reason).await;
                }
                EligibilityOutcome::EligibleNeedsHumanReview { .. } => {
                    if let Some(output) =
                        handle_human_review_step(ctx, &eval, &ready.reason).await?
                    {
                        return Ok(output);
                    }
                }
            }
        }
    }
}

pub(super) fn non_empty_trimmed(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|t| !t.is_empty())
}

pub(super) fn standard_activity_options(start_to_close_secs: u64) -> ActivityOptions {
    ActivityOptions::with_start_to_close_timeout(Duration::from_secs(start_to_close_secs))
        .retry_policy(RetryPolicy::builder().maximum_attempts(3).build())
        .build()
}

fn build_exponential_retry_policy(
    initial_secs: u64,
    max_interval_secs: u64,
    max_attempts: u32,
) -> RetryPolicy {
    RetryPolicy::builder()
        .initial_interval(Duration::from_secs(initial_secs))
        .backoff_coefficient(2.0)
        .maximum_interval(Duration::from_secs(max_interval_secs))
        .maximum_attempts(max_attempts)
        .build()
}

pub(super) fn db_activity_options(start_to_close_secs: u64) -> ActivityOptions {
    ActivityOptions::with_start_to_close_timeout(Duration::from_secs(start_to_close_secs))
        .retry_policy(build_exponential_retry_policy(
            DB_ACTIVITY_RETRY_INITIAL_SECS,
            DB_ACTIVITY_RETRY_MAX_INTERVAL_SECS,
            DB_ACTIVITY_RETRY_MAX_ATTEMPTS,
        ))
        .build()
}

pub(super) fn llm_activity_options() -> ActivityOptions {
    ActivityOptions::with_start_to_close_timeout(Duration::from_secs(LLM_ACTIVITY_TIMEOUT_SECS))
        .heartbeat_timeout(Duration::from_secs(LLM_ACTIVITY_HEARTBEAT_TIMEOUT_SECS))
        .retry_policy(build_exponential_retry_policy(
            LLM_ACTIVITY_RETRY_INITIAL_SECS,
            LLM_ACTIVITY_RETRY_MAX_INTERVAL_SECS,
            LLM_ACTIVITY_RETRY_MAX_ATTEMPTS,
        ))
        .build()
}

/// Propagates Temporal workflow cancellation immediately while boxing non-cancellation
/// activity errors for caller-specific recovery or fallback logic.
pub(super) fn non_cancelled_error<T>(
    res: Result<T, temporalio_sdk::ActivityExecutionError>,
) -> WorkflowResult<Result<T, Box<temporalio_sdk::ActivityExecutionError>>> {
    match res {
        Ok(val) => Ok(Ok(val)),
        Err(err @ temporalio_sdk::ActivityExecutionError::Cancelled(_)) => Err(err.into()),
        Err(err) => Ok(Err(Box::new(err))),
    }
}

#[cfg(test)]
mod tests;
