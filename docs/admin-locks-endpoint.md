# Admin Locks Endpoint

The `/admin/locks` endpoint exposes the current lock state for the admin
dashboard. It is served by the admin handlers in `src/handlers/admin/locks.rs`.

## Endpoints

The handler currently exposes a single endpoint. No request body is accepted;
any payload sent with the request is ignored.

### `GET /admin/locks`

Returns the current lock state as a JSON object.

**Response: `200 OK`**

| Field | Type | Description |
| --- | --- | --- |
| `active_locks` | array | One entry per active lock. Each entry is an object with an `owner` field plus the flattened `LockSnapshot` fields listed below. |
| `total` | integer | Number of entries in `active_locks`. |
| `overdue` | integer | Number of active locks whose `overdue` flag is `true`. |

Each element of `active_locks` contains:

| Field | Type | Description |
| --- | --- | --- |
| `owner` | string | Identifier of the lock owner. |
| `resource` | string | The locked resource. |
| `token` | string | The lock token. |
| `acquired_at` | string | Timestamp when the lock was acquired. |
| `ttl_secs` | integer | Time-to-live of the lock, in seconds. |
| `expected_duration_secs` | integer | Expected duration of the work holding the lock, in seconds. |
| `overdue` | boolean | Whether the lock has exceeded its expected duration. |
| `aria_label` | string | Human-readable label for the lock, suitable for screen readers. |

**Example request**

```bash
curl -sS \
  -H "Authorization: Bearer $ADMIN_API_KEY" \
  http://localhost:8080/admin/locks
```

**Example response**

```json
{
  "active_locks": [
    {
      "owner": "worker-7",
      "resource": "repo:acme/widgets",
      "token": "9f2c1a7e4b",
      "acquired_at": "2024-05-01T12:00:00Z",
      "ttl_secs": 300,
      "expected_duration_secs": 120,
      "overdue": false,
      "aria_label": "Lock on repo:acme/widgets held by worker-7"
    }
  ],
  "total": 1,
  "overdue": 0
}
```

## Authentication

Admin routes, including `/admin/locks`, require an `Authorization` header of
the form `Authorization: Bearer <key>`. The key is validated by the middleware
in `src/middleware/auth.rs` against the `SecretsStore` (rotation-aware, so
previously issued keys remain valid until they are retired) or, as a fallback,
against the `ADMIN_API_KEY` environment variable.

| Status | Condition |
| --- | --- |
| `401 Unauthorized` | The `Authorization` header is missing, malformed, or the key is not valid. |
| `429 Too Many Requests` | The per-IP admin auth rate limiter has tripped. |

When `ADMIN_AUTH_RATE_LIMIT_MODE=shadow` is set, the rate limiter only logs
would-be rejections and does not return `429`.

## Keyboard navigation

The admin dashboard surfaces three endpoints — `/admin/audit`,
`/admin/locks`, and `/admin/quota` — and each is reachable without a
pointing device. The guidance below applies to the dashboard views that
render these endpoints; the JSON payloads themselves are unchanged.

### Focus order

Focus moves in a single, predictable sequence so screen-reader users can
build a mental model of the page:

1. **Page heading** — announces the endpoint name (`Audit`, `Locks`, or
   `Quota`) and its current status.
2. **Summary region** — the live status line for the endpoint
   (`/admin/audit`: recent event count; `/admin/locks`: number of active
   locks; `/admin/quota`: current usage against the limit).
3. **Primary table or list** — the records returned by the endpoint.
   Rows are focusable and announced with their column headers.
4. **Row actions** — per-row controls (for example, releasing a lock on
   `/admin/locks` or refreshing a quota entry on `/admin/quota`).
5. **Pagination / refresh controls** — the trailing controls for the
   region.

Focus never jumps backwards within a region, and each region is wrapped
in a landmark so it can be skipped with the screen reader's landmark
navigation.

### Shortcuts

| Key | Action |
| --- | --- |
| `Tab` / `Shift+Tab` | Move forward / backward through the focus order above. |
| `Enter` | Activate the focused control (open a row, release a lock, refresh). |
| `Space` | Toggle selection on a focusable row. |
| `Arrow Up` / `Arrow Down` | Move between rows inside the primary table or list. |
| `Home` / `End` | Jump to the first / last row in the current table or list. |
| `Esc` | Close an open row detail or dismiss a confirmation dialog and return focus to the originating row. |

### Per-endpoint notes

- **`/admin/audit`** — the audit table is read-only; `Enter` on a row
  expands the full event detail. Focus returns to the row on `Esc`.
- **`/admin/locks`** — the list is read-only; the handler exposes no release
  action, so rows have no per-row controls. `Enter` on a row expands the full
  lock detail and `Esc` returns focus to the row.
- **`/admin/quota`** — quota rows expose an inline refresh action; after
  it completes, the status line is announced via a live region without
  moving focus.

All shortcuts are documented in the dashboard's help panel, which is
itself reachable as the final stop in the focus order.
