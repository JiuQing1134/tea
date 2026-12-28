use std::collections::HashMap;

/// Tracks identical failures so the harness can escalate after 2 occurrences (§4 D3, §16.3).
#[derive(Default, Debug)]
pub struct AttemptLedger {
    failures: HashMap<String, u32>,
}

impl AttemptLedger {
    pub fn signature(name: &str, args: &serde_json::Value, code: &str) -> String {
        format!("{name}|{code}|{args}")
    }

    pub fn record_failure(&mut self, sig: &str) -> u32 {
        let c = self.failures.entry(sig.to_string()).or_insert(0);
        *c += 1;
        *c
    }

    pub fn clear(&mut self, sig: &str) {
        self.failures.remove(sig);
    }

    pub fn failures(&self, sig: &str) -> u32 {
        self.failures.get(sig).copied().unwrap_or(0)
    }

    /// Same-layer retries capped at 2 (§16.3 escalation ladder).
    pub fn should_escalate(&self, sig: &str) -> bool {
        self.failures(sig) >= 2
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escalation_after_two() {
        let mut l = AttemptLedger::default();
        let sig = AttemptLedger::signature("read", &serde_json::json!({"path": "x"}), "timeout");
        assert_eq!(l.record_failure(&sig), 1);
        assert!(!l.should_escalate(&sig));
        assert_eq!(l.record_failure(&sig), 2);
        assert!(l.should_escalate(&sig));
        l.clear(&sig);
        assert!(!l.should_escalate(&sig));
    }
}
