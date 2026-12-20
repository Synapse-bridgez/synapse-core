use base64::{engine::general_purpose, Engine as _};
use chrono::{DateTime, Utc};
use uuid::Uuid;

/// Marker used in the cursor payload to represent a NULL sort key.
pub const NULL_MARKER: &str = "null";

/// Cursor helpers: encode/decode a (created_at, id) tuple into a base64 string.
/// Format used internally: "{created_at_rfc3339}|{uuid}" then base64 encoded.
/// A NULL sort key is encoded as "{NULL_MARKER}|{uuid}".
/// When a sort key is provided, format is "{created_at_rfc3339}|{uuid}|{sort_key}".
pub fn encode(created_at: DateTime<Utc>, id: Uuid) -> String {
    encode_with_sort(created_at, id, None)
}

/// Encodes a cursor position, optionally embedding the sort key used for the query.
/// The sort key is included in the payload so decode can reject mismatched orderings.
pub fn encode_with_sort(created_at: DateTime<Utc>, id: Uuid, sort_key: Option<&str>) -> String {
    let s = match sort_key {
        Some(sort) if !sort.is_empty() => format!("{}|{}|{}", created_at.to_rfc3339(), id, sort),
        _ => format!("{}|{}", created_at.to_rfc3339(), id),
    };
    general_purpose::STANDARD.encode(s)
}

/// Encode a cursor whose sort key may be NULL.
pub fn encode_opt(created_at: Option<DateTime<Utc>>, id: Uuid) -> String {
    match created_at {
        Some(ts) => encode(ts, id),
        None => {
            let s = format!("{}|{}", NULL_MARKER, id);
            general_purpose::STANDARD.encode(s)
        }
    }
}

pub fn decode(cursor: &str) -> Result<(DateTime<Utc>, Uuid), String> {
    let (ts, id) = decode_opt(cursor)?;
    let ts = ts.ok_or_else(|| "missing timestamp in cursor".to_string())?;
    Ok((ts, id))
}

/// Decode a cursor whose sort key may be NULL.
pub fn decode_opt(cursor: &str) -> Result<(Option<DateTime<Utc>>, Uuid), String> {
    let (ts, id, _) = decode_opt_with_sort(cursor, None)?;
    Ok((ts, id))
}

/// Decodes a cursor and validates the embedded sort key when `expected_sort` is provided.
///
/// - Legacy cursors without a sort key are accepted (missing sort key is treated as
///   "unspecified") so existing clients do not break on deploy.
/// - When the cursor carries a sort key and `expected_sort` is provided, a mismatch is
///   rejected with a clear error.
pub fn decode_with_sort(
    cursor: &str,
    expected_sort: Option<&str>,
) -> Result<(DateTime<Utc>, Uuid, Option<String>), String> {
    let (ts, id, sort_key) = decode_opt_with_sort(cursor, expected_sort)?;
    let ts = ts.ok_or_else(|| "missing timestamp in cursor".to_string())?;
    Ok((ts, id, sort_key))
}

/// Decodes a cursor whose sort key may be NULL, validating the embedded sort key when
/// `expected_sort` is provided.
fn decode_opt_with_sort(
    cursor: &str,
    expected_sort: Option<&str>,
) -> Result<(Option<DateTime<Utc>>, Uuid, Option<String>), String> {
    let decoded = general_purpose::STANDARD
        .decode(cursor)
        .map_err(|e| format!("base64 decode error: {e}"))?;
    let s = String::from_utf8(decoded).map_err(|e| format!("utf8 error: {e}"))?;
    let mut parts = s.splitn(3, '|');
    let ts_str = parts
        .next()
        .ok_or_else(|| "missing timestamp in cursor".to_string())?;
    let id_str = parts
        .next()
        .ok_or_else(|| "missing id in cursor".to_string())?;
    let sort_key = parts.next().map(|v| v.to_string());

    if let (Some(expected), Some(actual)) = (expected_sort, sort_key.as_deref()) {
        if actual != expected {
            return Err(format!(
                "cursor sort key mismatch: expected '{expected}', got '{actual}'"
            ));
        }
    }

    let ts = if ts_str == NULL_MARKER {
        None
    } else {
        Some(
            DateTime::parse_from_rfc3339(ts_str)
                .map_err(|e| format!("timestamp parse error: {e}"))?
                .with_timezone(&Utc),
        )
    };
    let id = Uuid::parse_str(id_str).map_err(|e| format!("uuid parse error: {e}"))?;
    Ok((ts, id, sort_key))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    #[test]
    fn test_cursor_encode_decode_roundtrip() {
        let created_at = Utc::now();
        let id = Uuid::new_v4();
        let cursor = encode(created_at, id);
        let (decoded_ts, decoded_id) = decode(&cursor).unwrap();
        assert_eq!(created_at, decoded_ts);
        assert_eq!(id, decoded_id);
    }

    #[test]
    fn test_cursor_decode_invalid_base64() {
        let result = decode("invalid_base64!");
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("base64 decode error"));
    }

    #[test]
    fn test_cursor_decode_malformed_data() {
        // Base64 of "no_separator" -> "bm9fc2VwYXJhdG9y"
        let cursor = "bm9fc2VwYXJhdG9y";
        let result = decode(cursor);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("missing id in cursor"));
    }

    #[test]
    fn test_cursor_decode_invalid_uuid() {
        // Valid timestamp, invalid UUID
        let data = "2023-01-01T00:00:00+00:00|invalid-uuid";
        let cursor = general_purpose::STANDARD.encode(data);
        let result = decode(&cursor);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("uuid parse error"));
    }

    #[test]
    fn test_cursor_decode_invalid_timestamp() {
        // Invalid timestamp, valid UUID
        let data = "invalid-timestamp|12345678-1234-1234-1234-123456789012";
        let cursor = general_purpose::STANDARD.encode(data);
        let result = decode(&cursor);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("timestamp parse error"));
    }

    #[test]
    fn test_cursor_null_marker_roundtrip() {
        let id = Uuid::new_v4();
        let cursor = encode_opt(None, id);
        let (decoded_ts, decoded_id) = decode_opt(&cursor).unwrap();
        assert_eq!(decoded_ts, None);
        assert_eq!(id, decoded_id);
        // The strict decoder must reject a null sort key.
        assert!(decode(&cursor).is_err());
    }

    #[test]
    fn test_cursor_non_null_format_unchanged() {
        let created_at = Utc::now();
        let id = Uuid::new_v4();
        let expected = general_purpose::STANDARD.encode(format!("{}|{}", created_at.to_rfc3339(), id));
        assert_eq!(encode(created_at, id), expected);
        assert_eq!(encode_opt(Some(created_at), id), expected);
        let (decoded_ts, decoded_id) = decode_opt(&expected).unwrap();
        assert_eq!(decoded_ts, Some(created_at));
        assert_eq!(id, decoded_id);
    }

    #[test]
    fn test_cursor_rejects_sort_key_mismatch() {
        let created_at = Utc::now();
        let id = Uuid::new_v4();
        let cursor = encode_with_sort(created_at, id, Some("created_at:desc"));
        let err = decode_with_sort(&cursor, Some("created_at:asc")).unwrap_err();
        assert!(err.contains("sort key mismatch"));
    }

    #[test]
    fn test_legacy_cursor_without_sort_key_still_decodes() {
        let created_at = Utc::now();
        let id = Uuid::new_v4();
        // Legacy cursor has no sort key segment.
        let cursor = encode(created_at, id);
        let (decoded_ts, decoded_id, sort_key) =
            decode_with_sort(&cursor, Some("created_at:asc")).unwrap();
        assert_eq!(created_at, decoded_ts);
        assert_eq!(id, decoded_id);
        assert!(sort_key.is_none());
    }
}
