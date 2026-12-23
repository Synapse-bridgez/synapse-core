use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::cmp::Reverse;
use std::path::{Path, PathBuf};
use std::process::Command;
use tokio::fs;
use tokio::io::AsyncWriteExt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BackupType {
    Hourly,
    Daily,
    Monthly,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupMetadata {
    pub filename: String,
    pub backup_type: BackupType,
    pub timestamp: DateTime<Utc>,
    pub size_bytes: u64,
    pub compressed: bool,
    pub encrypted: bool,
    pub checksum: String,
}

/// Structured report of a backup whose on-disk checksum does not match the
/// checksum recorded in its `.meta` sidecar. Names the failing file and both
/// the expected and actual checksums so callers can log/alert on the details
/// instead of a bare boolean.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChecksumMismatch {
    pub filename: String,
    pub expected_checksum: String,
    pub actual_checksum: String,
}

impl std::fmt::Display for ChecksumMismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Backup integrity check failed for {}: checksum mismatch (expected: {}, actual: {})",
            self.filename, self.expected_checksum, self.actual_checksum
        )
    }
}

impl std::error::Error for ChecksumMismatch {}

/// Outcome of a backup verification run, as persisted on the verification
/// record. A run that fails during restore must be recorded as `Failed` with
/// the restore error message rather than being marked `Verified`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VerificationStatus {
    Verified,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerificationRecord {
    pub filename: String,
    pub status: VerificationStatus,
    pub error: Option<String>,
    pub verified_at: DateTime<Utc>,
}

pub struct BackupService {
    database_url: String,
    backup_dir: PathBuf,
    encryption_key: Option<String>,
}

impl BackupService {
    pub fn new(database_url: String, backup_dir: PathBuf, encryption_key: Option<String>) -> Self {
        Self {
            database_url,
            backup_dir,
            encryption_key,
        }
    }

    /// Persist the outcome of a verification run for `filename`. A failed run
    /// stores the restore error message so the failure is visible on the
    /// verification record instead of being silently dropped.
    pub async fn record_verification(
        &self,
        filename: &str,
        status: VerificationStatus,
        error: Option<String>,
    ) -> Result<VerificationRecord> {
        let record = VerificationRecord {
            filename: filename.to_string(),
            status,
            error,
            verified_at: Utc::now(),
        };

        let record_path = self.backup_dir.join(format!("{filename}.verify.json"));
        let serialized = serde_json::to_string_pretty(&record)
            .context("Failed to serialize verification record")?;
        fs::write(&record_path, serialized)
            .await
            .with_context(|| {
                format!(
                    "Failed to persist verification record {}",
                    record_path.display()
                )
            })?;

        match status {
            VerificationStatus::Verified => {
                tracing::info!("Backup verification passed for {filename}");
            }
            VerificationStatus::Failed => {
                tracing::error!(
                    "Backup verification failed for {filename}: {}",
                    error.as_deref().unwrap_or("unknown error")
                );
            }
        }

        Ok(record)
    }

    pub async fn create_backup(&self, backup_type: BackupType) -> Result<BackupMetadata> {
        // Ensure backup directory exists
        fs::create_dir_all(&self.backup_dir)
            .await
            .context("Failed to create backup directory")?;

        let timestamp = Utc::now();
        let filename = self.generate_filename(backup_type, timestamp);
        let backup_path = self.backup_dir.join(&filename);
        let temp_path = self.backup_dir.join(format!("{filename}.tmp"));

        // Run pg_dump
        tracing::info!("Running pg_dump for {:?} backup", backup_type);
        self.run_pg_dump(&temp_path).await?;

        // Compress the backup
        tracing::info!("Compressing backup");
        let compressed_path = self.compress_backup(&temp_path).await?;

        // Encrypt if key is provided
        let final_path = if self.encryption_key.is_some() {
            tracing::info!("Encrypting backup");
            self.encrypt_backup(&compressed_path).await?
        } else {
            compressed_path
        };

        // Move to final location
        fs::rename(&final_path, &backup_path)
            .await
            .context("Failed to move backup to final location")?;

        // Calculate checksum
        let checksum = self.calculate_checksum(&backup_path).await?;

        // Get file size
        let metadata = fs::metadata(&backup_path)
            .await
            .context("Failed to get backup file metadata")?;

        let backup_metadata = BackupMetadata {
            filename,
            backup_type,
            timestamp,
            size_bytes: metadata.len(),
            compressed: true,
            encrypted: self.encryption_key.is_some(),
            checksum,
        };

        // Save metadata
        self.save_metadata(&backup_metadata).await?;

        tracing::info!("Backup created successfully: {}", backup_metadata.filename);

        Ok(backup_metadata)
    }

    pub async fn list_backups(&self) -> Result<Vec<BackupMetadata>> {
        let mut backups = Vec::new();

        if !self.backup_dir.exists() {
            return Ok(backups);
        }

        let mut entries = fs::read_dir(&self.backup_dir)
            .await
            .context("Failed to read backup directory")?;

        while let Some(entry) = entries.next_entry().await? {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };

            if name.ends_with(".meta") {
                // A checksum/metadata sidecar that cannot be read is a
                // verification failure, not a file to skip. Propagate the
                // underlying IO/parse error so callers surface it.
                let metadata = self.load_metadata(&path).await?;
                backups.push(metadata);
                continue;
            }

            // A backup artifact with no checksum sidecar cannot be verified.
            // Treat the missing checksum file as an error (names the path).
            let is_backup_artifact = name.ends_with(".sql.gz")
                || name.ends_with(".sql.gz.enc")
                || (name.starts_with("backup_") && !name.ends_with(".tmp"));
            if is_backup_artifact {
                let meta_path = path.with_extension("meta");
                if !meta_path.exists() {
                    // Read the missing sidecar so the OS error is preserved.
                    fs::read_to_string(&meta_path).await.with_context(|| {
                        format!(
                            "Failed to read metadata file {}",
                            meta_path.display()
                        )
                    })?;
                }
            }
        }

        // Sort by timestamp descending
        backups.sort_by_key(|b| Reverse(b.timestamp));

        Ok(backups)
    }

    pub async fn restore_backup(&self, filename: &str) -> Result<()> {
        let backup_path = self.backup_dir.join(filename);

        if !backup_path.exists() {
            anyhow::bail!("Backup file not found: {filename}");
        }

        // Load and verify metadata
        let meta_path = backup_path.with_extension("meta");
        let metadata = self.load_metadata(&meta_path).await?;

        tracing::info!("Verifying backup integrity");
        self.verify_backup(&backup_path, &metadata).await?;

        let temp_dir = self.backup_dir.join("restore_temp");
        fs::create_dir_all(&temp_dir)
            .await
            .context("Failed to create temp directory")?;

        let mut current_path = backup_path.clone();

        // Decrypt if encrypted
        if metadata.encrypted {
            tracing::info!("Decrypting backup");
            current_path = self.decrypt_backup(&current_path, &temp_dir).await?;
        }

        // Decompress
        tracing::info!("Decompressing backup");
        let sql_path = self.decompress_backup(&current_path, &temp_dir).await?;

        // Restore to database
        tracing::info!("Restoring to database");
        self.run_pg_restore(&sql_path).await?;

        // Cleanup temp directory
        fs::remove_dir_all(&temp_dir)
            .await
            .context("Failed to cleanup temp directory")?;

        tracing::info!("Backup restored successfully");

        Ok(())
    }

    pub async fn apply_retention_policy(&self) -> Result<()> {
        let backups = self.list_backups().await?;

        let mut hourly_backups = Vec::new();
        let mut daily_backups = Vec::new();
        let mut monthly_backups = Vec::new();

        for backup in backups {
            match backup.backup_type {
                BackupType::Hourly => hourly_backups.push(backup),
                BackupType::Daily => daily_backups.push(backup),
                BackupType::Monthly => monthly_backups.push(backup),
            }
        }

        // Keep last 24 hourly
        self.apply_retention(&hourly_backups, 24).await?;

        // Keep last 30 daily
        self.apply_retention(&daily_backups, 30).await?;

        // Keep last 12 monthly
        self.apply_retention(&monthly_backups, 12).await?;

        Ok(())
    

/* … truncated 9606 chars — edit only what you need near the top … */
