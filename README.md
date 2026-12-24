# Synapse Core – Phase 1: Fiat Gateway Callback Processor

[![codecov](https://codecov.io/gh/Synapse-bridgez/synapse-core/branch/develop/graph/badge.svg)](https://codecov.io/gh/Synapse-bridgez/synapse-core)

Synapse Core is the first component of the Synapse Bridge project. It acts as a **callback processor** for the Stellar Anchor Platform, handling fiat-to-Stellar deposit events. When a user deposits fiat currency (e.g., USD) via an anchor, this service receives a webhook, stores the transaction, and prepares it for the next phases (swap and cross-chain bridging).

This repository is part of the larger Synapse Bridge ecosystem. It is designed to be run alongside the Stellar Anchor Platform and a PostgreSQL database.

## 🧱 Project Structure

```
synapse-core/
├── Cargo.toml # Rust dependencies and workspace config
├── .env.development # Development environment variables (loaded by the app)
├── .env.production # Production environment variables
├── .env.example.failover # Example failover configuration
├── migrations/ # SQL migrations (sqlx)
│ ├── 20250216000000_init.sql
│ ├── 20250217000000_partition_transactions.sql
│ └── ... (other migrations)
├── docs/ # Documentation
│ ├── partitioning.md # Database partitioning guide
│ └── partition_utils.sql # Manual partition management utilities
└── src/
├── main.rs # Entry point, server setup, migrations
├── config.rs # Configuration from environment
├── error.rs # (Planned) Custom error types
├── db/ # Database module
│ ├── mod.rs # Connection pool creation
│ ├── models.rs # Transaction struct and tests
│ ├── queries.rs # Database queries
│ └── partition.rs # Partition management
└── handlers/ # HTTP handlers (e.g. /health, /callback)
└── mod.rs
```

## 🚀 Getting Started

### Prerequisites

- **Rust** (latest stable, 1.84+ recommended) – [Install](https://rustup.rs/)
- **PostgreSQL** 14+ – can be run locally or via Docker (required for native partitioning)
- **Stellar Anchor Platform** (optional for development) – see [anchor platform docs](https://github.com/stellar/anchor-platform)

### Setup

For the full, up-to-date walkthrough (environment files, database, migrations, and running the service), see [docs/setup.md](docs/setup.md).

In short:

1. **Clone the repository**
   ```bash
   git clone https://github.com/synapse-bridgez/synapse-core.git
   cd synapse-core
   ```
2. **Configure the environment**

   The application loads `.env.development` (or `.env.production` for production builds) — see `src/config.rs` and `src/startup.rs` for how the file is selected and parsed. Use `.env.example.failover` as a reference for failover-related settings.

   The core variables are:

   ```
   DATABASE_URL – PostgresSQL connection string (e.g., postgres://synapse:synapse@localhost:5432/synapse)
   SERVER_PORT – Port for the web server (default 3000)
   STELLAR_HORIZON_URL – Stellar Horizon endpoint (e.g., https://horizon-testnet.stellar.org)
   REDIS_URL – Redis connection string (e.g., redis://localhost:6379)
   ```

3. **Start PostgreSQL and Redis** (Docker Compose is recommended):

   ```bash
   docker-compose up -d
   ```

4. **Build and run the service** (migrations run automatically on startup):

   ```bash
   cargo run
   ```

   You should see logs indicating the server started and migrations completed.

**Phase 2 Swap Engine Documentation:**
- [Swap Operator Runbook](docs/swap-operator-runbook.md) — dashboards, alerts, kill switch, stuck orders, escalation
- [Swap Developer Integration Guide](docs/swap-developer-integration-guide.md) — lifecycle, auth, worked example (quote → order), error reference
- [Swap DR Runbook](docs/swap-dr-runbook.md) — backup, restore, and disaster-recovery procedures

### Testing

Create a test database

```bash
docker exec -it synapse-postgres psql -U synapse -c "CREATE DATABASE synapse_test;"
```

Run tests

```bash
DATABASE_URL=postgres://synapse:synapse@localhost:5432/synapse_test cargo test
```

NOTE: Some warnings about unused imports or dead code are expected – they correspond to features planned for future issues.

## 📊 Database Partitioning

The `transactions` table uses time-based partitioning for high-volume scaling:

- **Monthly partitions** by `created_at` timestamp
- **Automatic partition creation** for upcoming months
- **Retention policy** detaches partitions older than 12 months
- **Background maintenance** runs every 24 hours

See [docs/partitioning.md](docs/partitioning.md) for detailed documentation.

### Manual Partition Operations

```sql
-- Create next month's partition
SELECT create_monthly_partition();

-- Detach old partitions (12 months retention)
SELECT detach_old_partitions(12);

-- Run full maintenance
SELECT maintain_partitions();
```

More utilities available in `docs/partition_utils.sql`.

#### 📡 Webhook Endpoint (Under Development)

The main purpose of this service is to receive callbacks from the Stellar Anchor Platform. The endpoint will be:

```text
POST /webhook
```

It expects a JSON payload with an `X-Idempotency-Key` header (typically the `anchor_transaction_id`) to prevent duplicate processing. When implemented, it will store the transaction in the database with status pending.

##### Idempotency Protection

Webhooks are protected against duplicate delivery using Redis-based idempotency:
- Each webhook must include an `X-Idempotency-Key` header
- Duplicate requests within 24 hours return cached responses
- Concurrent requests for the same key return `429 Too Many Requests`
- See [docs/idempotency.md](docs/idempotency.md) for detailed documentation

#### 🔄 Circuit Breaker

The Stellar Horizon client includes a circuit breaker to prevent cascading failures:
- Automatically detects when Horizon API is down or slow
- Fails fast instead of waiting for timeouts
- Configurable failure threshold and reset timeout
- See [docs/circuit-breaker.md](docs/circuit-breaker.md) for detailed documentation

## 🔐 Security Fixes: Tenant Isolation & Auth Hardening

This branch closes an active, unauthenticated cross-tenant data exposure
(`/transactions*`, `/settlements*`, `/ws` resync all returned real,
unscoped data across tenant boundaries), a dead admin quota write path,
missing auth rate limiting on `admin_auth`/`api_key_auth`, and an
unauthenticated, unbounded `/reconnect` session store (removed entirely —
it was never actually connected to the live WebSocket handler).

Root cause of the tenant-isolation gap: every environment this repo
defines connected the app directly as the Postgres `initdb` bootstrap
superuser, which unconditionally bypasses Row-Level Security — so a
correctly-written RLS policy, tenant-context extractor, and scoped-query
helper all existed in the codebase with zero live effect.

Full writeup, evidence, and verification: `docs/postmortem-cross-tenant-leak.md`, `docs/quota-configuration.md`, `docs/auth-rate-limiting.md`.

## 🤝 Contributing

We welcome contributions! Please see [CONTRIBUTING.md](CONTRIBUTING.md) for detailed guidelines on:

- Development setup and workflow
- Code style and conventions
- Testing requirements
- Pull request process
- Architecture Decision Records (ADRs)

**Quick start for contributors:**

1. Fork the repository and create a branch from `develop`
2. Set up your development environment (see [CONTRIBUTING.md](CONTRIBUTING.md))
3. Write clear, tested code following our style guide
4. Ensure all checks pass: `cargo fmt`, `cargo clippy`, `cargo build`, `cargo test`
5. Open a pull request against `develop` with a clear description

See the [open issues](https://github.com/synapse-bridgez/synapse-core/issues) for tasks labeled `phase-1` or `good-first-issue`.

📄 License
This project is licensed under the MIT License. See the LICENSE file for details.

## Handsoff notes

<!-- handsoff-issue-1682 -->
- #1682: Rate-limit error responses do not include a Retry-After header

<!-- handsoff-issue-1879 -->
- #1879: Stellar client turns a malformed response body into a silent empty result

<!-- handsoff-issue-1882 -->
- #1882: Reconnection loop logs the same generic message on every failed attempt

<!-- handsoff-issue-1884 -->
- #1884: `cargo xtask test` gives no way to run a single test file
