# Audit & Compliance Admin Endpoints

This document describes the admin endpoints used to inspect audit and
compliance data.

## `GET /admin/compliance`

Returns compliance records, optionally filtered by status.

### Query parameters

| Parameter | Type   | Required | Description                                              |
|-----------|--------|----------|----------------------------------------------------------|
| `status`  | string | No       | Filter records by compliance status. See accepted values. |
| `limit`   | number | No       | Maximum number of records to return.                     |
| `offset`  | number | No       | Number of records to skip.                               |

### Accepted `status` values

The `status` filter is validated against the known compliance statuses. Any
other value is rejected with `400 Bad Request` and an error message listing
the accepted values.

- `pending`
- `in_review`
- `approved`
- `rejected`
- `expired`

### Responses

- `200 OK` — a list of compliance records matching the filter.
- `400 Bad Request` — the `status` value is not one of the accepted values
  above. The error message names the allowed values.

## `GET /admin/audit`

Returns audit log records using cursor-based pagination. Results are returned
in a stable order and clients step through the list by passing the
`next_cursor` value from one response as the `cursor` query parameter of the
next request.

### Query parameters

| Parameter | Type   | Required | Description                                                                                   |
|-----------|--------|----------|-----------------------------------------------------------------------------------------------|
| `limit`   | number | No       | Maximum number of records to return per page. Defaults to `50`; values above `200` are capped to `200`. |
| `cursor`  | string | No       | Opaque cursor identifying the position to resume from. Omit to start from the first page.    |

The `limit` value must be a positive integer. If it is omitted, the default
page size of `50` is used. If it exceeds the maximum page size of `200`, it is
clamped to `200` rather than rejected.

The `cursor` value is opaque to clients and must be passed back exactly as it
was received in a previous response's `next_cursor` field. An invalid or
malformed cursor is rejected with `400 Bad Request`.

### Responses

- `200 OK` — a page of audit log records together with pagination metadata:

```json
{
  "records": [],
  "next_cursor": "eyJpZCI6MTIzfQ"
}
```

| Field         | Type           | Description                                                                                     |
|---------------|----------------|-------------------------------------------------------------------------------------------------|
| `records`     | array          | The audit log records for this page, at most `limit` entries.                                   |
| `next_cursor` | string \| null | Cursor to pass as `cursor` to fetch the next page. `null` when there are no more records.       |

- `400 Bad Request` — the `cursor` value is malformed or the `limit` value is
  not a valid positive integer.

### Paginating through results

1. Request `GET /admin/audit` with no `cursor` to fetch the first page.
2. If the response contains a non-null `next_cursor`, request
   `GET /admin/audit?cursor=<next_cursor>` to fetch the next page.
3. Repeat until `next_cursor` is `null`, which indicates the end of the list.

## Bulk status endpoint

> **Note:** The bulk status endpoint (`POST /admin/bulk-status`) returns `200 OK` on full success, `207 Multi-Status` for partial failures, and `400 Bad Request` / `403 Forbidden` for invalid input or missing admin scope. See `src/handlers/admin/bulk_status.rs` for the implementation and `docs/api-reference.md` for the full request/response schema.



