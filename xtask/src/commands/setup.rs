use super::run_cmd;
use clap::Args;
use std::thread;
use std::time::Duration;

/// Arguments for `cargo xtask setup`
#[derive(Args)]
pub struct SetupArgs {
    /// Skip starting docker-compose services (useful if they are already running).
    #[arg(long)]
    pub skip_docker: bool,

    /// Skip running database migrations.
    #[arg(long)]
    pub skip_migrations: bool,

    /// Skip seeding initial data.
    #[arg(long)]
    pub skip_seed: bool,

    /// Path to the docker-compose file to use.
    #[arg(long, default_value = "docker-compose.dev.yml")]
    pub compose_file: String,

    /// Overwrite an existing .env.development file.
    #[arg(long)]
    pub force: bool,
}

pub fn run(args: SetupArgs) -> anyhow::Result<()> {
    println!("==> synapse-core setup");

    // Build the env file contents in memory first; only commit it to disk once
    // every preceding step has succeeded so a failed run never leaves a
    // half-written .env.development behind.
    let env_contents = prepare_env_file(args.force)?;

    require_database_url()?;

    if !args.skip_docker {
        start_docker(&args.compose_file)?;
        wait_for_postgres()?;
    }

    if !args.skip_migrations {
        ensure_database_exists()?;
        run_migrations()?;
    }

    if !args.skip_seed {
        seed_data()?;
    }

    if let Some(contents) = env_contents {
        write_env_file(&contents)?;
    }

    println!("\n✓ Setup complete — run `cargo run` to start the server.");
    Ok(())
}

/// Read the `.env.development` template into memory, unless a file already
/// exists and `--force` was not passed. Returns `None` when the write should
/// be skipped.
fn prepare_env_file(force: bool) -> anyhow::Result<Option<String>> {
    let target = std::path::Path::new(".env.development");
    if target.exists() && !force {
        println!(
            "  .env.development already exists — skipped (pass --force to overwrite)."
        );
        return Ok(None);
    }

    let template = std::path::Path::new(".env.development");
    if !template.exists() {
        anyhow::bail!(
            "Template .env.development not found at the repo root. \
             Run `cargo xtask setup` from the repository root."
        );
    }

    let contents = std::fs::read_to_string(template)?;
    Ok(Some(contents))
}

/// Commit the prepared `.env.development` contents to disk.
fn write_env_file(contents: &str) -> anyhow::Result<()> {
    std::fs::write(".env.development", contents)?;
    println!("  Wrote .env.development from template.");
    Ok(())
}

/// Fail fast when `DATABASE_URL` is unset, before any database work starts.
fn require_database_url() -> anyhow::Result<()> {
    match std::env::var("DATABASE_URL") {
        Ok(value) if !value.trim().is_empty() => Ok(()),
        _ => anyhow::bail!(
            "DATABASE_URL is not set. Export it before running `cargo xtask setup` \
             (see docs/setup.md for the expected value)."
        ),
    }
}

fn start_docker(compose_file: &str) -> anyhow::Result<()> {
    println!("\n-- Starting docker-compose services ({compose_file}) --");
    run_cmd(
        "docker",
        &["compose", "-f", compose_file, "up", "-d", "--wait"],
    )
    .map_err(|e| {
        anyhow::anyhow!(
            "step 'start docker-compose services' failed.\n\
             To rerun this step by hand: docker compose -f {compose_file} up -d --wait\n\
             Underlying error: {e}"
        )
    })?;
    Ok(())
}

fn wait_for_postgres() -> anyhow::Result<()> {
    println!("\n-- Waiting for PostgreSQL to be ready --");
    let max_attempts = 20u32;
    for attempt in 1..=max_attempts {
        let status = std::process::Command::new("docker")
            .args(["exec", "synapse-postgres", "pg_isready", "-U", "synapse"])
            .status();

        match status {
            Ok(s) if s.success() => {
                println!("  PostgreSQL is ready.");
                return Ok(());
            }
            _ => {
                println!("  Attempt {attempt}/{max_attempts} — not ready yet, retrying...");
                thread::sleep(Duration::from_secs(3));
            }
        }
    }
    anyhow::bail!("PostgreSQL did not become ready in time.")
}

fn ensure_database_exists() -> anyhow::Result<()> {
    println!("\n-- Ensuring database exists --");
    let output = std::process::Command::new("sqlx")
        .args(["database", "create"])
        .output();

    match output {
        Ok(out) if out.status.success() => {
            println!("  Database created.");
            // Fresh database: the app role script is required for RLS enforcement.
            // Docker init applies it automatically; for local/non-docker setups we
            // surface the exact command instead of silently skipping it.
            let role_script = "scripts/db-init/01-create-app-role.sql";
            if std::path::Path::new(role_script).exists() {
                println!(
                    "  Note: apply the app role (required for RLS) as a superuser if not using docker init:\n    psql \"$DATABASE_URL\" -f {role_script}"
                );
            }
            Ok(())
        }
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr);
            let stdout = String::from_utf8_lossy(&out.stdout);
            let combined = format!("{stderr}\n{stdout}").to_lowercase();
            if combined.contains("already exists") {
                println!("  Database already exists.");
                Ok(())
            } else {
                let db_url = std::env::var("DATABASE_URL").unwrap_or_default();
                let db_name = db_url.rsplit('/').next().unwrap_or("<database>");
                anyhow::bail!(
                    "Database does not exist or could not be created.\n                     sqlx database create failed: {}{}\n                     Create it manually, then rerun `cargo xtask setup`:\n  createdb {}",
                    stderr.trim(),
                    if stdout.trim().is_empty() { String::new() } else { format!("\n{}", stdout.trim()) },
                    db_name
                )
            }
        }
        Err(e) => {
            let db_url = std::env::var("DATABASE_URL").unwrap_or_default();
            let db_name = db_url.rsplit('/').next().unwrap_or("<database>");
            anyhow::bail!(
                "failed to run `sqlx database create` (is sqlx-cli installed?): {e}\n                 Create the database manually, then rerun `cargo xtask setup`:\n  createdb {}",
                db_name
            )
        }
    }
}

fn run_migrations() -> anyhow::Result<()> {
    println!("\n-- Running database migrations --");
    // sqlx migrate run reads DATABASE_URL from the environment.
    run_cmd("sqlx", &["migrate", "run"]).map_err(|e| {
        anyhow::anyhow!(
            "step 'run database migrations' failed.\n\
             To rerun this step by hand: sqlx migrate run\n\
             Underlying error: {e}"
        )
    })?;
    Ok(())
}

fn seed_data() -> anyhow::Result<()> {
    println!("\n-- Seeding initial data --");
    // Feature flags seed — non-fatal if psql is unavailable or row already exists.
    let result = run_cmd(
        "psql",
        &[
            "${DATABASE_URL}",
            "-c",
            "INSERT INTO feature_flags (name, enabled) VALUES ('dev_seed', true) ON CONFLICT DO NOTHING;",
        ],
    );
    if let Err(e) = result {
        println!("  Warning: seed step skipped or failed (non-fatal): {e}");
    }
    println!("  Seed complete.");
    Ok(())
}
