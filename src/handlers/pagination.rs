//! API pagination support for list endpoints with consistent response envelope.

use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::graphql::pagination::offset::{DEFAULT_PAGE_SIZE, MAX_PAGE_SIZE};

/// Query parameters for paginated endpoints.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct PaginationQuery {
    /// 1-based page number (default: 1).
    #[serde(default = "default_page")]
    pub page: u32,
    /// Number of records per page (default: 20, max: 100).
    #[serde(default = "default_page_size")]
    pub page_size: u32,
}

fn default_page() -> u32 {
    1
}

fn default_page_size() -> u32 {
    DEFAULT_PAGE_SIZE
}

/// Configuration for API pagination.
#[derive(Debug, Clone)]
pub struct ApiPaginationConfig {
    /// Default page size.
    pub default_page_size: u32,
    /// Maximum allowed page size.
    pub max_page_size: u32,
}

impl Default for ApiPaginationConfig {
    fn default() -> Self {
        Self {
            default_page_size: DEFAULT_PAGE_SIZE,
            max_page_size: MAX_PAGE_SIZE,
        }
    }
}

/// Validate pagination query parameters.
pub fn validate_pagination(
    query: &PaginationQuery,
    config: &ApiPaginationConfig,
) -> Result<(), (StatusCode, String)> {
    if query.page < 1 {
        return Err((StatusCode::BAD_REQUEST, "page must be >= 1".to_string()));
    }

    if query.page_size < 1 {
        return Err((
            StatusCode::BAD_REQUEST,
            "page_size must be >= 1".to_string(),
        ));
    }

    if query.page_size > config.max_page_size {
        return Err((
            StatusCode::BAD_REQUEST,
            format!(
                "page_size {} exceeds maximum {}",
                query.page_size, config.max_page_size
            ),
        ));
    }

    Ok(())
}

/// Query parameters for endpoints that expose raw `limit`/`offset` pagination.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct LimitOffsetQuery {
    /// Maximum number of records to return (default: 20, max: 100).
    #[serde(default = "default_page_size")]
    pub limit: u32,
    /// Number of records to skip (default: 0).
    #[serde(default)]
    pub offset: u32,
}

impl LimitOffsetQuery {
    /// Convert to the shared [`PaginationQuery`] representation.
    pub fn to_pagination_query(&self) -> PaginationQuery {
        PaginationQuery {
            page: self.offset / self.limit.max(1) + 1,
            page_size: self.limit,
        }
    }
}

/// Validate `limit`/`offset` query parameters using the shared pagination rules.
pub fn validate_limit_offset(
    query: &LimitOffsetQuery,
    config: &ApiPaginationConfig,
) -> Result<(), (StatusCode, String)> {
    if query.limit < 1 {
        return Err((StatusCode::BAD_REQUEST, "limit must be >= 1".to_string()));
    }

    if query.limit > config.max_page_size {
        return Err((
            StatusCode::BAD_REQUEST,
            format!(
                "limit {} exceeds maximum {}",
                query.limit, config.max_page_size
            ),
        ));
    }

    Ok(())
}

/// Generic paginated response envelope for API list endpoints.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PaginatedListResponse<T> {
    /// The page of results.
    pub data: Vec<T>,
    /// Total number of records matching the query.
    pub total: u64,
    /// Current page number (1-based).
    pub page: u32,
    /// Page size used in this response.
    pub page_size: u32,
}

impl<T> PaginatedListResponse<T> {
    /// Create a new paginated response.
    pub fn new(data: Vec<T>, total: u64, page: u32, page_size: u32) -> Self {
        Self {
            data,
            total,
            page,
            page_size,
        }
    }
}

/// Helper struct for managing pagination parameters and offsets.
pub struct PaginationHelper {
    page: u32,
    page_size: u32,
}

impl PaginationHelper {
    /// Create a new pagination helper from query parameters.
    pub fn from_query(
        query: &PaginationQuery,
        config: &ApiPaginationConfig,
    ) -> Result<Self, (StatusCode, String)> {
        validate_pagination(query, config)?;

        let page = query.page;
        let page_size = query.page_size.max(1).min(config.max_page_size);

        Ok(Self { page, page_size })
    }

    /// Get the OFFSET for database queries.
    ///
    /// Uses `u64` arithmetic to avoid 32-bit overflow on large page numbers
    /// (fixes issue #1846: `u32 * u32` wraps and returns the first page).
    /// The result is clamped to `u32::MAX` as a defensive upper bound; in
    /// practice any such offset will return an empty result set.
    pub fn offset(&self) -> u32 {
        let offset = (self.page as u64 - 1) * self.page_size as u64;
        offset.min(u32::MAX as u64) as u32
    }

    /// Get the LIMIT for database queries.
    pub fn limit(&self) -> u32 {
        self.page_size
    }

    /// Get the current page number.
    pub fn page(&self) -> u32 {
        self.page
    }

    /// Get the current page size.
    pub fn page_size(&self) -> u32 {
        self.page_size
    }

    /// Calculate the total number of pages for a given total count.
    pub fn total_pages(&self, total: u64) -> u32 {
        total.div_ceil(self.page_size as u64) as u32
    }

    /// Check if the current page extends past the available data.
    pub fn is_beyond_total(&self, total: u64) -> bool {
        self.offset() as u64 + self.page_size as u64 > total
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_validate_pagination_valid_default() {
        let query = PaginationQuery {
            page: 1,
            page_size: 20,
        };
        let config = ApiPaginationConfig::default();
        assert!(validate_pagination(&query, &config).is_ok());
    }

    #[test]
    fn test_validate_pagination_invalid_page_zero() {
        let query = PaginationQuery {
            page: 0,
            page_size: 20,
        };
        let config = ApiPaginationConfig::default();
        assert!(validate_pagination(&query, &config).is_err());
    }

    #[test]
    fn test_validate_pagination_invalid_page_size_zero() {
        let query = PaginationQuery {
            page: 1,
            page_size: 0,
        };
        let config = ApiPaginationConfig::default();
        assert!(validate_pagination(&query, &config).is_err());
    }

    #[test]
    fn test_validate_pagination_exceeds_max_page_size() {
        let query = PaginationQuery {
            page: 1,
            page_size: 200,
        };
        let config = ApiPaginationConfig::default();
        let result = validate_pagination(&query, &config);
        assert!(result.is_err());
        let (status, msg) = result.unwrap_err();
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(msg.contains("exceeds maximum"));
    }

    #[test]
    fn test_validate_limit_offset_valid() {
        let query = LimitOffsetQuery {
            limit: 20,
            offset: 0,
        };
        let config = ApiPaginationConfig::default();
        assert!(validate_limit_offset(&query, &config).is_ok());
    }

    #[test]
    fn test_validate_limit_offset_exceeds_max() {
        let query = LimitOffsetQuery {
            limit: 1_000_000,
            offset: 0,
        };
        let config = ApiPaginationConfig::default();
        let result = validate_limit_offset(&query, &config);
        assert!(result.is_err());
        let (status, msg) = result.unwrap_err();
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(msg.contains("exceeds maximum"));
    }

    #[test]
    fn test_validate_limit_offset_zero_limit() {
        let query = LimitOffsetQuery {
            limit: 0,
            offset: 0,
        };
        let config = ApiPaginationConfig::default();
        assert!(validate_limit_offset(&query, &config).is_err());
    }

    #[test]
    fn test_pagination_helper_offset_calculation() {
        let query = PaginationQuery {
            page: 3,
            page_size: 10,
        };
        let config = ApiPaginationConfig::default();
        let helper = PaginationHelper::from_query(&query, &config).unwrap();
        assert_eq!(helper.offset(), 20);
        assert_eq!(helper.limit(), 10);
    }

    #[test]
    fn test_pagination_helper_total_pages() {
        let query = PaginationQuery {
            page: 1,
            page_size: 10,
        };
        let config = ApiPaginationConfig::default();
        let helper = PaginationHelper::from_query(&query, &config).unwrap();
        assert_eq!(helper.total_pages(0), 0);
        assert_eq!(helper.total_pages(10), 1);
        assert_eq!(helper.total_pages(11), 2);
        assert_eq!(helper.total_pages(25), 3);
    }

    #[test]
    fn test_pagination_helper_is_beyond_total() {
        let query = PaginationQuery {
            page: 5,
            page_size: 10,
        };
        let config = ApiPaginationConfig::default();
        let helper = PaginationHelper::from_query(&query, &config).unwrap();
        assert!(!helper.is_beyond_total(50));
        assert!(!helper.is_beyond_total(51));
        assert!(helper.is_beyond_total(49));
    }

    #[test]
    fn test_paginated_list_response() {
        let data = vec![1, 2, 3];
        let response: PaginatedListResponse<i32> = PaginatedListResponse::new(data, 100, 1, 20);
        assert_eq!(response.data.len(), 3);
        assert_eq!(response.total, 100);
        assert_eq!(response.page, 1);
        assert_eq!(response.page_size, 20);
    }

    #[test]
    fn test_default_page_size_matches_shared_constants() {
        let config = ApiPaginationConfig::default();
        assert_eq!(config.default_page_size, DEFAULT_PAGE_SIZE);
        assert_eq!(config.max_page_size, MAX_PAGE_SIZE);
        assert_eq!(default_page_size(), DEFAULT_PAGE_SIZE);
    }

    #[test]
    fn test_rest_default_limit_matches_graphql_default() {
        let query: PaginationQuery = serde_json::from_str("{}").unwrap();
        assert_eq!(query.page_size, DEFAULT_PAGE_SIZE);

        let limit_query: LimitOffsetQuery = serde_json::from_str("{}").unwrap();
        assert_eq!(limit_query.limit, DEFAULT_PAGE_SIZE);

        let config = ApiPaginationConfig::default();
        let helper = PaginationHelper::from_query(&query, &config).unwrap();
        assert_eq!(helper.limit(), DEFAULT_PAGE_SIZE);
    }

    #[test]
    fn test_explicit_limit_is_honoured() {
        let query: PaginationQuery = serde_json::from_str(r#"{"page":1,"page_size":7}"#).unwrap();
        assert_eq!(query.page_size, 7);

        let config = ApiPaginationConfig::default();
        let helper = PaginationHelper::from_query(&query, &config).unwrap();
        assert_eq!(helper.limit(), 7);

        let limit_query: LimitOffsetQuery = serde_json::from_str(r#"{"limit":7}"#).unwrap();
        assert_eq!(limit_query.limit, 7);
        assert!(validate_limit_offset(&limit_query, &config).is_ok());
    }
}
