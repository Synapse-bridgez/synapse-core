# State Machines

This document is the canonical reference for transaction and settlement state and transition names in Synapse Core. Every name below matches the string values in `src/validation/state_machine.rs` and `src/validation/state_transitions.rs`.

Visual diagrams live in [`STATE_MACHINE_DIAGRAMS.md`](../STATE_MACHINE_DIAGRAMS.md). That file points here for the authoritative tables.

Same-state transitions (`X → X`) are always valid (idempotent) for both machines and are omitted from the tables.

---

# Transaction State Machine

Transaction status updates are guarded by `validate_status_transition(from, to)` in `src/validation/state_machine.rs`. Allowed pairs come from `TRANSACTION_TRANSITIONS` in `src/validation/state_transitions.rs`.

## State Diagram

```mermaid
stateDiagram-v2
    [*] --> pending: Webhook received

    pending --> processing: Processor picks up transaction
    pending --> completed: Direct completion (account monitor)
    pending --> failed: Validation or processing error

    processing --> completed: Processing successful
    processing --> failed: Processing error

    failed --> pending: Reprocess
    dlq --> pending: Requeue from DLQ

    completed --> [*]
```

## States

Transaction states: `pending`, `processing`, `completed`, `failed`, `dlq`.

### pending
**Initial state** — Transaction created and awaiting processing.

**Entry conditions:**
- Webhook received with valid payload
- Transaction reprocessed (`failed → pending`)
- Transaction requeued from the DLQ (`dlq → pending`)

**Exit transitions:**
- → `processing`: Processor picks up the transaction
- → `completed`: Direct completion (e.g., account monitor matches payment)
- → `failed`: Validation or processing error

**Database field:** `status = 'pending'`

---

### processing
**Intermediate state** — Transaction is actively being processed.

**Entry conditions:**
- Processor picks up a `pending` transaction

**Exit transitions:**
- → `completed`: Processing pipeline succeeds
- → `failed`: Processing pipeline fails

**Database field:** `status = 'processing'`

---

### completed
**Terminal state** — Transaction successfully processed and verified.

**Entry conditions:**
- Processing pipeline completes successfully
- Account monitor matches an incoming payment to a pending transaction

**Exit transitions:** None (terminal state)

**Database field:** `status = 'completed'`

---

### failed
**Error state** — Transaction failed and may be reprocessed.

**Entry conditions:**
- Processing error occurred at any stage

**Exit transitions:**
- → `pending`: Reprocess

**Database field:** `status = 'failed'`

---

### dlq
**Dead-letter state** — Transaction parked after repeated failures.

**Entry conditions:**
- Transaction exhausted its retry budget and was moved to the DLQ

**Exit transitions:**
- → `pending`: Requeue from the DLQ (`dlq → pending`)

**Database field:** `status = 'dlq'`

---

## Transition Validation

All status updates are guarded by `validate_status_transition(from, to) -> Result<(), AppError>` in `src/validation/state_machine.rs`.

Invalid transitions return `AppError::InvalidStatusTransition` (HTTP 400, code `ERR_TRANSACTION_005`).

### Valid Transaction Transitions

| From        | To          | Trigger                                 |
|-------------|-------------|-----------------------------------------|
| pending     | processing  | Processor picks up transaction          |
| pending     | completed   | Account monitor direct completion       |
| pending     | failed      | Validation or processing error          |
| processing  | completed   | Processing pipeline success             |
| processing  | failed      | Processing pipeline error               |
| failed      | pending     | Reprocess                               |
| dlq         | pending     | Requeue from DLQ                        |

### Invalid Transitions (examples)

| From        | To          | Reason                                  |
|-------------|-------------|-----------------------------------------|
| completed   | pending     | Terminal state — cannot be reversed     |
| completed   | processing  | Terminal state — cannot be reversed     |
| completed   | failed      | Terminal state — cannot be reversed     |
| processing  | pending     | Must complete or fail, not revert       |
| failed      | processing  | Must go through pending first           |
| failed      | completed   | Must go through pending first           |
| dlq         | processing  | Must go through pending first           |
| dlq         | completed   | Must go through pending first           |
| dlq         | failed      | Must go through pending first           |

---

# Settlement State Machine

Settlement status updates are validated with `is_valid_transition(from, to, SETTLEMENT_TRANSITIONS)` in `src/validation/state_transitions.rs`. The settlement service consumes that table from `src/services/settlement.rs`.

## State Diagram

```mermaid
stateDiagram-v2
    [*] --> completed: Settlement recorded

    completed --> pending_review: Flagged for review

    pending_review --> disputed: Discrepancy found
    pending_review --> voided: Cancelled during review
    pending_review --> completed: Review cancelled

    disputed --> adjusted: Amount corrected
    disputed --> voided: Cancelled due to dispute

    adjusted --> completed: Adjustment finalized

    voided --> [*]
```

## States

Settlement states: `completed`, `pending_review`, `disputed`, `adjusted`, `voided`.

### completed
**Settled state** — Settlement recorded. A completed settlement may be flagged for review.

**Entry conditions:**
- Settlement created
- Review cancelled (`pending_review → completed`)
- Adjustment finalized (`adjusted → completed`)

**Exit transitions:**
- → `pending_review`: Settlement flagged for manual review

**Database field:** `status = 'completed'`

---

### pending_review
**Review state** — Settlement is under manual review.

**Entry conditions:**
- Completed settlement flagged for review (`completed → pending_review`)

**Exit transitions:**
- → `disputed`: Discrepancy found during review
- → `voided`: Settlement cancelled during review
- → `completed`: Review cancelled; settlement confirmed

**Database field:** `status = 'pending_review'`

---

### disputed
**Dispute state** — A discrepancy was found during review.

**Entry conditions:**
- Review opened a dispute (`pending_review → disputed`)

**Exit transitions:**
- → `adjusted`: Dispute resolved by adjusting the amount
- → `voided`: Dispute resolved by voiding the settlement

**Database field:** `status = 'disputed'`

---

### adjusted
**Adjustment state** — Settlement amount was corrected after a dispute.

**Entry conditions:**
- Dispute resolved by adjustment (`disputed → adjusted`)

**Exit transitions:**
- → `completed`: Adjustment applied

**Database field:** `status = 'adjusted'`

---

### voided
**Terminal state** — Settlement cancelled. Linked transactions are released.

**Entry conditions:**
- Cancelled during review (`pending_review → voided`)
- Cancelled due to dispute (`disputed → voided`)

**Exit transitions:** None (terminal state)

**Database field:** `status = 'voided'`

---

## Transition Validation

### Valid Settlement Transitions

| From            | To              | Trigger                                      |
|-----------------|-----------------|----------------------------------------------|
| completed       | pending_review  | Settlement flagged for manual review         |
| pending_review  | disputed        | Discrepancy found during review              |
| pending_review  | voided          | Settlement cancelled during review           |
| pending_review  | completed       | Review cancelled; settlement confirmed       |
| disputed        | adjusted        | Settlement amount corrected                  |
| disputed        | voided          | Settlement cancelled due to dispute          |
| adjusted        | completed       | Adjusted settlement finalized                |

### Invalid Transitions (examples)

| From            | To              | Reason                                       |
|-----------------|-----------------|----------------------------------------------|
| voided          | pending_review  | Terminal state — cannot be reversed          |
| voided          | completed       | Terminal state — cannot be reversed          |
| adjusted        | disputed        | Must finalize to completed, not reopen       |
| disputed        | pending_review  | Dispute resolves to adjusted or voided       |
| disputed        | completed       | Must go through adjusted first               |
| completed       | disputed        | Must go through pending_review first         |
| completed       | voided          | Must go through pending_review first         |

---

## Code References

### Validation Function
- `src/validation/state_machine.rs` — `validate_status_transition(from, to)`
- `src/validation/state_transitions.rs` — `TRANSACTION_TRANSITIONS`, `SETTLEMENT_TRANSITIONS`, `is_valid_transition(from, to, allowed)`

### Status Update Sites
- `src/services/transaction_processor.rs` — `CompleteStage::execute()` (pending/processing → completed)
- `src/services/transaction_processor.rs` — `requeue_dlq()` (failed → pending, dlq → pending)
- `src/services/account_monitor.rs` — `process_payment()` (pending → completed)
- `src/services/settlement.rs` — `update_status()` (settlement transitions)

### Database Schema
- `migrations/20250216000000_init.sql` — `status VARCHAR(20) NOT NULL DEFAULT 'pending'`
- `migrations/20260220143500_transaction_dlq.sql` — DLQ table

---

## Error Handling

Invalid transaction transitions return:

```json
{
  "error": "Invalid status transition: Cannot transition from 'completed' to 'pending'",
  "code": "ERR_TRANSACTION_005",
  "status": 400
}
```
