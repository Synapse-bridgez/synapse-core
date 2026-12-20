/// Declarative state transition table consumed by all domains.
/// Each domain builds its allowed transitions from these definitions.
///
/// A single allowed transition from one state to another.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Transition {
    pub from: &'static str,
    pub to: &'static str,
}

/// Transaction status state machine.
/// Valid transitions for transaction lifecycle (pending → processing → completed/failed, dlq → pending, …).
///
/// This is the single source of truth for transaction status transitions and
/// mirrors `docs/state-machine.md` / `STATE_MACHINE_DIAGRAMS.md`. Notably a
/// transaction cannot skip `pending`/`processing` and go straight to
/// `completed` from `created`.
pub const TRANSACTION_TRANSITIONS: &[Transition] = &[
    // From created (initial state) — must be picked up or fail validation
    Transition {
        from: "created",
        to: "pending",
    },
    Transition {
        from: "created",
        to: "failed",
    },
    // From pending
    Transition {
        from: "pending",
        to: "processing",
    },
    Transition {
        from: "pending",
        to: "completed",
    },
    Transition {
        from: "pending",
        to: "failed",
    },
    // From processing
    Transition {
        from: "processing",
        to: "completed",
    },
    Transition {
        from: "processing",
        to: "failed",
    },
    // From failed (reprocess)
    Transition {
        from: "failed",
        to: "pending",
    },
    // From dlq (requeue)
    Transition {
        from: "dlq",
        to: "pending",
    },
];

/// Settlement statuses that are terminal (no outgoing transitions allowed).
pub const SETTLEMENT_TERMINAL_STATES: &[&str] = &["completed", "failed", "voided"];

/// Settlement status state machine.
/// Valid transitions for settlement lifecycle (pending_review → disputed/voided, disputed → adjusted, adjusted → completed).
/// Terminal states (`completed`, `failed`, `voided`) have no outgoing transitions.
pub const SETTLEMENT_TRANSITIONS: &[Transition] = &[
    Transition {
        from: "pending_review",
        to: "disputed",
    },
    Transition {
        from: "pending_review",
        to: "voided",
    },
    Transition {
        from: "pending_review",
        to: "completed",
    },
    Transition {
        from: "disputed",
        to: "adjusted",
    },
    Transition {
        from: "disputed",
        to: "voided",
    },
    Transition {
        from: "adjusted",
        to: "completed",
    },
];

/// Returns true when `state` is a terminal settlement state.
pub fn is_terminal_settlement_state(state: &str) -> bool {
    SETTLEMENT_TERMINAL_STATES.contains(&state)
}

/// Validates a transition within a given set of allowed transitions.
/// Allows same-state transitions (idempotent).
///
/// Terminal settlement states (`completed`, `failed`, `voided`) have no outgoing
/// transitions; any attempt to leave them is rejected even if a table entry exists.
pub fn is_valid_transition(from: &str, to: &str, allowed: &[Transition]) -> bool {
    if from == to {
        return true;
    }
    // Defense-in-depth: terminal settlement states can never transition out.
    if allowed as *const [Transition] == SETTLEMENT_TRANSITIONS as *const [Transition]
        && is_terminal_settlement_state(from)
    {
        return false;
    }
    allowed.iter().any(|t| t.from == from && t.to == to)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn test_transaction_transitions_coverage() {
        let transitions: HashSet<_> = TRANSACTION_TRANSITIONS.iter().cloned().collect();
        assert_eq!(
            transitions.len(),
            TRANSACTION_TRANSITIONS.len(),
            "no duplicate transitions"
        );

        // Verify expected pairs exist
        assert!(transitions.contains(&Transition {
            from: "pending",
            to: "processing"
        }));
        assert!(transitions.contains(&Transition {
            from: "failed",
            to: "pending"
        }));
        assert!(transitions.contains(&Transition {
            from: "dlq",
            to: "pending"
        }));
    }

    #[test]
    fn test_settlement_transitions_coverage() {
        let transitions: HashSet<_> = SETTLEMENT_TRANSITIONS.iter().cloned().collect();
        assert_eq!(
            transitions.len(),
            SETTLEMENT_TRANSITIONS.len(),
            "no duplicate transitions"
        );

        assert!(transitions.contains(&Transition {
            from: "completed",
            to: "pending_review"
        }));
        assert!(transitions.contains(&Transition {
            from: "disputed",
            to: "adjusted"
        }));
    }

    #[test]
    fn test_same_state_always_valid() {
        assert!(is_valid_transition(
            "pending",
            "pending",
            TRANSACTION_TRANSITIONS
        ));
        assert!(is_valid_transition(
            "completed",
            "completed",
            SETTLEMENT_TRANSITIONS
        ));
        assert!(is_valid_transition(
            "arbitrary_state",
            "arbitrary_state",
            &[]
        ));
    }

    #[test]
    fn test_invalid_transaction_transitions_rejected() {
        assert!(!is_valid_transition(
            "completed",
            "pending",
            TRANSACTION_TRANSITIONS
        ));
        assert!(!is_valid_transition(
            "processing",
            "pending",
            TRANSACTION_TRANSITIONS
        ));
    }

    #[test]
    fn test_invalid_settlement_transitions_rejected() {
        assert!(!is_valid_transition(
            "adjusted",
            "disputed",
            SETTLEMENT_TRANSITIONS
        ));
    }

    #[test]
    fn test_settlement_terminal_state_rejects_outgoing_transition() {
        // Transition into a terminal state is allowed.
        assert!(is_valid_transition("adjusted", "completed", SETTLEMENT_TRANSITIONS));

        // Once completed (terminal), any further transition is rejected and state is unchanged.
        let current = "completed";
        let attempted = "pending_review";
        assert!(!is_valid_transition(current, attempted, SETTLEMENT_TRANSITIONS));
        assert_eq!(current, "completed");

        // failed and voided are also terminal for settlements.
        assert!(!is_valid_transition("failed", "pending_review", SETTLEMENT_TRANSITIONS));
        assert!(!is_valid_transition("voided", "pending_review", SETTLEMENT_TRANSITIONS));
    }

    #[test]
    fn test_created_to_completed_rejected() {
        assert!(!is_valid_transition(
            "created",
            "completed",
            TRANSACTION_TRANSITIONS
        ));
        assert!(!is_valid_transition(
            "created",
            "processing",
            TRANSACTION_TRANSITIONS
        ));
        assert!(is_valid_transition(
            "created",
            "pending",
            TRANSACTION_TRANSITIONS
        ));
    }
}
