//! Pure helpers for LLM call diagnostics: timeout formatting, slow-call detection,
//! provider error classification and prompt-size estimation.

use std::time::Duration;

use rig_core::completion::Message;

use crate::guardrails::SYSTEM_PREAMBLE;

pub(super) fn format_timeout(timeout: Duration) -> String {
    if timeout.subsec_nanos() == 0 {
        format!("{}s", timeout.as_secs())
    } else {
        format!("{}ms", timeout.as_millis())
    }
}

pub(super) fn is_slow_call(elapsed: Duration, timeout: Duration) -> bool {
    timeout >= Duration::from_secs(2) && elapsed.saturating_mul(2) >= timeout
}

pub(super) fn is_auth_error(err: &rig_core::error::ProviderError) -> bool {
    let report = err.report();
    matches!(report.http_status, Some(401 | 403))
}

pub(super) fn is_model_not_found_error(err: &rig_core::error::ProviderError) -> bool {
    let report = err.report();
    if report.http_status == Some(404) {
        return true;
    }
    if let Some(code) = report.code.as_deref() {
        let lower = code.to_ascii_lowercase();
        if lower == "model_not_found" || lower == "not_found" {
            return true;
        }
    }
    let lower_msg = report.message.to_ascii_lowercase();
    lower_msg.contains("model_not_found")
        || (lower_msg.contains("model") && lower_msg.contains("not found"))
        || lower_msg.contains("does not exist")
}

struct ByteCounter(usize);

impl std::io::Write for ByteCounter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0 += buf.len();
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub(super) fn estimate_prompt_bytes(messages: &[Message]) -> usize {
    let mut counter = ByteCounter(0);
    let _ = serde_json::to_writer(&mut counter, messages);
    SYSTEM_PREAMBLE.len() + counter.0
}
