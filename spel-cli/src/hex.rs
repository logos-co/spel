//! Hex encoding/decoding utilities.

pub fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

/// Decode a hex string (no `0x` prefix) into bytes.
///
/// # Errors
///
/// When the string has an odd length or a character that isn't a hex digit.
pub fn hex_decode(hex: &str) -> Result<Vec<u8>, String> {
    // Slicing by byte index below needs single-byte characters; anything else isn't hex anyway.
    if let Some((i, c)) = hex.char_indices().find(|(_, c)| !c.is_ascii()) {
        return Err(format!("Invalid hex at position {i}: '{c}'"));
    }
    if !hex.len().is_multiple_of(2) {
        return Err(format!("Hex string has odd length: {}", hex.len()));
    }
    let mut bytes = Vec::with_capacity(hex.len() / 2);
    for i in (0..hex.len()).step_by(2) {
        let byte = u8::from_str_radix(&hex[i..i + 2], 16)
            .map_err(|e| format!("Invalid hex at position {}: {}", i, e))?;
        bytes.push(byte);
    }
    Ok(bytes)
}

/// Decode a 32-byte value from base58 or hex string.
/// Strips "Public/" or "Private/" prefix if present before decoding.
///
/// # Errors
///
/// When the input is neither 32 bytes of base58 nor 64 hex characters.
pub fn decode_bytes_32(input: &str) -> Result<[u8; 32], String> {
    spel_framework_core::pda::parse_bytes32(input)
}

/// Parse an account ID, returning the decoded bytes and whether it had a "Private/" prefix.
///
/// # Errors
///
/// When the id doesn't decode to 32 bytes (see [`decode_bytes_32`]).
pub fn parse_account_id(input: &str) -> Result<([u8; 32], bool), String> {
    let is_private = input.starts_with("Private/");
    let bytes = decode_bytes_32(input)?;
    Ok((bytes, is_private))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_ascii_hex_is_an_error_not_a_panic() {
        let error = hex_decode("aéb").unwrap_err();
        assert!(error.contains("position 1"), "{error}");
        assert_eq!(hex_decode("0aff").unwrap(), vec![0x0a, 0xff]);
    }

    fn test_hex() -> String {
        // Use 0x prefix to force hex (not base58) decoding
        format!("0x{}", "ab".repeat(32))
    }

    #[test]
    fn test_parse_account_id_not_private() {
        let (bytes, is_priv) = parse_account_id(&test_hex()).unwrap();
        assert_eq!(bytes, [0xab; 32]);
        assert!(!is_priv);
    }

    #[test]
    fn test_parse_account_id_private_prefix_hex() {
        let input = format!("Private/{}", test_hex());
        let (bytes, is_priv) = parse_account_id(&input).unwrap();
        assert_eq!(bytes, [0xab; 32]);
        assert!(is_priv, "Private/ prefix should set is_priv=true");
    }

    #[test]
    fn test_parse_account_id_public_prefix_not_private() {
        let input = format!("Public/{}", test_hex());
        let (_, is_priv) = parse_account_id(&input).unwrap();
        assert!(!is_priv, "Public/ prefix should not set is_priv");
    }

    #[test]
    fn test_decode_bytes_32_strips_private_prefix() {
        let with_prefix = format!("Private/{}", test_hex());
        let without = decode_bytes_32(&with_prefix).unwrap();
        let direct = decode_bytes_32(&test_hex()).unwrap();
        assert_eq!(without, direct);
    }

    #[test]
    fn test_parse_account_id_private_prefix_0x() {
        let hex = format!("0x{}", "cd".repeat(32));
        let input = format!("Private/{}", hex);
        let (bytes, is_priv) = parse_account_id(&input).unwrap();
        assert_eq!(bytes, [0xcd; 32]);
        assert!(is_priv);
    }
}
