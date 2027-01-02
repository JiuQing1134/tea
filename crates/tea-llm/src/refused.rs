//! Settings that a model does not take.
//!
//! Some models choose their temperature themselves, and some know the limit for
//! a reply by another name. The provider says so when it refuses a request.
//! Then the request is worth another try, and later ones do without.

use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

#[derive(Debug, Clone, Copy, Default)]
struct Refused {
    temperature: bool,
    max_tokens: bool,
}

/// What each model has refused since the program started.
#[derive(Debug, Default)]
pub(crate) struct Refusals(Mutex<HashMap<String, Refused>>);

impl Refusals {
    fn models(&self) -> MutexGuard<'_, HashMap<String, Refused>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Change a request so that its model takes it.
    pub(crate) fn apply(&self, body: &mut Value) {
        let refused = body["model"].as_str().and_then(|model| self.models().get(model).copied()).unwrap_or_default();
        let Some(body) = body.as_object_mut() else { return };
        if refused.temperature {
            body.remove("temperature");
        }
        if refused.max_tokens {
            if let Some(limit) = body.remove("max_tokens") {
                body.insert("max_completion_tokens".into(), limit);
            }
        }
    }

    /// Learn from a request that was refused. Whether it helps to send it again.
    pub(crate) fn learn(&self, sent: &Value, error: &str) -> bool {
        let error = error.to_ascii_lowercase();
        let temperature = sent.get("temperature").is_some() && error.contains("temperature");
        let max_tokens = sent.get("max_tokens").is_some() && error.contains("max_completion_tokens");
        if let Some(model) = sent["model"].as_str().filter(|_| temperature || max_tokens) {
            let mut models = self.models();
            let refused = models.entry(model.to_string()).or_default();
            refused.temperature |= temperature;
            refused.max_tokens |= max_tokens;
        }
        temperature || max_tokens
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The words of OpenAI and of Kimi.
    #[test]
    fn a_setting_is_left_out_after_it_was_refused() {
        let refusals = Refusals::default();
        let request = |model: &str| {
            let mut body = json!({"model": model, "temperature": 0.0, "max_tokens": 2048});
            refusals.apply(&mut body);
            body
        };
        let error = "Unsupported value: 'temperature' does not support 0 with this model. Only the default (1) value is supported.";
        assert!(refusals.learn(&request("gpt"), error));
        assert_eq!(request("gpt"), json!({"model": "gpt", "max_tokens": 2048}));
        assert!(!refusals.learn(&request("gpt"), error), "nothing is left to change");

        let error = "Unsupported parameter: 'max_tokens' is not supported with this model. Use 'max_completion_tokens' instead.";
        assert!(refusals.learn(&request("gpt"), error));
        assert_eq!(request("gpt"), json!({"model": "gpt", "max_completion_tokens": 2048}));
        assert!(!refusals.learn(&request("gpt"), error));

        // Another model is not affected.
        assert_eq!(request("kimi"), json!({"model": "kimi", "temperature": 0.0, "max_tokens": 2048}));
        // Both of two requests at the same time are worth another try.
        let (one, other) = (request("kimi"), request("kimi"));
        assert!([one, other].iter().all(|sent| refusals.learn(sent, "invalid temperature: only 1 is allowed for this model")));
        assert_eq!(request("kimi"), json!({"model": "kimi", "max_tokens": 2048}));
    }

    #[test]
    fn other_errors_change_nothing() {
        let refusals = Refusals::default();
        let sent = json!({"model": "m", "max_tokens": 99_999});
        for error in ["max_tokens is too large: 99999. This model supports at most 16384 completion tokens", "invalid temperature", "model not found"] {
            assert!(!refusals.learn(&sent, error), "{error}");
        }
        let mut body = sent.clone();
        refusals.apply(&mut body);
        assert_eq!(body, sent);
    }
}
