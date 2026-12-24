# Admin endpoint accessibility contract

## Current status

Keyboard and screen-reader clients that render the admin UI need three
facts from every list or status call: how many rows a response can contain,
what order those rows arrive in, and what a failure looks like. The
handlers in `src/handlers/admin/audit.rs`, `src/handlers/admin/locks.rs`,
`src/handlers/admin/quota.rs`, and `src/handlers/admin/reconciliation.rs`
return those facts today, but they do not share one pagination or error
envelope. This document records what each handler actually returns so a
client can announce position and failures consistently.

All of these routes are mounted on `admin_only_routes` in `src/lib.rs` and
require `Authorization: Bearer <ADMIN_API_KEY>`. Operational background for
the locks snapshot and the audit search mount lives in
[admin-locks-endpoint.md](admin-locks-endpoint.md) and
[audit-compliance-admin-endpoints.md](audit-compliance-admin-endpoints.md).

## Shared authentication failures

`admin_auth` (`src/middleware/auth.rs`) runs before every handler below.
A missing or invalid bearer token returns `401 Unauthorized`. Repeated
failed attempts from the same source IP return `429 Too Many Requests`
once the admin auth rate limiter trips. Both responses are a bare status
code: there is no JSON body, no `error` field, and no `code` field. A
client announcing a failure on these routes should treat an empty `401`
or `429` as an authentication failure, not as an application error from
the handler.

Extractor failures (a query string, path UUID, or JSON body that Axum
cannot deserialize) also happen before the handler runs. Those responses
use Axum's default rejection: HTTP `400` with a plain-text body, not the
`AppError` JSON envelope described below.

## `AppError` JSON envelope

Handlers that return `Result<_, AppError>` serialize failures through
`IntoResponse for AppError` in `src/error.rs`:

```json
{
  "error": "Human readable error message",
  "code": "ERR_CATEGORY_NNN",
  "status": 500,
  "timestamp": "2026-04-26T12:00:00+00:00",
  "detail": "Human readable error message",
  "docs_url": "/errors#ERR_CATEGORY_NNN"
}
```

Database and Redis causes are redacted before they reach this body.
`DatabaseError` becomes `"A database error occurred"` with code
`ERR_DATABASE_002`. `Redis` becomes `"A backend service error occurred"`
with code `ERR_REDIS_001`. `NotFound` uses `ERR_NOT_FOUND_001`.
`BadRequest` uses `ERR_BAD_REQUEST_001`. `Internal` uses
`ERR_INTERNAL_001`.

Reconciliation handlers do **not** use this envelope. They return a
one-field object `{ "error": "<message>" }` with no `code`, `status`,
`timestamp`, `detail`, or `docs_url`. A client that always looks for
`code` will miss reconciliation failures unless it also reads `error`
and the HTTP status.

## Summary

| Endpoint | Default page size | Maximum page size | Ordering | Error shape |
|----------|-------------------|-------------------|----------|-------------|
| `GET /admin/audit/search` (JSON) | 50 | 500 (`limit` clamped to `1..=500`) | `timestamp DESC`, then `id DESC` | `AppError` JSON |
| `GET /admin/audit/search?export=true` | 50 | 500 (same clamp; **not** the full result set) | same as JSON | `AppError` JSON; success is `text/csv` |
| `GET /admin/locks` | unbounded — the full snapshot | unbounded | **none** (`HashMap` iteration) | handler always `200`; auth failures as above |
| `GET /admin/quotas` | unbounded — every loaded tenant | unbounded | **none** (`HashMap` iteration) | `AppError` JSON |
| `GET /admin/quotas/:tenant_id` | single object | n/a | n/a | `AppError` JSON |
| `PUT /admin/quotas/:tenant_id` | single object | n/a | n/a | `AppError` JSON |
| `DELETE /admin/quotas/:tenant_id/reset` | single object | n/a | n/a | `AppError` JSON |
| `GET /admin/reconciliation/reports` | 20 | **unbounded** — no server-side clamp | `generated_at DESC` only; ties are unordered | `{ "error": "..." }` |
| `GET /admin/reconciliation/reports/:id` | single object; nested arrays unbounded | unbounded nested arrays | nested arrays keep stored report order | `{ "error": "..." }` |
| `POST /admin/reconciliation/run` | single object | n/a | n/a | `{ "error": "..." }` |

Where a maximum page size does not exist, the table says unbounded. Do
not invent a page size the handler does not enforce.

## `GET /admin/audit/search`

Handler: `src/handlers/admin/audit.rs`. Query: `search_audit_logs` in
`src/db/queries.rs`.

```
GET /admin/audit/search?actor=<name>&action=<action>&entity_type=<type>&from_date=<iso8601>&to_date=<iso8601>&limit=<n>&cursor=<opaque>
Authorization: Bearer <admin key>
```

### Page size

- Default `limit` is **50** (`default_limit` in `audit.rs`).
- The handler then applies `q.limit.clamp(1, 500)`, so the **maximum
  page size is 500**. A requested `limit` of `0` or a negative value
  becomes `1`. A requested `limit` above `500` becomes `500`.
- JSON success body: `{ "total": <count>, "data": [...], "next_cursor": <string|null> }`.
  `total` is the filtered row count **ignoring the cursor**, so a client
  can announce "showing N of `total`" from the first page onward.
- `next_cursor` is set when `data.len()` equals the clamped `limit`. A
  `null` cursor means this page was shorter than `limit`. When the last
  page happens to be exactly `limit` rows, `next_cursor` is still
  non-null; the following request returns an empty `data` array and a
  `null` cursor.
- Pass `next_cursor` back as `?cursor=`. An invalid or undecodable
  cursor is treated as **no cursor** (first page), not as an error.

### Ordering

Rows are ordered `timestamp DESC, id DESC`. The cursor is the last
row's `(timestamp, id)`. Newer events come first. Position within a
page is stable for a given filter set as long as the client walks
`next_cursor` rather than inventing offsets.

### CSV export

`?export=true` returns `text/csv; charset=utf-8` with
`Content-Disposition: attachment; filename="audit_logs.csv"`. The same
filters and the same `limit.clamp(1, 500)` apply. Export is **not**
unbounded and does **not** stream the full filtered result set: at most
500 rows are written, using the request's clamped `limit` (default 50).
There is no `next_cursor` on the CSV response.

### Error response shape

Database failures become `AppError::DatabaseError`, serialized as the
`AppError` envelope with HTTP `500`, code `ERR_DATABASE_002`, and the
redacted message `"A database error occurred"`. CSV serialization
failures become `AppError::Internal` (HTTP `500`, `ERR_INTERNAL_001`).
Invalid query values that fail Axum extraction return plain-text `400`.

## `GET /admin/locks`

Handler: `src/handlers/admin/locks.rs`. The handler snapshots
`lock_manager::lock_registry()` and wraps that snapshot. It does **not**
return the snapshot array as the top-level body.

```
GET /admin/locks
Authorization: Bearer <admin key>
```

Success `200`:

```json
{
  "active_locks": [
    {
      "resource": "processor:leader",
      "token": "...",
      "acquired_at": 1714132800,
      "ttl_secs": 30,
      "expected_duration_secs": 30,
      "overdue": false
    }
  ],
  "total": 1,
  "overdue": 0
}
```

### Page size

**Unbounded.** There is no `limit`, `offset`, or cursor. The handler
returns every lock currently in the in-process registry. `total` is
`active_locks.len()`. `overdue` is the count of entries whose refreshed
`overdue` flag is true. An empty registry is a `200` with
`"active_locks": []`, `"total": 0`, `"overdue": 0`.

### Ordering

**No ordering guarantee.** `LockRegistry::snapshot` iterates
`HashMap::values()`. The sequence of `active_locks` can change between
requests even when the set of locks does not. A client must not announce
"lock 2 of N" from array index alone; identify a row by `token` or
`resource`, and use `total` / `overdue` for counts.

`overdue` on each entry is recomputed at snapshot time:
`held_secs > expected_duration_secs * 2`.

### Error response shape

The handler itself has no error path: a successful auth check always
yields `200`. Failures a client can observe on this route are the shared
`401` / `429` authentication responses (empty body).

## Quota endpoints

Handler: `src/handlers/admin/quota.rs`.

### `GET /admin/quotas`

```
GET /admin/quotas
Authorization: Bearer <admin key>
```

Success `200` is a **bare JSON array** of tenant views, not an object
with `data` / `total`:

```json
[
  {
    "tenant_id": "550e8400-e29b-41d4-a716-446655440000",
    "name": "acme",
    "rate_limit_per_minute": 100,
    "quota_status": {
      "limit": 100,
      "used": 12,
      "remaining": 88,
      "reset_in_seconds": 41
    }
  }
]
```

`quota_status` is `null` when the Redis usage check fails for that
tenant; the list call still returns `200`.

**Page size: unbounded.** Every tenant currently in
`AppState.tenant_configs` is included. There is no `limit` or cursor.

**Ordering: none.** The handler iterates `HashMap` entries. Array order
is not stable across requests. Identify a row by `tenant_id`.

**Error response shape:** constructing the Redis quota manager can fail
with `AppError::Redis` — HTTP `500`, `AppError` envelope, code
`ERR_REDIS_001`, message `"A backend service error occurred"`.

### `GET /admin/quotas/:tenant_id`

Single `TenantQuotaView` object (same fields as one list item). No list,
so page size and ordering do not apply.

Unknown tenant: `AppError::NotFound("tenant not found")` — HTTP `404`,
code `ERR_NOT_FOUND_001`. Redis manager construction: same `ERR_REDIS_001`
shape as the list endpoint. A non-UUID path segment is an Axum plain-text
`400`.

### `PUT /admin/quotas/:tenant_id`

Body: `{ "custom_limit": <u32> }`. Success `200`:

```json
{
  "message": "quota updated",
  "tenant_id": "550e8400-e29b-41d4-a716-446655440000",
  "rate_limit_per_minute": 250
}
```

Errors use the `AppError` envelope:

- unknown tenant → `404`, `ERR_NOT_FOUND_001`, `"Not found: tenant not found"`
- missing `custom_limit` → `400`, `ERR_BAD_REQUEST_001`
- database failure → `500`, `ERR_DATABASE_002`, redacted message
- decode / validation failure from the update query → `400`, `ERR_BAD_REQUEST_001`

A JSON body Axum cannot parse is a plain-text extractor `400`, not
`AppError`.

### `DELETE /admin/quotas/:tenant_id/reset`

Success `200`: `{ "message": "quota reset", "tenant_id": "<uuid>" }`.
This handler does not look the tenant up first. Redis failures use the
`AppError` envelope: HTTP `500`, `ERR_REDIS_001`.

## Reconciliation endpoints

Handler: `src/handlers/admin/reconciliation.rs`, nested at
`/admin/reconciliation`.

These handlers return `impl IntoResponse` and build error bodies
themselves. Failures are `{ "error": "<message>" }` plus the HTTP
status. They do not include `code` or the rest of the `AppError`
envelope.

### `GET /admin/reconciliation/reports`

```
GET /admin/reconciliation/reports?limit=<n>&offset=<n>
Authorization: Bearer <admin key>
```

Success `200`:

```json
{
  "reports": [ ... ],
  "total": 42,
  "limit": 20,
  "offset": 0
}
```

**Default page size: 20** (`default_limit` / `query.limit.unwrap_or(20)`).
Default `offset` is `0`.

**Maximum page size: unbounded.** The handler does not clamp `limit`.
Whatever integer the client sends is bound into `LIMIT $1`. There is no
server-side cap analogous to audit search's 500.

**Ordering:** `ORDER BY generated_at DESC`. Newest reports first. There
is no secondary sort key, so two reports with the same `generated_at`
have **no guaranteed relative order**.

`total` is `SELECT COUNT(*) FROM reconciliation_reports`. If that count
query fails, the handler substitutes `0` and still returns `200` with
the page of reports. A client announcing "N of `total`" should treat
`total: 0` with a non-empty `reports` array as a failed count, not as
an empty collection.

List query failure: HTTP `500`, `{ "error": "Failed to retrieve reconciliation reports" }`.

### `GET /admin/reconciliation/reports/:id`

Success `200` is one report object. Nested arrays
`missing_on_chain`, `orphaned_payments`, and `amount_mismatches` are
**unbounded** — the full stored arrays, with no page size. Their order
is the order stored in `report_json`.

- missing id → HTTP `404`, `{ "error": "Reconciliation report not found" }`
- stored JSON that fails to parse → HTTP `500`, `{ "error": "Failed to parse reconciliation report" }`
- database failure → HTTP `500`, `{ "error": "Failed to retrieve reconciliation report" }`

### `POST /admin/reconciliation/run`

Body: `{ "account": "<stellar account>", "period_hours": <optional i32> }`.
`period_hours` defaults to `24`. Success `200`:
`{ "message": "Reconciliation completed successfully", "report": { ...summary } }`.

- empty `account` → HTTP `400`, `{ "error": "account is required" }`
- reconcile failure → HTTP `500`, `{ "error": "Reconciliation failed: <detail>" }`
- store failure → HTTP `500`, `{ "error": "Failed to store reconciliation report" }`

## What this means for an accessible client

- Announce list position from fields the handler actually returns:
  audit search has `total`, `data.length`, and `next_cursor`;
  reconciliation reports have `total`, `limit`, `offset`, and
  `reports.length`; locks have `total` and `overdue`; quota list has
  only the array length.
- Do not announce a stable ordinal on `GET /admin/locks` or
  `GET /admin/quotas`. Those arrays have no ordering guarantee.
- Treat audit `limit` as clamped to `1..=500` (default 50). Treat
  reconciliation `limit` as default 20 with **no maximum**. Treat locks
  and quota list as unbounded full snapshots.
- On audit, locks, and quota routes, read `error` (and `code` when
  present) from the `AppError` envelope, except for empty-body `401` /
  `429` from `admin_auth` and plain-text extractor `400`s.
- On reconciliation routes, read the single `error` string and the HTTP
  status. Do not require `code`.
- CSV export of audit search is a file download of at most the clamped
  page, not a paginated JSON list and not a full dump.
