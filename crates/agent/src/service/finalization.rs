//! Finalization prompt rendering and resilient structured decision parsing.

use rig_core::completion::{
    Message,
    message::{AssistantContent, UserContent},
};
use tracing::warn;

use crate::{
    guardrails::{SAFE_FALLBACK_REPLY, SYSTEM_PREAMBLE, push_alternating_turn, turns_to_messages},
    intent::{RefundIntentDecision, TurnRole},
};

const FINALIZE_PREAMBLE_SUFFIX: &str = "\n\nFINALIZATION MODE:\n- Do NOT invoke any tools.\n- Convert the conversation and summarized tool findings into ONLY a valid JSON object matching the provided schema.";
pub(super) const FINALIZE_INSTRUCTION: &str = "Convert the conversation and tool findings into a JSON object matching {\"decision\": <RefundIntentDecision>}.";

pub(super) fn finalization_preamble() -> String {
    format!("{SYSTEM_PREAMBLE}{FINALIZE_PREAMBLE_SUFFIX}")
}

fn render_message_parts<T: serde::Serialize>(
    content: &[T],
    format_item: impl Fn(&T, &mut String) -> bool,
) -> String {
    let mut out = String::new();
    for item in content {
        let start_len = out.len();
        if !out.is_empty() {
            out.push('\n');
        }
        let before_item = out.len();
        if format_item(item, &mut out) {
            continue;
        }
        if let Ok(json) = serde_json::to_string(item) {
            out.push_str(&json);
        } else {
            out.truncate(start_len);
            continue;
        }
        if out.len() == before_item {
            out.truncate(start_len);
        }
    }
    out
}

fn render_user_message_text(content: &[UserContent]) -> String {
    use std::fmt::Write as _;
    render_message_parts(content, |item, out| match item {
        UserContent::Text(t) => {
            out.push_str(&t.text);
            true
        }
        UserContent::ToolResult(tr) => {
            let _ = write!(out, "[tool_result {}] ", tr.name.as_str());
            for (idx, c) in tr.content.iter().enumerate() {
                if idx > 0 {
                    out.push(' ');
                }
                if let Some(text) = c.as_text() {
                    out.push_str(text);
                } else if let Ok(json) = serde_json::to_string(c) {
                    out.push_str(&json);
                }
            }
            true
        }
        _ => false,
    })
}

fn render_assistant_message_text(content: &[AssistantContent]) -> String {
    use std::fmt::Write as _;
    render_message_parts(content, |item, out| match item {
        AssistantContent::Text(t) => {
            out.push_str(&t.text);
            true
        }
        AssistantContent::ToolCall(tc) => {
            let _ = write!(
                out,
                "[tool_call {}] {}",
                tc.function.name.as_str(),
                tc.function.arguments_value()
            );
            true
        }
        _ => false,
    })
}

pub(super) fn build_finalization_messages(
    messages: &[Message],
    instruction: &str,
) -> (Vec<Message>, Message) {
    let mut turns: Vec<(TurnRole, String)> = Vec::new();
    for msg in messages {
        let (role, text) = match msg {
            Message::User { content } => (TurnRole::Customer, render_user_message_text(content)),
            Message::Assistant(assistant) => (
                TurnRole::Assistant,
                render_assistant_message_text(&assistant.content),
            ),
            Message::System { content } => (TurnRole::Customer, content.clone()),
        };
        if text.trim().is_empty() {
            continue;
        }
        push_alternating_turn(&mut turns, role, text);
    }

    push_alternating_turn(&mut turns, TurnRole::Customer, instruction.to_owned());

    let mut plain_messages = turns_to_messages(turns);
    let prompt = plain_messages
        .pop()
        .unwrap_or_else(|| Message::user(instruction));
    (plain_messages, prompt)
}

fn parse_decision_slice(slice: &str) -> Option<RefundIntentDecision> {
    RefundIntentDecision::from_json_str(slice).ok()
}

pub(super) fn try_parse_decision(raw_text: &str) -> Option<RefundIntentDecision> {
    let trimmed = raw_text.trim();
    if let Some(parsed) = parse_decision_slice(trimmed) {
        return Some(parsed);
    }
    // Scan balanced JSON objects so prose containing unrelated braces does not defeat extraction.
    let bytes = trimmed.as_bytes();
    let mut start = 0usize;
    while let Some(rel) = trimmed[start..].find('{') {
        let obj_start = start + rel;
        let mut depth = 0usize;
        let mut in_string = false;
        let mut escape = false;
        for (idx, &b) in bytes[obj_start..].iter().enumerate() {
            if in_string {
                if escape {
                    escape = false;
                } else if b == b'\\' {
                    escape = true;
                } else if b == b'"' {
                    in_string = false;
                }
                continue;
            }
            match b {
                b'"' => in_string = true,
                b'{' => depth += 1,
                b'}' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        let candidate = &trimmed[obj_start..=obj_start + idx];
                        if let Some(parsed) = parse_decision_slice(candidate) {
                            return Some(parsed);
                        }
                        break;
                    }
                }
                _ => {}
            }
        }
        start = obj_start + 1;
    }
    None
}

pub(super) fn parse_decision_or_clarify(raw_text: &str) -> RefundIntentDecision {
    if let Some(parsed) = try_parse_decision(raw_text) {
        return parsed;
    }
    warn!("LLM returned non-JSON or invalid RefundIntentDecision; falling back to clarification");
    RefundIntentDecision::NeedClarification {
        missing_fields: vec!["order_no".to_owned(), "reason".to_owned()],
        reply_text: SAFE_FALLBACK_REPLY.to_owned(),
    }
}
