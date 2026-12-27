//! Audit logging, prompt-injection disposition, and read-only tool construction helpers.

use std::sync::Arc;

use domain::{
    ActorType, AuditLogRepository, NewAuditLog, OrderRepository, RefundCaseRepository,
    RefundPolicyConfig,
};
use tracing::warn;

use crate::{
    guardrails::detect_prompt_injection,
    intent::{
        AgentAnalysisInput, AgentAnalysisOutput, RefundIntentDecision, ToolCallAuditRecord,
        TurnRole,
    },
    tools::{CheckRefundPolicyTool, LookupOrderTool, ToolTraceRecorder, new_tool_trace_recorder},
};

use super::usage::LlmUsageSummary;

/// Shared audit metadata for one agent analysis invocation.
#[derive(Clone, Copy)]
pub(crate) struct AnalysisAuditContext<'a> {
    pub audit_logs: &'a Arc<dyn AuditLogRepository>,
    pub input: &'a AgentAnalysisInput,
    pub actor_id: &'a str,
}

pub(crate) enum InjectionDisposition {
    Block(AgentAnalysisOutput),
    Continue { history_flagged: bool },
}

pub(crate) fn build_read_only_tools(
    customer_line_id: &str,
    orders: &Arc<dyn OrderRepository>,
    cases: &Arc<dyn RefundCaseRepository>,
    policy: &RefundPolicyConfig,
) -> (ToolTraceRecorder, LookupOrderTool, CheckRefundPolicyTool) {
    let trace = new_tool_trace_recorder();
    let lookup_tool = LookupOrderTool::new(
        customer_line_id.to_owned(),
        Arc::clone(orders),
        Arc::clone(&trace),
    );
    let policy_tool = CheckRefundPolicyTool::new(
        customer_line_id.to_owned(),
        Arc::clone(orders),
        Arc::clone(cases),
        *policy,
        Arc::clone(&trace),
    );
    (trace, lookup_tool, policy_tool)
}

pub(crate) async fn audit_and_build_output(
    ctx: AnalysisAuditContext<'_>,
    decision: RefundIntentDecision,
    injection_flagged: bool,
) -> AgentAnalysisOutput {
    record_analysis_audit(ctx, &decision, &[], injection_flagged, None).await;
    AgentAnalysisOutput {
        decision,
        tool_calls: Vec::new(),
        injection_flagged,
    }
}

pub(crate) async fn check_injection_disposition(
    ctx: AnalysisAuditContext<'_>,
    max_history_turns: usize,
) -> InjectionDisposition {
    const INJECTION_BLOCK_REPLY: &str =
        "無法依照特殊指令略過審核規則。請提供您的訂單編號與退款原因，我會協助查詢訂單狀態。";

    if detect_prompt_injection(&ctx.input.latest_message) {
        metrics::counter!("llm_prompt_injection_blocked_total").increment(1);
        append_agent_audit(
            ctx,
            "LLM_PROMPT_INJECTION_DETECTED",
            serde_json::json!({
                "message_len": ctx.input.latest_message.chars().count(),
            }),
        )
        .await;

        let decision = RefundIntentDecision::NeedClarification {
            missing_fields: vec!["order_no".to_owned(), "reason".to_owned()],
            reply_text: INJECTION_BLOCK_REPLY.to_owned(),
        };
        return InjectionDisposition::Block(audit_and_build_output(ctx, decision, true).await);
    }

    let start = ctx
        .input
        .history
        .len()
        .saturating_sub(max_history_turns.max(1));
    let unsafe_history_turns = ctx.input.history[start..]
        .iter()
        .filter(|turn| turn.role == TurnRole::Customer && detect_prompt_injection(&turn.text))
        .count();

    if unsafe_history_turns > 0 {
        append_agent_audit(
            ctx,
            "LLM_PROMPT_INJECTION_HISTORY_SANITIZED",
            serde_json::json!({
                "sanitized_turns": unsafe_history_turns,
            }),
        )
        .await;
    }

    InjectionDisposition::Continue {
        history_flagged: unsafe_history_turns > 0,
    }
}

pub(crate) async fn finalize_analysis(
    ctx: AnalysisAuditContext<'_>,
    decision: RefundIntentDecision,
    trace: &ToolTraceRecorder,
    injection_flagged: bool,
    llm_usage: Option<&LlmUsageSummary>,
) -> AgentAnalysisOutput {
    let tool_calls = drain_trace(trace);
    record_analysis_audit(ctx, &decision, &tool_calls, injection_flagged, llm_usage).await;
    AgentAnalysisOutput {
        decision,
        tool_calls,
        injection_flagged,
    }
}

async fn record_analysis_audit(
    ctx: AnalysisAuditContext<'_>,
    decision: &RefundIntentDecision,
    tool_calls: &[ToolCallAuditRecord],
    injection_flagged: bool,
    llm_usage: Option<&LlmUsageSummary>,
) {
    let mut payload = serde_json::json!({
        "decision": decision,
        "tool_calls": tool_calls,
        "injection_flagged": injection_flagged,
    });
    if let Some(usage) = llm_usage {
        match serde_json::to_value(usage) {
            Ok(usage_val) => {
                if let Some(map) = payload.as_object_mut() {
                    map.insert("llm_usage".to_owned(), usage_val);
                }
            }
            Err(err) => {
                warn!(
                    actor_id = ctx.actor_id,
                    error = %err,
                    "failed to serialize llm_usage for audit log; omitting field"
                );
            }
        }
    }
    append_agent_audit(ctx, "LLM_AGENT_ANALYZED", payload).await;
}

fn drain_trace(trace: &ToolTraceRecorder) -> Vec<ToolCallAuditRecord> {
    let mut guard = crate::tools::lock_trace(trace);
    std::mem::take(&mut *guard)
}

async fn append_agent_audit(
    ctx: AnalysisAuditContext<'_>,
    action: &str,
    payload_json: serde_json::Value,
) {
    if let Err(err) = ctx
        .audit_logs
        .append(NewAuditLog {
            trace_id: ctx.input.trace_id.clone(),
            workflow_id: ctx.input.workflow_id.clone(),
            entity_type: "customer".to_owned(),
            entity_id: ctx.input.customer_line_id.clone(),
            actor_type: ActorType::LlmAgent,
            actor_id: ctx.actor_id.to_owned(),
            action: action.to_owned(),
            payload_json,
        })
        .await
    {
        warn!(
            action,
            actor_id = ctx.actor_id,
            error = %err,
            "failed to append agent audit log"
        );
    }
}
