use keyring::{Entry, Error};

pub const SECRET_KEYS: [&str; 3] = ["tmdbToken", "wyzieKey", "subdlKey"];
const SERVICE: &str = "streambert";

fn validate_key(key: &str) -> Result<(), String> {
    if key.is_empty()
        || key.len() > 128
        || !key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err("invalid key".to_string());
    }
    Ok(())
}

fn is_allowed_key(key: &str) -> bool {
    SECRET_KEYS.contains(&key)
}

/// Core get: pattern validation only, no allowlist. Internal use (round-trip test).
pub fn get_secret(key: &str) -> Result<Option<String>, String> {
    validate_key(key)?;
    let entry = Entry::new(SERVICE, key).map_err(|e| e.to_string())?;
    match entry.get_password() {
        Ok(value) => Ok(Some(value)),
        Err(Error::NoEntry) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

/// Core set: pattern validation only, no allowlist. Internal use (round-trip test).
/// Empty value deletes the credential.
pub fn set_secret(key: &str, value: &str) -> Result<(), String> {
    validate_key(key)?;
    if value.chars().count() > 8192 {
        return Err("value too large".to_string());
    }
    if value.is_empty() {
        return delete_secret(key);
    }
    let entry = Entry::new(SERVICE, key).map_err(|e| e.to_string())?;
    entry.set_password(value).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn secure_get(key: String) -> Result<Option<String>, String> {
    validate_key(&key)?;
    if !is_allowed_key(&key) {
        return Err("key not allowed".to_string());
    }
    get_secret(&key)
}

#[tauri::command]
pub fn secure_set(key: String, value: String) -> Result<(), String> {
    validate_key(&key)?;
    if !is_allowed_key(&key) {
        return Err("key not allowed".to_string());
    }
    set_secret(&key, &value)
}

/// Delete a credential. Absence is treated as success so it is safe for reset.
/// Pattern validation only; no allowlist (reset deletes exactly SECRET_KEYS anyway).
pub fn delete_secret(key: &str) -> Result<(), String> {
    validate_key(key)?;
    let entry = Entry::new(SERVICE, key).map_err(|e| e.to_string())?;
    match entry.delete_credential() {
        Ok(()) => Ok(()),
        Err(Error::NoEntry) => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_validation_accepts_valid_keys() {
        let max = "x".repeat(128);
        let valid = ["tmdbToken", "wyzieKey", "subdlKey", "A", "a_1-2", &max];
        for key in valid {
            assert!(validate_key(key).is_ok(), "expected valid key: {key}");
        }
    }

    #[test]
    fn key_validation_rejects_invalid_keys() {
        let too_long = "x".repeat(129);
        let invalid = [
            "",
            "has space",
            "dot.key",
            "slash/key",
            "emoji\u{1F511}",
            &too_long,
        ];
        for key in invalid {
            assert!(validate_key(key).is_err(), "expected invalid key: {key}");
        }
    }

    #[test]
    fn allowlist_allows_listed_keys_only() {
        // Command-level validation passes the allowlist check for listed keys.
        // This asserts the check itself only; it does not write to the Secret Service.
        assert!(validate_key("tmdbToken").is_ok() && is_allowed_key("tmdbToken"));
        assert!(is_allowed_key("wyzieKey"));
        assert!(is_allowed_key("subdlKey"));
        assert!(!is_allowed_key("not-listed"));
        assert!(!is_allowed_key("tmdbtoken"));
        assert!(!is_allowed_key("streambert-test-roundtrip"));
        assert!(!is_allowed_key(""));
    }

    #[test]
    fn commands_reject_unlisted_keys() {
        let err = secure_get("not-listed".to_string()).unwrap_err();
        assert_eq!(err, "key not allowed");
        let err = secure_set("not-listed".to_string(), "v".to_string()).unwrap_err();
        assert_eq!(err, "key not allowed");
        // Pattern validation runs first: a malformed key reports invalid key,
        // not key not allowed, even though it is also unlisted.
        let err = secure_get("bad key".to_string()).unwrap_err();
        assert_eq!(err, "invalid key");
    }

    #[test]
    fn keyring_roundtrip_against_secret_service() {
        let key = "streambert-test-roundtrip";
        // Clear any leftover from a previous interrupted run.
        let _ = delete_secret(key);

        set_secret(key, "probe-value-123")
            .expect("set_secret should store the probe value in the Secret Service");
        assert_eq!(
            get_secret(key).expect("get_secret should succeed"),
            Some("probe-value-123".to_string())
        );

        // An empty value deletes the credential.
        set_secret(key, "").expect("empty set_secret should delete");
        assert_eq!(
            get_secret(key).expect("get_secret after delete should succeed"),
            None
        );
    }
}
