use serde_json::Value;

/// Escapes a value for inclusion in a CSV export field.
///
/// Control characters below `0x20` other than tab are stripped so embedded
/// newlines or NUL bytes cannot break the row structure of the export. Quotes
/// and commas are handled by quoting the field, and values starting with a
/// formula prefix (`=`, `+`, `-`) are prefixed with a single quote.
pub fn escape_csv_field(value: &str) -> String {
    let mut cleaned = String::with_capacity(value.len());
    for ch in value.chars() {
        if ch == '\t' || !ch.is_control() {
            cleaned.push(ch);
        }
    }

    let needs_formula_guard = cleaned.starts_with('=') || cleaned.starts_with('+') || cleaned.starts_with('-');
    let needs_quoting = needs_formula_guard || cleaned.contains(',') || cleaned.contains('"');

    if needs_quoting {
        let mut out = String::with_capacity(cleaned.len() + 3);
        if needs_formula_guard {
            out.push('\'');
        }
        out.push('"');
        for ch in cleaned.chars() {
            if ch == '"' {
                out.push('"');
            }
            out.push(ch);
        }
        out.push('"');
        out
    } else {
        cleaned
    }
}

/// Sanitizes sensitive fields in JSON payloads for logging.
///
/// This only masks the values of sensitive keys. It never HTML-escapes or
/// otherwise rewrites other string values: `<`, `>` and `&` pass through
/// unchanged, so a payload that is stored or returned as JSON keeps the exact
/// characters the client sent. HTML escaping belongs at render time.
pub fn sanitize_json(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut sanitized = serde_json::Map::new();
            for (key, val) in map {
                let sanitized_val = if is_sensitive_field(key) {
                    mask_value(val)
                } else {
                    sanitize_json(val)
                };
                sanitized.insert(key.clone(), sanitized_val);
            }
            Value::Object(sanitized)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(sanitize_json).collect()),
        _ => value.clone(),
    }
}

fn is_sensitive_field(key: &str) -> bool {
    let key_lower = key.to_lowercase();
    // Exact matches
    if matches!(
        key_lower.as_str(),
        "stellar_account"
            | "account"
            | "password"
            | "secret"
            | "token"
            | "api_key"
            | "authorization"
    ) {
        return true;
    }

    // Pattern matches for fields like "account_0", "user_password", etc.
    // But not "accounts" or "tokens" (plurals)
    key_lower.starts_with("account_")
        || key_lower.starts_with("password_")
        || key_lower.starts_with("secret_")
        || key_lower.starts_with("token_")
        || key_lower.ends_with("_account")
        || key_lower.ends_with("_password")
        || key_lower.ends_with("_secret")
        || key_lower.ends_with("_token")
}

fn mask_value(value: &Value) -> Value {
    match value {
        Value::String(s) if s.len() > 8 => {
            let visible = &s[..4];
            let masked = "****";
            let end = &s[s.len() - 4..];
            Value::String(format!("{visible}{masked}{end}"))
        }
        Value::String(_s) => Value::String("****".to_string()),
        _ => Value::String("****".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn html_special_characters_in_plain_fields_are_preserved() {
        let input = json!({
            "memo": "a < b && c > d",
            "notes": ["<tag>", "x & y"],
            "nested": { "text": "5 > 3" }
        });

        assert_eq!(sanitize_json(&input), input);
    }

    #[test]
    fn test_sanitize_stellar_account() {
        let input = json!({
            "stellar_account": "GABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890",
            "amount": "100.00"
        });

        let sanitized = sanitize_json(&input);
        let account = sanitized["stellar_account"].as_str().unwrap();

        assert!(account.contains("****"));
        assert_eq!(sanitized["amount"], "100.00");
    }

    #[test]
    fn test_sanitize_nested() {
        let input = json!({
            "user": {
                "account": "secret_account_123",
                "name": "John"
            }
        });

        let sanitized = sanitize_json(&input);
        assert!(sanitized["user"]["account"]
            .as_str()
            .unwrap()
            .contains("****"));
        assert_eq!(sanitized["user"]["name"], "John");
    }

    #[test]
    fn test_sanitize_all_field_types() {
        let input = json!({
            "stellar_account": "GABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890",
            "account": "user_account_123",
            "password": "mypassword123",
            "secret": "topsecret",
            "token": "bearer_token_xyz",
            "api_key": "sk_live_1234567890",
            "authorization": "Bearer abc123xyz",
            "public_field": "visible_data"
        });

        let sanitized = sanitize_json(&input);

        assert!(sanitized["stellar_account"]
            .as_str()
            .unwrap()
            .contains("****"));
        assert!(sanitized["account"].as_str().unwrap().contains("****"));
        assert!(sanitized["password"].as_str().unwrap().contains("****"));
        assert!(sanitized["secret"].as_str().unwrap().contains("****"));
        assert!(sanitized["token"].as_str().unwrap().contains("****"));
        assert!(sanitized["api_key"].as_str().unwrap().contains("****"));
        assert!(sanitized["authorization"]
            .as_str()
            .unwrap()
            .contains("****"));
        assert_eq!(sanitized["public_field"], "visible_data");
    }

    #[test]
    fn test_sanitize_deeply_nested_objects() {
        let input = json!({
            "level1": {
                "level2": {
                    "level3": {
                        "password": "deep_secret",
                        "level4": {
                            "token": "nested_token",
                            "data": "public"
                        }
                    },
                    "account": "mid_account"
                },
                "public": "visible"
            }
        });

        let sanitized = sanitize_json(&input);

        assert!(sanitized["level1"]["level2"]["level3"]["password"]
            .as_str()
            .unwrap()
            .contains("****"));
        assert!(sanitized["level1"]["level2"]["level3"]["level4"]["token"]
            .as_str()
            .unwrap()
            .contains("****"));
        assert_eq!(
            sanitized["level1"]["level2"]["level3"]["level4"]["data"],
            "public"
        );
        assert!(sanitized["level1"]["level2"]["account"]
            .as_str()
            .unwrap()
            .contains("****"));
        assert_eq!(sanitized["level1"]["public"], "visible");
    }

    #[test]
    fn test_sanitize_arrays() {
        let input = json!({
            "users": [
                {"account": "user1_account", "name": "Alice"},
                {"account": "user2_account", "name": "Bob"},
                {"password": "pass123", "email": "test@example.com"}
            ],
            "tokens": ["token1", "token2", "token3"],
            "numbers": [1, 2, 3]
        });

        let sanitized = sanitize_json(&input);

        assert!(sanitized["users"][0]["account"]
            .as_str()
            .unwrap()
            .contains("****"));
        assert_eq!(sanitized["users"][0]["name"], "Alice");
        assert!(sanitized["users"][1]["account"]
            .as_str()
            .unwrap()
            .contains("****"));
        assert_eq!(sanitized["users"][1]["name"], "Bob");
        assert!(sanitized["users"][2]["password"]
            .as_str()
            .unwrap()
            .contains("****"));
        assert_eq!(sanitized["users"][2]["email"], "test@example.com");
        assert_eq!(sanitized["tokens"], json!(["token1", "token2", "token3"]));
        assert_eq!(sanitized["numbers"], json!([1, 2, 3]));
    }

    #[test]
    fn test_sanitize_null_values() {
        let input = json!({
            "account": null,
            "password": null,
            "token": null,
            "normal_field": null,
            "nested": {
                "secret": null,
                "data": null
            }
        });

        let sanitized = sanitize_json(&input);

        assert_eq!(sanitized["account"], "****");
        assert_eq!(sanitized["password"], "****");
        assert_eq!(sanitized["token"], "****");
        assert!(sanitized["normal_field"].is_null());
        assert_eq!(sanitized["nested"]["secret"], "****");
        assert!(sanitized["nested"]["data"].is_null());
    }

    #[test]
    fn escape_csv_field_strips_crlf_and_nul() {
        let escaped = escape_csv_field("line1\r\nline2\0end");
        assert_eq!(escaped, "line1line2end");
        assert_eq!(escaped.lines().count(), 1);
    }

    #[test]
    fn escape_csv_field_preserves_tab() {
        let escaped = escape_csv_field("col1\tcol2");
        assert_eq!(escaped, "col1\tcol2");
        assert_eq!(escaped.lines().count(), 1);
    }

    #[test]
    fn escape_csv_field_preserves_quotes_commas_and_formula_prefix() {
        assert_eq!(escape_csv_field("a,b"), "\"a,b\"");
        assert_eq!(escape_csv_field("say \"hi\""), "\"say \"\"hi\"\"\"");
        assert_eq!(escape_csv_field("=SUM(A1)"), "'\"=SUM(A1)\"");
        assert_eq!(escape_csv_field("+1"), "'\"+1\"");
        assert_eq!(escape_csv_field("-1"), "'\"-1\"");
    }

    #[test]
    fn test_sanitize_large_payload_performance() {
        use std::time::Instant;

        let mut large_object = serde_json::Map::new();
        for i in 0..1000 {
            large_object.insert(format!("field_{}", i), json!(format!("value_{}", i)));
            large_object.insert(
                format!("account_{}", i),
                json!(format!("secret_account_{}", i)),
            );
        }
        let input = Value::Object(large_object);

        let start = Instant::now();
        let sanitized = sanitize_json(&input);
        let duration = start.elapsed();

        assert!(
            duration.as_millis() < 1000,
            "Sanitization took too long: {:?}",
            duration
        );
        assert!(sanitized["account_0"].as_str().unwrap().contains("****"));
        assert_eq!(sanitized["field_0"], "value_0");
    }
}

#[cfg(test)]
mod property_tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        /// sanitize_json must be idempotent: applying it twice gives the same result.
        #[test]
        fn prop_sanitize_json_idempotent(
            key in "[a-zA-Z_]{1,20}",
            value in "[a-zA-Z0-9 ]{0,100}",
        ) {
            let input = serde_json::json!({ key: value });
            let once = sanitize_json(&input);
            let twice = sanitize_json(&once);
            prop_assert_eq!(once, twice, "sanitize_json is not idempotent");
        }

        /// Non-sensitive fields must never be masked.
        #[test]
        fn prop_non_sensitive_fields_not_masked(
            // Use field names that are clearly not sensitive
            key in "data|info|result|value|name|count|total",
            value in "[a-zA-Z0-9]{5,20}",
        ) {
            let input = serde_json::json!({ key.clone(): value.clone() });
            let sanitized = sanitize_json(&input);
            prop_assert_eq!(
                sanitized[&key].as_str().unwrap_or(""),
                value.as_str(),
                "Non-sensitive field '{}' was unexpectedly masked",
                key
            );
        }

        /// Sensitive fields must always be masked.
        #[test]
        fn prop_sensitive_fields_always_masked(
            value in "[a-zA-Z0-9]{5,50}",
        ) {
            for key in &["password", "secret", "token", "api_key", "account", "authorization"] {
                let input = serde_json::json!({ *key: value.clone() });
                let sanitized = sanitize_json(&input);
                let sanitized_val = sanitized[key].as_str().unwrap_or("");
                prop_assert!(
                    sanitized_val.contains("****"),
                    "Sensitive field '{}' was not masked, got: {}",
                    key,
                    sanitized_val
                );
            }
        }

        /// sanitize_json must not panic on deeply nested or large inputs.
        #[test]
        fn prop_sanitize_json_handles_arrays(
            values in prop::collection::vec("[a-zA-Z0-9]{1,20}", 0..50),
        ) {
            let input = serde_json::Value::Array(
                values.iter().map(|v| serde_json::json!(v)).collect()
            );
            let _ = sanitize_json(&input);
        }
    }
}
