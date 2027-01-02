//! A call that took too long must not change files afterwards: its result has
//! already said that nothing happened.

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;

const WAITING: u8 = 0;
const CHANGING: u8 = 1;
const GIVEN_UP: u8 = 2;

/// Lets either the call change files or its caller stop waiting for it,
/// whichever comes first.
#[derive(Debug, Clone, Default)]
pub struct ChangeGate(Arc<AtomicU8>);

impl ChangeGate {
    /// The call is about to change files. `false`: it must not any more.
    pub fn begin(&self) -> bool {
        self.0.compare_exchange(WAITING, CHANGING, Ordering::SeqCst, Ordering::SeqCst) != Err(GIVEN_UP)
    }

    /// Nobody waits for the call any more. `false`: it has begun to change files.
    pub fn give_up(&self) -> bool {
        self.0.compare_exchange(WAITING, GIVEN_UP, Ordering::SeqCst, Ordering::SeqCst) != Err(CHANGING)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whoever_comes_first_decides() {
        let gate = ChangeGate::default();
        assert!(gate.begin() && gate.begin() && !gate.give_up());
        let gate = ChangeGate::default();
        assert!(gate.give_up() && gate.give_up() && !gate.begin());
    }
}
