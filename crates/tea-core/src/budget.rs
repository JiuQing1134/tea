#[derive(Debug, Clone, Default)]
pub struct Budget {
    /// Maximum model steps for a turn. `0` means unlimited — the per-step
    /// timeout (`RunConfig::step_timeout_ms`) is the only default limiter.
    pub max_steps: u32,
    /// Maximum tool calls for a turn. `0` means unlimited.
    pub max_tool_calls: u32,
}

#[derive(Debug, Default, Clone)]
pub struct BudgetState {
    pub steps: u32,
    pub tool_calls: u32,
    pub stopped: Option<String>,
}

impl BudgetState {
    /// Returns true when another step is allowed. `max_steps == 0` means
    /// unlimited.
    pub fn check_step(&mut self, b: &Budget) -> bool {
        if b.max_steps > 0 && self.steps >= b.max_steps {
            self.stopped = Some("max_steps".into());
            false
        } else {
            self.steps += 1;
            true
        }
    }
    /// Returns true when `n` more tool calls fit in the budget.
    /// `max_tool_calls == 0` means unlimited.
    pub fn check_tools(&mut self, b: &Budget, n: u32) -> bool {
        if b.max_tool_calls > 0 && self.tool_calls.saturating_add(n) > b.max_tool_calls {
            self.stopped = Some("max_tool_calls".into());
            false
        } else {
            self.tool_calls = self.tool_calls.saturating_add(n);
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn step_budget() {
        let b = Budget { max_steps: 2, max_tool_calls: 10 };
        let mut s = BudgetState::default();
        assert!(s.check_step(&b));
        assert!(s.check_step(&b));
        assert!(!s.check_step(&b));
        assert_eq!(s.stopped.as_deref(), Some("max_steps"));
    }

    #[test]
    fn tool_budget() {
        let b = Budget { max_steps: 2, max_tool_calls: 3 };
        let mut s = BudgetState::default();
        assert!(s.check_tools(&b, 2));
        assert!(!s.check_tools(&b, 2));
        assert_eq!(s.stopped.as_deref(), Some("max_tool_calls"));
    }

    #[test]
    fn default_budget_is_unlimited() {
        let b = Budget::default();
        assert_eq!(b.max_steps, 0);
        assert_eq!(b.max_tool_calls, 0);
        let mut s = BudgetState::default();
        for _ in 0..1000 {
            assert!(s.check_step(&b));
        }
        assert_eq!(s.steps, 1000);
        assert!(s.check_tools(&b, 1000));
        assert_eq!(s.tool_calls, 1000);
        assert!(s.stopped.is_none());
    }

    #[test]
    fn zero_limits_mean_unlimited() {
        let b = Budget { max_steps: 0, max_tool_calls: 0 };
        let mut s = BudgetState::default();
        for i in 1..=500 {
            assert!(s.check_step(&b));
            assert_eq!(s.steps, i);
        }
        assert!(s.check_tools(&b, u32::MAX / 2));
        assert!(s.stopped.is_none());
    }
}
