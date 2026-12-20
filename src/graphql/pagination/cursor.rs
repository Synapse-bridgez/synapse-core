//! Cursor-based pagination implementation

use crate::graphql::pagination::{DEFAULT_PAGE_SIZE, MAX_PAGE_SIZE};
use base64::{engine::general_purpose::STANDARD, Engine};

/// Error message returned when a cursor is malformed or cannot be used.
const INVALID_CURSOR_ERROR: &str = "Invalid cursor format";

/// Cursor-based pagination parameters
#[derive(Debug, Clone)]
pub struct CursorPagination {
    /// Cursor to start after (base64 encoded)
    pub after: Option<String>,
    /// Cursor to start before (base64 encoded)
    pub before: Option<String>,
    /// Maximum number of items to return
    pub first: Option<i64>,
    /// Maximum number of items to return (backwards)
    pub last: Option<i64>,
    /// Decoded value of `after`, computed once at construction time
    pub decoded_after: Option<String>,
    /// Decoded value of `before`, computed once at construction time
    pub decoded_before: Option<String>,
}

impl CursorPagination {
    /// Creates a new cursor pagination with validation
    pub fn new(
        after: Option<String>,
        before: Option<String>,
        first: Option<i64>,
        last: Option<i64>,
    ) -> Result<Self, String> {
        Self::new_with_sort(after, before, first, last, None)
    }

    /// Creates a new cursor pagination and validates that any cursor carrying a
    /// sort key was minted for the same ordering requested by the caller.
    ///
    /// Legacy cursors without a sort key are accepted (missing sort key is treated
    /// as "unspecified") so existing clients do not break on deploy.
    pub fn new_with_sort(
        after: Option<String>,
        before: Option<String>,
        first: Option<i64>,
        last: Option<i64>,
        expected_sort: Option<&str>,
    ) -> Result<Self, String> {
        // Validate that both first and last are not specified
        if first.is_some() && last.is_some() {
            return Err("Cannot specify both 'first' and 'last'".to_string());
        }

        // Validate first/last values. Values exceeding MAX_PAGE_SIZE are not an
        // error — they are clamped to the maximum by `page_size()`.
        if let Some(f) = first {
            if f < 0 {
                return Err("'first' must be non-negative".to_string());
            }
        }

        if let Some(l) = last {
            if l < 0 {
                return Err("'last' must be non-negative".to_string());
            }
        }

        // Decode cursors once; the decoded values are reused by the offset
        // helper instead of re-parsing the raw cursor string.
        let decoded_after = match after {
            Some(ref a) => Some(Self::decode_cursor_with_sort(a, expected_sort)?.0),
            None => None,
        };
        let decoded_before = match before {
            Some(ref b) => Some(Self::decode_cursor_with_sort(b, expected_sort)?.0),
            None => None,
        };

        Ok(Self {
            after,
            before,
            first,
            last,
            decoded_after,
            decoded_before,
        })
    }

    /// Validates cursor format (must be valid base64)
    fn validate_cursor(cursor: &str) -> Result<(), String> {
        STANDARD
            .decode(cursor)
            .map_err(|_| INVALID_CURSOR_ERROR.to_string())?;
        Ok(())
    }

    /// Encodes a value as a cursor
    pub fn encode_cursor(value: &str) -> String {
        Self::encode_cursor_with_sort(value, None)
    }

    /// Encodes a value as a cursor, embedding the sort key used for the query.
    /// A cursor carrying a sort key is rejected when decoded against a different
    /// ordering. Legacy cursors without a sort key remain accepted.
    pub fn encode_cursor_with_sort(value: &str, sort_key: Option<&str>) -> String {
        match sort_key {
            Some(sort) if !sort.is_empty() => {
                // v2 envelope: "v2\x1f<sort>\x1f<value>"
                STANDARD.encode(format!("v2\x1f{}\x1f{}", sort, value))
            }
            _ => STANDARD.encode(value),
        }
    }

    /// Encodes a value as a cursor scoped to a tenant.
    ///
    /// The tenant id is embedded in the payload so that a cursor minted for one
    /// tenant cannot be replayed against another.
    pub fn encode_tenant_cursor(tenant_id: &str, value: &str) -> String {
        Self::encode_tenant_cursor_with_sort(tenant_id, value, None)
    }

    /// Encodes a tenant-scoped cursor that also carries the sort key it was minted for.
    pub fn encode_tenant_cursor_with_sort(
        tenant_id: &str,
        value: &str,
        sort_key: Option<&str>,
    ) -> String {
        match sort_key {
            Some(sort) if !sort.is_empty() => {
                // v2 envelope: "v2\x1f<sort>\x1f<tenant>\x1f<value>"
                STANDARD.encode(format!("v2\x1f{}\x1f{}\x1f{}", sort, tenant_id, value))
            }
            _ => STANDARD.encode(format!("{}:{}", tenant_id, value)),
        }
    }

    /// Decodes a cursor to its original value
    pub fn decode_cursor(cursor: &str) -> Result<String, String> {
        Ok(Self::decode_cursor_with_sort(cursor, None)?.0)
    }

    /// Decodes a cursor and validates the embedded sort key against the expected ordering.
    /// Returns the decoded value and the embedded sort key (if any).
    ///
    /// Legacy cursors without a sort key are accepted (missing sort key is treated as
    /// "unspecified"). A cursor whose sort key does not match the expected ordering is
    /// rejected with a clear error.
    pub fn decode_cursor_with_sort(
        cursor: &str,
        expected_sort: Option<&str>,
    ) -> Result<(String, Option<String>), String> {
        let decoded_bytes = STANDARD
            .decode(cursor)
            .map_err(|_| INVALID_CURSOR_ERROR.to_string())?;
        let decoded = String::from_utf8(decoded_bytes)
            .map_err(|_| "Cursor contains invalid UTF-8".to_string())?;

        if let Some(rest) = decoded.strip_prefix("v2\x1f") {
            let mut parts = rest.splitn(2, '\x1f');
            let sort_key = parts.next().unwrap_or_default().to_string();
            let value = parts
                .next()
                .ok_or_else(|| INVALID_CURSOR_ERROR.to_string())?
                .to_string();
            if let Some(expected) = expected_sort {
                if sort_key != expected {
                    return Err(format!(
                        "cursor sort key mismatch: expected '{}', got '{}'",
                        expected, sort_key
                    ));
                }
            }
            return Ok((value, Some(sort_key)));
        }

        // Legacy cursor: no sort key embedded.
        Ok((decoded, None))
    }

    /// Decodes a tenant-scoped cursor, verifying that the tenant embedded in the
    /// cursor matches the tenant on the current request.
    ///
    /// Returns the invalid-cursor error on any mismatch so that a cursor from
    /// one tenant is never silently used to return another tenant's page.
    pub fn decode_tenant_cursor(cursor: &str, request_tenant: &str) -> Result<String, String> {
        Self::decode_tenant_cursor_with_sort(cursor, request_tenant, None)
    }

    /// Decodes a tenant-scoped cursor, validating tenant ownership and (when present)
    /// the embedded sort key against the expected ordering.
    pub fn decode_tenant_cursor_with_sort(
        cursor: &str,
        request_tenant: &str,
        expected_sort: Option<&str>,
    ) -> Result<String, String> {
        let (decoded, sort_key) = Self::decode_cursor_with_sort(cursor, None)?;
        // Validate sort key against the payload (v2 carries it; legacy is unspecified).
        if let (Some(expected), Some(actual)) = (expected_sort, sort_key.as_deref()) {
            if actual != expected {
                return Err(format!(
                    "cursor sort key mismatch: expected '{}', got '{}'",
                    expected, actual
                ));
            }
        }

        // v2 tenant envelope stores "tenant\x1fvalue" as the value when sort is present.
        if sort_key.is_some() {
            let (cursor_tenant, value) = decoded
                .split_once('\x1f')
                .ok_or_else(|| INVALID_CURSOR_ERROR.to_string())?;
            if cursor_tenant != request_tenant {
                return Err(INVALID_CURSOR_ERROR.to_string());
            }
            return Ok(value.to_string());
        }

        // Legacy tenant cursor format: "tenant:value"
        let (cursor_tenant, value) = decoded
            .split_once(':')
            .ok_or_else(|| INVALID_CURSOR_ERROR.to_string())?;
        if cursor_tenant != request_tenant {
            return Err(INVALID_CURSOR_ERROR.to_string());
        }
        Ok(value.to_string())
    }

    /// Gets the effective page size
    pub fn page_size(&self) -> i64 {
        self.first
            .or(self.last)
            .unwrap_or(DEFAULT_PAGE_SIZE)
            .min(MAX_PAGE_SIZE)
    }

    /// Checks if pagination is forward (using 'after')
    pub fn is_forward(&self) -> bool {
        self.first.is_some() || (self.last.is_none() && self.after.is_some())
    }

    /// Checks if pagination is backward (using 'before')
    pub fn is_backward(&self) -> bool {
        self.last.is_some()
    }

    /// Builds a human-readable, screen-reader friendly description of a page.
    ///
    /// `item_count` is the number of items in the current page and
    /// `total_count` is the total number of items when known.
    pub fn describe_page(&self, item_count: usize, total_count: Option<i64>) -> String {
        if item_count == 0 {
            return match total_count {
                Some(total) => format!("No results on this page. {total} total results."),
                None => "No results on this page.".to_string(),
            };
        }

        let start = self.offset_hint() + 1;
        let end = self.offset_hint() + item_count as i64;

        match total_count {
            Some(total) => format!("Showing items {start} to {end} of {total} total results."),
            None => format!("Showing items {start} to {end}."),
        }
    }

    /// Best-effort zero-based offset of the current page.
    ///
    /// Cursor pagination does not track offsets, so this is derived from the
    /// requested page size and whether a cursor was supplied.
    fn offset_hint(&self) -> i64 {
        if self.after.is_some() || self.before.is_some() {
            self.page_size()
        } else {
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn test_new_valid() {
        let pagination = CursorPagination::new(None, None, Some(20), None);
        assert!(pagination.is_ok());
    }

    #[test]
    fn test_both_first_and_last_error() {
        let pagination = CursorPagination::new(None, None, Some(20), Some(20));
        assert!(pagination.is_err());
    }

    #[test]
    fn test_negative_first_error() {
        let pagination = CursorPagination::new(None, None, Some(-1), None);
        assert!(pagination.is_err());
    }

    #[test]
    fn test_first_exceeds_max_is_clamped() {
        // Requesting more than the maximum is accepted and clamped, not rejected.
        let pagination = CursorPagination::new(None, None, Some(MAX_PAGE_SIZE + 1), None).unwrap();
        assert_eq!(pagination.page_size(), MAX_PAGE_SIZE);
    }

    #[test]
    fn test_encode_decode_cursor() {
        let original = "transaction:123";
        let encoded = CursorPagination::encode_cursor(original);
        let decoded = CursorPagination::decode_cursor(&encoded).unwrap();
        assert_eq!(decoded, original);
    }

    #[test]
    fn test_invalid_cursor_format() {
        let pagination = CursorPagination::new(Some("!!!invalid!!!".to_string()), None, None, None);
        assert!(pagination.is_err());
    }

    #[test]
    fn test_tenant_cursor_roundtrip() {
        let encoded = CursorPagination::encode_tenant_cursor("tenant-a", "transaction:123");
        let decoded = CursorPagination::decode_tenant_cursor(&encoded, "tenant-a").unwrap();
        assert_eq!(decoded, "transaction:123");
    }

    #[test]
    fn test_tenant_cursor_mismatch_rejected() {
        // A cursor minted for tenant A must be rejected on a request for tenant B.
        let encoded = CursorPagination::encode_tenant_cursor("tenant-a", "transaction:123");
        let err = CursorPagination::decode_tenant_cursor(&encoded, "tenant-b").unwrap_err();
        assert_eq!(err, INVALID_CURSOR_ERROR);
    }

    #[test]
    fn test_tenant_cursor_missing_tenant_rejected() {
        // A cursor without an embedded tenant is treated as invalid.
        let encoded = CursorPagination::encode_cursor("transaction:123");
        let err = CursorPagination::decode_tenant_cursor(&encoded, "tenant-a").unwrap_err();
        assert_eq!(err, INVALID_CURSOR_ERROR);
    }

    #[test]
    fn test_page_size_default() {
        let pagination = CursorPagination::new(None, None, None, None).unwrap();
        assert_eq!(pagination.page_size(), DEFAULT_PAGE_SIZE);
    }

    #[test]
    fn test_page_size_clamped() {
        let pagination = CursorPagination::new(None, None, Some(MAX_PAGE_SIZE + 50), None).unwrap();
        assert_eq!(pagination.page_size(), MAX_PAGE_SIZE);
    }

    #[test]
    fn test_is_forward() {
        let pagination = CursorPagination::new(None, None, Some(20), None).unwrap();
        assert!(pagination.is_forward());
    }

    #[test]
    fn test_is_backward() {
        let pagination = CursorPagination::new(None, None, None, Some(20)).unwrap();
        assert!(pagination.is_backward());
    }

    #[test]
    fn test_empty_page_has_no_next_cursor() {
        let empty: Vec<String> = Vec::new();
        let next =
            CursorPagination::next_cursor(empty.last(), |v| CursorPagination::encode_cursor(v));
        assert!(next.is_none());
    }

    #[test]
    fn test_non_empty_page_has_next_cursor() {
        let rows = vec!["transaction:1".to_string()];
        let next =
            CursorPagination::next_cursor(rows.last(), |v| CursorPagination::encode_cursor(v));
        assert_eq!(next, Some(CursorPagination::encode_cursor("transaction:1")));
    }

    #[test]
    fn test_cursor_sort_key_mismatch_rejected() {
        let encoded = CursorPagination::encode_cursor_with_sort("tx:1", Some("created_at:desc"));
        let err = CursorPagination::decode_cursor_with_sort(&encoded, Some("created_at:asc"))
            .unwrap_err();
        assert!(err.contains("sort key mismatch"));
    }

    #[test]
    fn test_legacy_cursor_without_sort_key_still_decodes() {
        // Legacy cursor minted without a sort key must still decode when a sort is requested.
        let legacy = CursorPagination::encode_cursor("tx:1");
        let (value, sort_key) =
            CursorPagination::decode_cursor_with_sort(&legacy, Some("created_at:asc")).unwrap();
        assert_eq!(value, "tx:1");
        assert!(sort_key.is_none());
    }
}
