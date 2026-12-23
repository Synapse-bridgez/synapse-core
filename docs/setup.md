# Synapse Core — Setup Guide

This guide walks through setting up a local development environment, running the service, and deploying with Docker.

> For an overview of the system design and module responsibilities, see [architecture.md](architecture.md).

---

## Automated Setup (Recommended)

The fastest way to get started is the setup script, which handles prerequisites checking, environment configuration, Docker services, migrations, and a health check in one command:

```bash
./scripts/setup.sh
```

To wipe all existing data and start completely fresh:

```bash
./scripts/setup.sh --reset
```

The script will:
- Verify Rust, Docker, and `psql` are installed
- Copy `.env.example.failover` → `.env` if no `.env` exists
- Start PostgreSQL and Redis via Docker Compose
- Wait for both services to pass their health checks
- Install `sqlx-cli` if needed and run all migrations
- Print next steps to start the server

If you prefer to set things up manually, follow the steps below.

### `cargo xtask setup`

You can also bootstrap the environment with the xtask command:

```bash
cargo xtask setup
```

This copies the repository's `.env.development` template into place. If a
`.env.development` file already exists, setup leaves it untouched and prints a
short note saying it was skipped, so your local database URL and port
customisations are preserved. To overwrite an existing file, pass `--force`:

```bash
cargo xtask setup --force
```

`.env.development` is only written once every setup step has succeeded. If a
step fails partway through, no `.env.development` is left behind, so you can
fix the problem and re-run `cargo xtask setup` to get the same result as a
fresh clone.

---

## Prerequisites

| Tool        | Version        | Installation                               |
|-------------|----------------|--------------------------------------------|
| Rust        | 1.84+ (stable) | [rustup.rs](https://rustup.rs/)            |
| PostgreSQL  | 14+            | Via Docker (recommended) or native install |
| Docker      | 20+            | [docker.com](https://docs.docker.com/get-docker/) |
| sqlx-cli    | 0.7+           | `cargo install sqlx-cli`                   |

---

## 1. Clone the Repository

```bash
git clone https://github.com/synapse-bridgez/synapse-core.git
cd synapse-core
```

> **Contributing?** Fork the repository and clone your fork instead, then work from the `develop` branch. `CONTRIBUTING.md` requires all contributions to be made against `develop`, so branch from it and open your pull request against it:
>
> ```bash
> git checkout develop
> git pull origin develop
> git checkout -b feat/your-feature
> ```
>
> Cloning only to run the service locally does not need a branch change.

---

## 2. Environment Variables

Copy the example env file and customize:

```bash
cp .env.example .env
```

| Variable              | Required | Default | Description                          |
|-----------------------|----------|---------|--------------------------------------|
| `DATABASE_URL`        | ✅       | —       | PostgreSQL connection string         |
| `SERVER_PORT`         | ❌       | `3000`  | Port for the HTTP server             |
| `STELLAR_HORIZON_URL` | ✅       | —       | Stellar Horizon API endpoint         |

**Example `.env`:**

```env
SERVER_PORT=3000
DATABASE_URL=postgres://synapse:synapse@localhost:5432/synapse
STELLAR_HORIZON_URL=https://horizon-testnet.stellar.org
```

> The table above covers only the most common settings. For the complete list of
> environment variables read by the service — including types, defaults, and
> required/optional status — see the
> [Configuration Reference](configuration-reference.md).

### Multi-Region Failover Configuration

`.env.example.failover` is an alternative example env file for deployments that use a
primary/replica database setup. In addition to the standard variables, it documents the
optional `DATABASE_REPLICA_URL` (read-only replica) and includes commented examples for
AWS RDS Multi-AZ, Google Cloud SQL, and self-hosted streaming replication.

Use it instead of `.env.example` when you want read-replica routing:

```bash
# Local development: copy it as your env file
cp .env.example.failover .env

# Docker Compose: pass it explicitly
docker compose --env-file .env.example.failover up -d
```

If `DATABASE_REPLICA_URL` is left unset, all queries are routed to the primary database.
See [database_failover.md](database_failover.md) for the full failover architecture,
routing rules, and reconnection behavior.

---

## 3. Database Setup

### Option A: Docker (Recommended)

Start a PostgreSQL container:

```bash
docker run --name synapse-postgres \
  -e POSTGRES_USER=synapse \
  -e POSTGRES_PASSWORD=synapse \
  -e POSTGRES_DB=synapse \
  -p 5432:5432 \
  -d postgres:14-alpine
```

Verify it's running:

```bash
docker exec -it synapse-postgres pg_isready -U synapse
```

### Option B: Native PostgreSQL

If you have PostgreSQL installed locally:

```bash
createuser synapse --password  # enter "synapse" when prompted
createdb synapse --owner=synapse
```

Update `DATABASE_URL` in `.env` to match your local credentials.

---

## 4. Run Database Migrations

Migrations run **automatically** when the app starts. To run them manually:

```bash
cargo install sqlx-cli  # if not already installed
sqlx migrate run
```

The migration file `migrations/20250216000000_init.sql` creates the `transactions` table and indexes. See [architecture.md](architecture.md) for the full schema.

---

## 5. Build & Run

### Development

```bash
cargo run
```

You should see output like:

```
INFO  synapse_core > Database migrations completed
INFO  synapse_core > listening on 0.0.0.0:3000
```

### Release Build

```bash
cargo build --release
./target/release/synapse-core
```

### Verify

```bash
curl http://localhost:3000/health
# => OK
```

---

## 6. Running Tests

### Create a Test Database

```bash
docker exec -it synapse-postgres psql -U synapse -c "CREATE DATABASE synapse_test;"
```

### Run Tests

```bash
DATABASE_URL=postgres://synapse:synapse@localhost:5432/synapse_test cargo test
```

> **Note:** Some warnings about unused imports or dead code are expected — they correspond to features planned for future issues.

### Lint & Format

```bash
cargo fmt -- --check   # check formatting
cargo fmt              # auto-format
cargo clippy           # lint
```

---

## 7. Docker Compose (Full Stack)

Spin up both PostgreSQL and the application:

```bash
docker compose up --build
```

This starts:

| Service  | Container           | Port  | Description             |
|----------|---------------------|-------|-------------------------|
| postgres | `synapse-postgres`  | 5432  | PostgreSQL 14 Alpine    |
| app      | `synapse-app`       | 3000  | synapse-core server     |

The app waits for PostgreSQL's health check to pass before starting. Migrations run automatically on boot.

To stop:

```bash
docker compose down
```

To also remove the database volume:

```bash
docker compose down -v
```

---

## 8. Docker Compose (Development — Hot Reload)

The dev compose file mounts source code as volumes and uses `cargo-watch` to rebuild on file changes.

```bash
docker compose -f docker-compose.dev.yml up
```

On the first run, the app container waits for the Postgres healthcheck (`pg_isready`) to pass before starting, so you won't hit a connection error while the database is still initializing.

This starts:

| Service  | Container              | Port  | Description                          |
|----------|------------------------|-------|--------------------------------------|
| postgres | `synapse-postgres-dev` | 5432  | PostgreSQL 14 Alpine                 |
| redis    | `synapse-redis-dev`    | 6379  | Redis 7 Alpine                       |
| adminer  | `synapse-adminer`      | 8080  | Adminer database UI                  |
| app      | `synapse-app-dev`      | 3000  | synapse-core with hot-reload         |

**Hot reload:** Any change to a file under `src/` or `migrations/` triggers an automatic recompile and restart via `cargo-watch`. The first startup is slow (compiling from scratch); subsequent reloads are fast.

**Database UI:** Open [http://localhost:8080](http://localhost:8080

/* … truncated 4418 chars — edit only what you need near the top … */
