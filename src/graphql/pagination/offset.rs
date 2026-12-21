//! Offset-based pagination implementation

use crate::handlers::pagination::{DEFAULT_PAGE_SIZE, MAX_PAGE_SIZE};

/// Returns the canonical cursor sort-key mismatch error used across pagination modules.
pub fn sort_key_mismatch_error(expected: &str, actual: &str) -> String {
    format!("cursor sort key mismatch: expected '{expected}', got '{actual}'")
}

/// Offset-based pagination parameters for a single page request.
///
/// Items are selected by skipping `offset` rows and then returning up to
/// `limit` rows. Both values are clamped at construction time:
///
/// - `offset` is clamped to `>= 0`.
/// - `limit` is clamped to the range `1..=`[`MAX_PAGE_SIZE`].
///
/// The maximum page size is enforced by [`MAX_PAGE_SIZE`]. Callers that request
/// more items than this limit receive exactly [`MAX_PAGE_SIZE`] items.
#[derive(Debug, Clone)]
pub struct OffsetPagination {
    /// Zero-based index of the first item to return.
    ///
    /// Always `>= 0`; negative values supplied to [`new`](OffsetPagination::new)
    /// are clamped to `0`.
    pub offset: i64,
    /// Maximum number of items to return for this page.
    ///
    /// Always in the range `1..=`[`MAX_PAGE_SIZE`]. Values outside this range
    /// supplied to [`new`](OffsetPagination::new) are clamped to the nearest
    /// bound.
    pub limit: i64,
}

impl OffsetPagination {
    /// Creates offset pagination from optional parameters.
    ///
    /// Both values are clamped:
    /// - `offset` defaults to `0` when `None` and is then clamped to `>= 0`.
    /// - `limit` defaults to [`DEFAULT_PAGE_SIZE`] when `None` and is then
    ///   clamped to `1..=`[`MAX_PAGE_SIZE`].
    ///
    /// This constructor never fails; out-of-range values are silently adjusted.
    pub fn new(offset: Option<i64>, limit: Option<i64>) -> Self {
        let offset = offset.unwrap_or(0).max(0);
        let limit = limit.unwrap_or(DEFAULT_PAGE_SIZE).clamp(1, MAX_PAGE_SIZE);

        Self { offset, limit }
    }

    /// Creates offset pagination from an already-decoded cursor offset.
    ///
    /// The cursor is decoded once by the caller; this helper reuses the
    /// decoded value instead of re-parsing the raw cursor string.
    pub fn from_decoded_cursor(decoded_offset: i64, limit: Option<i64>) -> Self {
        Self::new(Some(decoded_offset), limit)
    }

    /// Returns the SQL `OFFSET` value for this page.
    pub fn sql_offset(&self) -> i64 {
        self.offset
    }

    /// Returns the SQL `LIMIT` value for this page.
    ///
    /// Always `<= `[`MAX_PAGE_SIZE`].
    pub fn sql_limit(&self) -> i64 {
        self.limit
    }

    /// Returns the `offset` for the next page.
    pub fn next_offset(&self) -> i64 {
        self.offset + self.limit
    }

    /// Returns the `offset` for the previous page, clamped to `0`.
    pub fn prev_offset(&self) -> i64 {
        (self.offset - self.limit).max(0)
    }

    /// Returns `true` when there may be a next page.
    ///
    /// Requires `total_count` from the database — without it this check cannot
    /// be performed. Returns `true` when `offset + limit < total_count`.
    pub fn has_next_page(&self, total_count: i64) -> bool {
        self.offset + self.limit < total_count
    }

    /// Returns `true` when the current page is not the first page.
    pub fn has_prev_page(&self) -> bool {
        self.offset > 0
    }

    /// Builds a human-readable, screen-reader friendly description of a page.
    ///
    /// `item_count` is the number of items on the current page.
    /// `total_count` is the total number of matching items when known.
    pub fn describe_page(&self, item_count: usize, total_count: Option<i64>) -> String {
        if item_count == 0 {
            return match total_count {
                Some(total) => format!("No results on this page. {total} total results."),
                None => "No results on this page.".to_string(),
            };
        }

        let start = self.offset + 1;
        let end = self.offset + item_count as i64;

        match total_count {
            Some(total) => format!("Showing items {start} to {end} of {total} total results."),
            None => format!("Showing items {start} to {end}."),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_new_with_defaults() {
        let pagination = OffsetPagination::new(None, None);
        assert_eq!(pagination.offset, 0);
        assert_eq!(pagination.limit, DEFAULT_PAGE_SIZE);
    }

    #[test]
    fn test_clamps_limit_to_max() {
        let pagination = OffsetPagination::new(None, Some(200));
        assert_eq!(pagination.limit, MAX_PAGE_SIZE);
    }

    #[test]
    fn test_clamps_limit_to_min() {
        let pagination = OffsetPagination::new(None, Some(0));
        assert_eq!(pagination.limit, 1);
    }

    #[test]
    fn test_clamps_offset_to_non_negative() {
        let pagination = OffsetPagination::new(Some(-10), None);
        assert_eq!(pagination.offset, 0);
    }

    #[test]
    fn test_from_decoded_cursor_reuses_offset() {
        let pagination = OffsetPagination::from_decoded_cursor(40, Some(20));
        assert_eq!(pagination.offset, 40);
        assert_eq!(pagination.limit, 20);
    }

    #[test]
    fn test_from_decoded_cursor_clamps_negative() {
        let pagination = OffsetPagination::from_decoded_cursor(-5, None);
        assert_eq!(pagination.offset, 0);
        assert_eq!(pagination.limit, DEFAULT_PAGE_SIZE);
    }

    #[test]
    fn test_next_offset() {
        let pagination = OffsetPagination::new(Some(10), Some(20));
        assert_eq!(pagination.next_offset(), 30);
    }

    #[test]
    fn test_prev_offset() {
        let pagination = OffsetPagination::new(Some(30), Some(20));
        assert_eq!(pagination.prev_offset(), 10);
    }

    #[test]
    fn test_prev_offset_at_start() {
        let pagination = OffsetPagination::new(Some(0), Some(20));
        assert_eq!(pagination.prev_offset(), 0);
    }

    #[test]
    fn test_has_next_page() {
        let pagination = OffsetPagination::new(Some(0), Some(20));
        assert!(pagination.has_next_page(100));
        assert!(!pagination.has_next_page(20));
    }

    #[test]
    fn test_has_prev_page() {
        let pagination = OffsetPagination::new(Some(0), Some(20));
        assert!(!pagination.has_prev_page());

        let pagination = OffsetPagination::new(Some(20), Some(20));
        assert!(pagination.has_prev_page());
    }

    #[test]
    fn test_describe_page() {
        let pagination = OffsetPagination::new(Some(20), Some(20));
        let description = pagination.describe_page(20, Some(100));
        assert!(description.contains("21"));
        assert!(description.contains("40"));
        assert!(description.contains("100"));
    }

    #[test]
    fn test_default_limit_matches_rest_handler() {
        let graphql = OffsetPagination::new(None, None);
        let rest = crate::handlers::pagination::PaginationParams::default();
        assert_eq!(graphql.limit, rest.limit);
        assert_eq!(graphql.limit, DEFAULT_PAGE_SIZE);
    }

    #[test]
    fn test_max_limit_matches_rest_handler() {
        let graphql = OffsetPagination::new(None, Some(i64::MAX));
        let rest = crate::handlers::pagination::PaginationParams::new(None, Some(u32::MAX));
        assert_eq!(graphql.limit, MAX_PAGE_SIZE);
        assert_eq!(rest.limit as i64, MAX_PAGE_SIZE);
    }

    #[test]
    fn test_explicit_limit_is_honoured() {
        let pagination = OffsetPagination::new(None, Some(25));
        assert_eq!(pagination.limit, 25);
    }
}
