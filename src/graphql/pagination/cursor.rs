//! Cursor-based pagination implementation

use crate::graphql::pagination::{DEFAULT_PAGE_SIZE, MAX_PAGE_SIZE};
use base64::{engine::general_purpose::STANDARD, Engine};

/// Error message returned when a cursor is malformed or cannot be used.
const INVALID_CURSOR_ERROR: &str = "Invalid cursor format";

/// Marker used to encode a `NULL` sort key inside a cursor.
const NULL_CURSOR_MARKER: &str = "__NULL__";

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
            Some(ref a) => Some(Self::decode_cursor(a)?),
            None => None,
        };
        let decoded_before = match before {
            Some(ref b) => Some(Self::decode_cursor(b)?),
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
        STANDARD.encode(value)
    }

    /// Encodes an optional sort key as a cursor.
    ///
    /// Non-null keys keep the exact same encoding as [`Self::encode_cursor`] so
    /// existing cursors remain valid. A `None` key is encoded with a dedicated
    /// null marker that round-trips back to `None` via
    /// [`Self::decode_optional_cursor`].
    pub fn encode_optional_cursor(value: Option<&str>) -> String {
        match value {
            Some(v) => Self::encode_cursor(v),
            None => STANDARD.encode(NULL_CURSOR_MARKER),
        }
    }

    /// Decodes a cursor produced by [`Self::encode_optional_cursor`].
    ///
    /// Returns `Ok(None)` when the cursor carries the null marker, and
    /// `Ok(Some(value))` otherwise.
    pub fn decode_optional_cursor(cursor: &str) -> Result<Option<String>, String> {
        let decoded = Self::decode_cursor(cursor)?;
        if decoded == NULL_CURSOR_MARKER {
            Ok(None)
        } else {
            Ok(Some(decoded))
        }
    }

    /// Builds the `WHERE` clause fragment for cursor pagination on a sort key
    /// column.
    ///
    /// Rows whose sort key is `NULL` are included in the result set. The
    /// comparison is written so that a `NULL` key never evaluates to `NULL`
    /// (which would silently drop the row):
    ///
    /// * Forward (`after`): `(col > $cursor OR col IS NULL)` when the cursor
    ///   key is non-null, and `col IS NULL` when the cursor key is null.
    /// * Backward (`before`): `(col < $cursor OR col IS NULL)` when the cursor
    ///   key is non-null, and `col IS NULL` when the cursor key is null.
    ///
    /// The ordering of non-null values is unchanged, and the cursor format for
    /// non-null keys is identical to [`Self::encode_cursor`].
    pub fn build_where_clause(&self, column: &str) -> Result<Option<String>, String> {
        let (cursor, forward) = if self.is_backward() {
            (self.decoded_before.as_deref(), false)
        } else {
            (self.decoded_after.as_deref(), true)
        };

        let Some(cursor) = cursor else {
            return Ok(None);
        };

        let key = Self::decode_optional_cursor(cursor)?;
        let clause = match (key, forward) {
            (None, _) => format!("{column} IS NULL"),
            (Some(value), true) => {
                let escaped = value.replace('\'', "''");
                format!("({column} > '{escaped}' OR {column} IS NULL)")
            }
            (Some(value), false) => {
                let escaped = value.replace('\'', "''");
                format!("({column} < '{escaped}' OR {column} IS NULL)")
            }
        };

        Ok(Some(clause))
    }

    /// Encodes a value as a cursor scoped to a tenant.
    ///
    /// The tenant id is embedded in the payload so that a cursor minted for one
    /// tenant cannot be replayed against another.
    pub fn encode_tenant_cursor(tenant_id: &str, value: &str) -> String {
        STANDARD.encode(format!("{}:{}", tenant_id, value))
    }

    /// Decodes a cursor to its original value
    pub fn decode_cursor(cursor: &str) -> Result<String, String> {
        let decoded = STANDARD
            .decode(cursor)
            .map_err(|_| INVALID_CURSOR_ERROR.to_string())?;
        String::from_utf8(decoded).map_err(|_| "Cursor contains invalid UTF-8".to_string())
    }

    /// Decodes a tenant-scoped cursor, verifying that the tenant embedded in the
    /// cursor matches the tenant on the current request.
    ///
    /// Returns the invalid-cursor error on any mismatch so that a cursor from
    /// one tenant is never silently used to return another tenant's page.
    pub fn decode_tenant_cursor(cursor: &str, request_tenant: &str) -> Result<String, String> {
        let decoded = Self::decode_cursor(cursor)?;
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
            Some(total) => format!(
                "Showing items {start} to {end} of {total} total results."
            ),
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
        let next = CursorPagination::next_cursor(empty.last(), |v| {
            CursorPagination::encode_cursor(v)
        });
        assert!(next.is_none());
    }

    #[test]
    fn test_non_empty_page_has_next_cursor() {
        let rows = vec!["transaction:1".to_string()];
        let next = CursorPagination::next_cursor(rows.last(), |v| {
            CursorPagination::encode_cursor(v)
        });
        assert_eq!(
            next,
            Some(CursorPagination::encode_cursor("transaction:1"))
        );
    }

    #[test]
    fn test_optional_cursor_roundtrip_null() {
        let encoded = CursorPagination::encode_optional_cursor(None);
        let decoded = CursorPagination::decode_optional_cursor(&encoded).unwrap();
        assert_eq!(decoded, None);
    }

    #[test]
    fn test_optional_cursor_roundtrip_non_null_unchanged() {
        let encoded = CursorPagination::encode_optional_cursor(Some("transaction:123"));
        assert_eq!(encoded, CursorPagination::encode_cursor("transaction:123"));
        let decoded = CursorPagination::decode_optional_cursor(&encoded).unwrap();
        assert_eq!(decoded.as_deref(), Some("transaction:123"));
    }

    #[test]
    fn test_where_clause_includes_nulls_for_non_null_cursor() {
        let after = CursorPagination::encode_optional_cursor(Some("b"));
        let pagination = CursorPagination::new(Some(after), None, Some(2), None).unwrap();
        let clause = pagination.build_where_clause("sort_key").unwrap().unwrap();
        assert_eq!(clause, "(sort_key > 'b' OR sort_key IS NULL)");
    }

    #[test]
    fn test_where_clause_for_null_cursor() {
        let after = CursorPagination::encode_optional_cursor(None);
        let pagination = CursorPagination::new(Some(after), None, Some(2), None).unwrap();
        let clause = pagination.build_where_clause("sort_key").unwrap().unwrap();
        assert_eq!(clause, "sort_key IS NULL");
    }

    #[test]
    fn test_where_clause_backward_includes_nulls() {
        let before = CursorPagination::encode_optional_cursor(Some("d"));
        let pagination = CursorPagination::new(None, Some(before), None, Some(2)).unwrap();
        let clause = pagination.build_where_clause("sort_key").unwrap().unwrap();
        assert_eq!(clause, "(sort_key < 'd' OR sort_key IS NULL)");
    }

    #[test]
    fn test_where_clause_absent_without_cursor() {
        let pagination = CursorPagination::new(None, None, Some(2), None).unwrap();
        assert!(pagination.build_where_clause("sort_key").unwrap().is_none());
    }

    /// Simulates a table whose sort key may be `NULL`, ordered with NULLs last,
    /// and pages through it using the cursor WHERE clause semantics.
    #[test]
    fn test_pagination_with_null_sort_keys_visits_every_row_once() {
        // Fixture: non-null keys sorted ascending, followed by NULL keys.
        let fixture: Vec<(i64, Option<&str>)> = vec![
            (1, Some("a")),
            (2, Some("b")),
            (3, Some("c")),
            (4, None),
            (5, None),
        ];

        let page_size = 2usize;
        let mut seen: Vec<i64> = Vec::new();
        let mut cursor: Option<Option<String>> = None;

        loop {
            // Apply the WHERE clause semantics: include rows after the cursor
            // key, plus all NULL rows when the cursor key is non-null.
            let remaining: Vec<&(i64, Option<&str>)> = fixture
                .iter()
                .filter(|(_, key)| match &cursor {
                    None => true,
                    Some(None) => key.is_none(),
                    Some(Some(c)) => match key {
                        Some(k) => k > c.as_str(),
                        None => true,
                    },
                })
                .collect();

            if remaining.is_empty() {
                break;
            }

            let page: Vec<&(i64, Option<&str>)> =
                remaining.into_iter().take(page_size).collect();

            for (id, _) in &page {
                seen.push(*id);
            }

            let last_key = page.last().unwrap().1.map(|s| s.to_string());
            cursor = Some(last_key);

            if page.len() < page_size {
                break;
            }
        }

        let expected: Vec<i64> = fixture.iter().map(|(id, _)| *id).collect();
        assert_eq!(seen, expected);
        assert_eq!(seen.len(), fixture.len());
    }
}
