#[derive(Debug, Clone)]
pub struct Budget {
    pub max_steps: u32,
    pub max_tool_calls: u32,
}

impl Default for Budget {
    fn default() -> Self {
        Self { max_steps: 32, max_tool_calls: 128 }
    }
}

#[derive(Debug, Default, Clone)]
pub struct BudgetState {
    pub steps: u32,
    pub tool_calls: u32,
    pub stopped: Option<String>,
}

impl BudgetState {
    /// Returns true when another step is allowed.
    pub fn check_step(&mut self, b: &Budget) -> bool {
        if self.steps >= b.max_steps {
            self.stopped = Some("max_steps".into());
            false
        } else {
            self.steps += 1;
            true
        }
    }
    /// Returns true when `n` more tool calls fit in the budget.
    pub fn check_tools(&mut self, b: &Budget, n: u32) -> bool {
        if self.tool_calls + n > b.max_tool_calls {
            self.stopped = Some("max_tool_calls".into());
            false
        } else {
            self.tool_calls += n;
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
}
