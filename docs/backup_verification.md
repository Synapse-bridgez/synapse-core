# Backup Verification

This document describes how the weekly `BackupVerificationJob` verifies
backups, what it records on success and failure, and how it relates to the
original checksum-only decision in
[ADR-006](adr/006-backup-verification-checksum-only.md).

The authoritative source for everything below is
`src/services/backup_verification_job.rs`.

## How verification works

`BackupVerificationJob::execute` runs the following steps, in order:

1. **List backups.** The job asks `BackupService` for the available backups.
   If there are none, it records a `no_backups` result and returns without
   error.
2. **Select the latest backup.** The most recent backup is chosen for
   verification.
3. **Verify the checksum.** The job calls
   `BackupService::verify_backup_checksum`, which loads the backup's `.meta`
   sidecar, recomputes the checksum of the backup file, and compares the two.
4. **Record the outcome.** The job emits the `backup_verification_total`
   counter (labeled `result`: `success`, `failure`, or `no_backups`) and the
   `backup_verification_duration_ms` histogram on every run.

On success, the job logs that the latest backup passed checksum verification
and records `result="success"`. On failure, it logs the error returned by
`verify_backup_checksum` and records `result="failure"`.

## What verification does and does not prove

Verification is **checksum-only**. The job never decrypts, decompresses,
restores, or touches any database. It proves the backup file was not
corrupted at rest; it does not prove the backup is restorable (for example,
a `pg_dump`/`psql` version mismatch or an internal SQL error would not be
caught by a checksum).

This matches the decision recorded in
[ADR-006: Backup verification is checksum-only, not restore-and-verify](adr/006-backup-verification-checksum-only.md).

### Divergence from ADR-006

ADR-006 describes the job as calling `verify_backup_checksum` and recording
the `backup_verification_total` and `backup_verification_duration_ms`
metrics. The current implementation additionally handles the empty-backup
case explicitly with a `no_backups` result label, and selects the latest
backup before verifying it. No restore step has been added since the ADR was
accepted; the known limitation (checksum-only cannot prove restorability)
still applies.

## Failure handling

The job surfaces failures from the following sources:

- **Listing backups fails** — the error from `BackupService` is returned and
  the run is recorded as `result="failure"`.
- **No backups available** — not an error; recorded as
  `result="no_backups"`.
- **Checksum verification fails** — `verify_backup_checksum` returns an error
  when the `.meta` sidecar is missing or unreadable, or when the recomputed
  checksum does not match the recorded one. The job logs the error and
  records `result="failure"`.

In all failure cases the `backup_verification_duration_ms` metric is still
recorded so slow or failing runs remain observable.

## References

- `src/services/backup_verification_job.rs`
- `src/services/backup.rs` (`verify_backup_checksum`, `restore_backup`)
- [ADR-006: Backup verification is checksum-only, not restore-and-verify](adr/006-backup-verification-checksum-only.md)
