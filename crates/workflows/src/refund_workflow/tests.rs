use agent::TurnRole;

use super::{
    approval::take_pending_human_decision_input,
    intent::{LlmFailureDisposition, record_llm_analysis_failure},
    *,
};

fn test_workflow_state() -> RefundWorkflow {
    RefundWorkflow {
        workflow_id: "wf-test".to_owned(),
        run_id: "run-test".to_owned(),
        customer_line_id: "U-1".to_owned(),
        trace_id: "trace-test".to_owned(),
        traceparent: None,
        timings: RefundWorkflowTimings::default(),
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
        clarification_turns: 1,
        consecutive_llm_failures: 0,
        request_info_rounds: 0,
        reconcile_attempts: 0,
        last_message: None,
    }
}

#[test]
fn llm_activity_options_align_timeout_and_retry_policy() {
    let options = llm_activity_options();
    assert_eq!(
        options.close_timeouts.start_to_close(),
        Some(Duration::from_secs(180))
    );
    assert_eq!(options.heartbeat_timeout, Some(Duration::from_secs(60)));
    let retry = options.retry_policy.expect("expected retry policy");
    assert_eq!(retry.initial_interval(), Duration::from_secs(2));
    assert!((retry.backoff_coefficient() - 2.0).abs() < f64::EPSILON);
    assert_eq!(retry.maximum_interval(), Some(Duration::from_secs(30)));
    assert_eq!(retry.maximum_attempts(), 4);
}

#[test]
fn record_llm_analysis_failure_preserves_clarification_quota_and_caps_consecutive_failures() {
    let mut state = test_workflow_state();

    assert_eq!(
        record_llm_analysis_failure(&mut state),
        LlmFailureDisposition::RetryLater
    );
    assert_eq!(state.clarification_turns, 0);
    assert_eq!(state.consecutive_llm_failures, 1);
    assert_eq!(state.phase, RefundCaseStatus::WaitingCustomerInfo);
    assert_eq!(
        state.history.last(),
        Some(&ConversationTurn {
            role: TurnRole::Assistant,
            text: LLM_TEMPORARY_UNAVAILABLE_REPLY.to_owned(),
        })
    );

    state.clarification_turns = 1;
    state.phase = RefundCaseStatus::Analyzing;
    assert_eq!(
        record_llm_analysis_failure(&mut state),
        LlmFailureDisposition::RetryLater
    );
    assert_eq!(state.clarification_turns, 0);
    assert_eq!(state.consecutive_llm_failures, 2);

    state.clarification_turns = 1;
    state.phase = RefundCaseStatus::Analyzing;
    assert_eq!(
        record_llm_analysis_failure(&mut state),
        LlmFailureDisposition::ExpireSession
    );
    assert_eq!(state.clarification_turns, 0);
    assert_eq!(state.consecutive_llm_failures, 3);
}

#[test]
fn workflow_pii_redaction_preserves_image_evidence_summary_and_scrubs_pii() {
    let evidence = "[顧客已上傳佐證圖片] attachment_id=550e8400-e29b-41d4-a716-446655440000 sha256=e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    assert_eq!(domain::redact_pii_string(evidence), evidence);

    let customer_msg = "聯絡 alice@example.com，電話 0912-345-678，卡號 4111-1111-1111-1111";
    let scrubbed = domain::redact_pii_string(customer_msg);
    assert_eq!(
        scrubbed,
        "聯絡 [REDACTED_EMAIL]，電話 [REDACTED_PHONE]，卡號 [REDACTED_CARD]"
    );
}

fn sample_human_decision(task_id: Uuid, decision: ApprovalDecisionKind) -> HumanDecisionUpdate {
    HumanDecisionUpdate {
        task_id,
        actor_id: Uuid::new_v4(),
        decision,
        note: Some("note".to_owned()),
        trace_id: None,
        traceparent: None,
    }
}

#[test]
fn validate_human_decision_state_enforces_phase_task_duplicate_and_round_limits() {
    let task_id = Uuid::new_v4();
    let mut state = test_workflow_state();
    let approve = sample_human_decision(task_id, ApprovalDecisionKind::Approve);

    assert!(state.validate_human_decision_state(&approve).is_err());

    state.phase = RefundCaseStatus::PendingHumanApproval;
    state.approval_task_id = Some(task_id);
    assert!(state.validate_human_decision_state(&approve).is_ok());

    let wrong_task = sample_human_decision(Uuid::new_v4(), ApprovalDecisionKind::Approve);
    assert!(state.validate_human_decision_state(&wrong_task).is_err());

    state.pending_decision = Some(approve.clone());
    assert!(state.validate_human_decision_state(&approve).is_err());
    state.pending_decision = None;

    state.request_info_rounds = state.timings.max_request_info_rounds;
    let req_info = sample_human_decision(task_id, ApprovalDecisionKind::RequestInfo);
    assert!(state.validate_human_decision_state(&req_info).is_err());
}

#[test]
fn take_pending_human_decision_clears_approval_task_and_checks_task_id() {
    let task_id = Uuid::new_v4();
    let case_id = Uuid::new_v4();
    let mut state = test_workflow_state();
    state.phase = RefundCaseStatus::PendingHumanApproval;
    state.approval_task_id = Some(task_id);
    state.pending_decision = Some(sample_human_decision(
        task_id,
        ApprovalDecisionKind::RequestInfo,
    ));

    let mismatch = take_pending_human_decision_input(&mut state, case_id, Uuid::new_v4());
    assert!(mismatch.is_err());

    state.pending_decision = Some(sample_human_decision(
        task_id,
        ApprovalDecisionKind::RequestInfo,
    ));
    let (taken, inp) = take_pending_human_decision_input(&mut state, case_id, task_id)
        .expect("expected valid decision");
    assert_eq!(taken.task_id, task_id);
    assert_eq!(inp.approval_task_id, task_id);
    assert_eq!(state.approval_task_id, None);
    assert!(state.pending_decision.is_none());

    let concurrent_approve = sample_human_decision(task_id, ApprovalDecisionKind::Approve);
    assert!(
        state
            .validate_human_decision_state(&concurrent_approve)
            .is_err()
    );
}

#[test]
fn db_and_notify_activity_options_match_reliability_budgets() {
    const { assert!(NOTIFY_ACTIVITY_TIMEOUT_SECS >= 30) };
    let opts = db_activity_options(STANDARD_ACTIVITY_TIMEOUT_SECS);
    let retry = opts.retry_policy.expect("expected db retry policy");
    assert_eq!(retry.initial_interval(), Duration::from_secs(1));
    assert!((retry.backoff_coefficient() - 2.0).abs() < f64::EPSILON);
    assert_eq!(retry.maximum_interval(), Some(Duration::from_secs(30)));
    assert_eq!(retry.maximum_attempts(), 10);
}
