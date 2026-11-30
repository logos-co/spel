//! IDL type-aware value parsing from CLI strings.

use crate::hex::{hex_decode, hex_encode};
use spel_framework_core::idl::{IdlField, IdlType, IdlTypeDef};

/// A parsed CLI value with type information preserved.
#[derive(Debug, Clone)]
pub enum ParsedValue {
    Bool(bool),
    U8(u8),
    U16(u16),
    U32(u32),
    U64(u64),
    U128(u128),
    I8(i8),
    I16(i16),
    I32(i32),
    I64(i64),
    I128(i128),
    Str(String),
    ByteArray(Vec<u8>),         // [u8; N]
    U32Array(Vec<u32>),         // [u32; N] / ProgramId
    ByteArrayVec(Vec<Vec<u8>>), // Vec<[u8; 32]>
    StringVec(Vec<String>),     // Vec<String>
    Seq(Vec<ParsedValue>),      // Vec<u64> / Vec<u128> / Vec<bool>, one element per entry
    None,                       // Option::None
    Some(Box<ParsedValue>),     // Option::Some
    Struct(Vec<(String, IdlType, ParsedValue)>),
    EnumVariant {
        name: String,
        index: u32,
        fields: Vec<(String, IdlType, ParsedValue)>,
    },
    Raw(String), // fallback
}

impl std::fmt::Display for ParsedValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ParsedValue::Bool(v) => write!(f, "{}", v),
            ParsedValue::U8(v) => write!(f, "{}", v),
            ParsedValue::U16(v) => write!(f, "{}", v),
            ParsedValue::U32(v) => write!(f, "{}", v),
            ParsedValue::U64(v) => write!(f, "{}", v),
            ParsedValue::U128(v) => write!(f, "{}", v),
            ParsedValue::I8(v) => write!(f, "{}", v),
            ParsedValue::I16(v) => write!(f, "{}", v),
            ParsedValue::I32(v) => write!(f, "{}", v),
            ParsedValue::I64(v) => write!(f, "{}", v),
            ParsedValue::I128(v) => write!(f, "{}", v),
            ParsedValue::Str(s) => write!(f, "\"{}\"", s),
            ParsedValue::ByteArray(bytes) => {
                if let Ok(s) = std::str::from_utf8(bytes) {
                    if s.chars().all(|c| c.is_ascii_graphic() || c == ' ') {
                        let trimmed = s.trim_end_matches('\0');
                        return write!(f, "\"{}\" (hex: {})", trimmed, hex_encode(bytes));
                    }
                }
                write!(f, "0x{}", hex_encode(bytes))
            },
            ParsedValue::U32Array(vals) => {
                let strs: Vec<String> = vals.iter().map(|v| v.to_string()).collect();
                write!(f, "[{}]", strs.join(", "))
            },
            ParsedValue::ByteArrayVec(vecs) => {
                let strs: Vec<String> = vecs
                    .iter()
                    .map(|v| format!("0x{}", hex_encode(v)))
                    .collect();
                write!(f, "[{}]", strs.join(", "))
            },
            ParsedValue::StringVec(strs) => {
                let quoted: Vec<String> = strs.iter().map(|s| format!("\"{}\"", s)).collect();
                write!(f, "[{}]", quoted.join(", "))
            },
            ParsedValue::Seq(items) => {
                let strs: Vec<String> = items.iter().map(|v| v.to_string()).collect();
                write!(f, "[{}]", strs.join(", "))
            },
            ParsedValue::None => write!(f, "None"),
            ParsedValue::Some(inner) => write!(f, "Some({})", inner),
            ParsedValue::EnumVariant { name, fields, .. } => {
                if fields.is_empty() {
                    write!(f, "{}", name)
                } else {
                    let parts: Vec<String> = fields
                        .iter()
                        .map(|(n, _, v)| format!("{}: {}", n, v))
                        .collect();
                    write!(f, "{} {{ {} }}", name, parts.join(", "))
                }
            },
            ParsedValue::Struct(fields) => {
                let parts: Vec<String> = fields
                    .iter()
                    .map(|(n, _, v)| format!("{}: {}", n, v))
                    .collect();
                write!(f, "{{ {} }}", parts.join(", "))
            },
            ParsedValue::Raw(s) => write!(f, "{}", s),
        }
    }
}

/// Little-endian `u32` limbs of `bytes`, four bytes each (a trailing partial limb is dropped).
fn le_u32_limbs(bytes: &[u8]) -> Vec<u32> {
    let (limbs, _) = bytes.as_chunks::<4>();
    limbs.iter().map(|limb| u32::from_le_bytes(*limb)).collect()
}

/// Parse a CLI string value according to its IDL type.
///
/// # Errors
///
/// When `raw` isn't a valid value of `ty`, or `ty` names a type the IDL doesn't define.
pub fn parse_value(raw: &str, ty: &IdlType, types: &[IdlTypeDef]) -> Result<ParsedValue, String> {
    match ty {
        IdlType::Primitive(p) => parse_primitive(raw, p),
        IdlType::Array { array } => parse_array(raw, &array.0, array.1),
        IdlType::Vec { vec } => parse_vec(raw, vec),
        IdlType::Option { option } => {
            if raw == "none" || raw == "null" || raw.is_empty() {
                Ok(ParsedValue::None)
            } else {
                Ok(ParsedValue::Some(Box::new(parse_value(
                    raw, option, types,
                )?)))
            }
        },
        IdlType::Defined { defined } => parse_defined(raw, defined, types),
    }
}

/// Parse a user-defined type by looking its definition up in the IDL.
///
/// Accepted syntax:
/// - a bare variant name for unit variants
/// - a one-key JSON object for payload variants
fn parse_defined(raw: &str, name: &str, types: &[IdlTypeDef]) -> Result<ParsedValue, String> {
    let def = types
        .iter()
        .find(|t| t.name == name)
        .ok_or_else(|| format!("type '{name}' not found in the IDL's type section"))?;
    if def.kind == "struct" {
        let json: serde_json::Value = serde_json::from_str(raw)
            .map_err(|e| format!("expected a JSON object for struct '{name}': {e}"))?;
        return Ok(ParsedValue::Struct(parse_json_fields(
            &json,
            &def.fields,
            name,
            types,
        )?));
    }

    // Bare word
    if let Some((index, variant)) = def.variants.iter().enumerate().find(|(_, v)| v.name == raw) {
        if !variant.fields.is_empty() {
            return Err(format!(
                "variant '{raw}' of '{name}' has fields; pass JSON: {{\"{raw}\": {{ ... }} }}"
            ));
        }
        return Ok(ParsedValue::EnumVariant {
            name: variant.name.clone(),
            index: index as u32,
            fields: vec![],
        });
    }

    // JSON object
    // Neither a variant name nor JSON: the JSON error says less than the list of variants.
    let Ok(json) = serde_json::from_str::<serde_json::Value>(raw) else {
        let names: Vec<&str> = def.variants.iter().map(|v| v.name.as_str()).collect();
        return Err(format!(
            "expected one of [{}] or a JSON object for '{name}'",
            names.join(", ")
        ));
    };
    let (variant_name, payload) = match json.as_object().map(|o| (o.len(), o.iter().next())) {
        Some((1, Some(entry))) => entry,
        _ => {
            return Err(
                "expected a JSON object with exactly one key (the variant name)".to_string(),
            )
        },
    };

    let (index, variant) = def
        .variants
        .iter()
        .enumerate()
        .find(|(_, v)| &v.name == variant_name)
        .ok_or_else(|| format!("'{variant_name}' is not a variant of '{name}'"))?;

    Ok(ParsedValue::EnumVariant {
        name: variant.name.clone(),
        index: index as u32,
        fields: parse_json_fields(payload, &variant.fields, variant_name, types)?,
    })
}

/// Parse `fields` from a JSON object keyed by field name, or from a JSON array for positional
/// fields, in the IDL's declaration order.
fn parse_json_fields(
    json: &serde_json::Value,
    fields: &[IdlField],
    owner: &str,
    types: &[IdlTypeDef],
) -> Result<Vec<(String, IdlType, ParsedValue)>, String> {
    let positional = fields.iter().all(IdlField::is_positional);
    let mut parsed = Vec::new();
    for (i, field) in fields.iter().enumerate() {
        let field_json = if positional && json.is_array() {
            json.get(i)
        } else {
            json.get(&field.name)
        }
        .ok_or_else(|| format!("missing field '{}' for '{owner}'", field.name))?;
        // parse_value expects the CLI's raw-string form: strings drop their
        // JSON quotes (hex stays hex), everything else keeps its JSON text.
        let field_raw = match field_json {
            serde_json::Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        let value = parse_value(&field_raw, &field.type_, types)
            .map_err(|e| format!("field '{}': {e}", field.name))?;
        parsed.push((field.name.clone(), field.type_.clone(), value));
    }
    Ok(parsed)
}

fn parse_primitive(raw: &str, prim: &str) -> Result<ParsedValue, String> {
    match prim {
        "u8" => raw
            .parse::<u8>()
            .map(ParsedValue::U8)
            .map_err(|e| format!("Invalid u8 '{}': {}", raw, e)),
        "u16" => raw
            .parse::<u16>()
            .map(ParsedValue::U16)
            .map_err(|e| format!("Invalid u16 '{}': {}", raw, e)),
        "u32" => raw
            .parse::<u32>()
            .map(ParsedValue::U32)
            .map_err(|e| format!("Invalid u32 '{}': {}", raw, e)),
        "u64" => raw
            .parse::<u64>()
            .map(ParsedValue::U64)
            .map_err(|e| format!("Invalid u64 '{}': {}", raw, e)),
        "u128" => raw
            .parse::<u128>()
            .map(ParsedValue::U128)
            .map_err(|e| format!("Invalid u128 '{}': {}", raw, e)),
        "i8" => raw
            .parse::<i8>()
            .map(ParsedValue::I8)
            .map_err(|e| format!("Invalid i8 '{}': {}", raw, e)),
        "i16" => raw
            .parse::<i16>()
            .map(ParsedValue::I16)
            .map_err(|e| format!("Invalid i16 '{}': {}", raw, e)),
        "i32" => raw
            .parse::<i32>()
            .map(ParsedValue::I32)
            .map_err(|e| format!("Invalid i32 '{}': {}", raw, e)),
        "i64" => raw
            .parse::<i64>()
            .map(ParsedValue::I64)
            .map_err(|e| format!("Invalid i64 '{}': {}", raw, e)),
        "i128" => raw
            .parse::<i128>()
            .map(ParsedValue::I128)
            .map_err(|e| format!("Invalid i128 '{}': {}", raw, e)),
        "program_id" => parse_program_id(raw),
        // `AccountId` serializes via `SerializeDisplay` (base58 string), so normalize the
        // input (base58 or 0x-hex) to canonical base58 and carry it as a string.
        "account_id" => {
            let bytes = crate::hex::decode_bytes_32(raw)?;
            Ok(ParsedValue::Str(lee::AccountId::new(bytes).to_string()))
        },
        "bool" => match raw {
            "true" | "1" | "yes" => Ok(ParsedValue::Bool(true)),
            "false" | "0" | "no" => Ok(ParsedValue::Bool(false)),
            _ => Err(format!("Invalid bool '{}': expected true/false", raw)),
        },
        "string" | "String" => Ok(ParsedValue::Str(raw.to_string())),
        other => Ok(ParsedValue::Raw(format!("{}({})", other, raw))),
    }
}

fn parse_program_id(raw: &str) -> Result<ParsedValue, String> {
    if raw.contains(',') {
        let parts: Vec<&str> = raw.split(',').map(|s| s.trim()).collect();
        if parts.len() != 8 {
            return Err(format!("ProgramId needs 8 u32 values, got {}", parts.len()));
        }
        let mut vals = Vec::with_capacity(8);
        for (i, p) in parts.iter().enumerate() {
            let v = if p.starts_with("0x") || p.starts_with("0X") {
                u32::from_str_radix(&p[2..], 16)
            } else {
                p.parse::<u32>()
            };
            vals.push(v.map_err(|e| format!("ProgramId[{}] invalid u32 '{}': {}", i, p, e))?);
        }
        Ok(ParsedValue::U32Array(vals))
    } else if raw.len() == 64 && raw.chars().all(|c| c.is_ascii_hexdigit()) {
        let bytes = hex_decode(raw)?;
        Ok(ParsedValue::U32Array(le_u32_limbs(&bytes)))
    } else {
        // base58 (or 0x-prefixed hex) ImageID → little-endian u32 limbs, matching the bare-hex
        // branch above so all representations of the same ProgramId agree.
        //
        // #243: `decode_bytes_32` strips `Public/`/`Private/` prefixes and accepts any
        // base58 string that decodes to 32 bytes. Left unchecked that silently reinterprets
        // an account id (or a mistyped value) as a ProgramId and builds the transaction
        // against the wrong program with no diagnostic. A ProgramId is an ImageID — never
        // account-prefixed — so reject account prefixes, and require base58 input to be
        // canonical (re-encode to exactly the input) instead of accepting junk that merely
        // happens to decode to 32 bytes.
        if raw.starts_with("Public/") || raw.starts_with("Private/") {
            return Err(format!(
                "Invalid ProgramId '{}': that is an account id (Public/Private prefix). A ProgramId \
                 is an ImageID: 8 comma-separated u32s, a 64-char hex string, or base58.",
                raw
            ));
        }
        // The decode error is about one form; this names all three.
        let Ok(bytes) = crate::hex::decode_bytes_32(raw) else {
            return Err(format!(
                "Invalid ProgramId '{}': expected 8 comma-separated u32s, a 64-char hex ImageID, or base58",
                raw
            ));
        };
        // Hex is unambiguous (fixed 64-char length, validated on decode); base58 is dense,
        // so require the decoded bytes to re-encode to exactly the input — rejecting
        // non-canonical / accidentally-32-byte-decodable strings rather than accepting them.
        let hex_body = raw
            .strip_prefix("0x")
            .or_else(|| raw.strip_prefix("0X"))
            .unwrap_or(raw);
        let is_hex = hex_body.len() == 64 && hex_body.bytes().all(|b| b.is_ascii_hexdigit());
        if !is_hex {
            use base58::ToBase58;
            let canonical = bytes.to_base58();
            if canonical != raw {
                return Err(format!(
                    "Invalid ProgramId '{}': not a canonical base58 ImageID (its 32 bytes re-encode to '{}')",
                    raw, canonical
                ));
            }
        }
        Ok(ParsedValue::U32Array(le_u32_limbs(&bytes)))
    }
}

fn parse_array(raw: &str, elem_type: &IdlType, size: usize) -> Result<ParsedValue, String> {
    match elem_type {
        IdlType::Primitive(p) if p == "u8" => {
            if raw.len() == size * 2 && raw.chars().all(|c| c.is_ascii_hexdigit()) {
                let bytes = hex_decode(raw)?;
                if bytes.len() != size {
                    return Err(format!("Expected {} bytes, got {}", size, bytes.len()));
                }
                Ok(ParsedValue::ByteArray(bytes))
            } else if raw.starts_with("0x") || raw.starts_with("0X") {
                let hex = &raw[2..];
                let bytes = hex_decode(hex)?;
                if bytes.len() != size {
                    return Err(format!(
                        "Expected {} bytes from hex, got {}",
                        size,
                        bytes.len()
                    ));
                }
                Ok(ParsedValue::ByteArray(bytes))
            } else {
                let str_bytes = raw.as_bytes();
                if str_bytes.len() > size {
                    return Err(format!(
                        "String '{}' is {} bytes, max {} for [u8; {}]",
                        raw,
                        str_bytes.len(),
                        size,
                        size
                    ));
                }
                // Right-padded with zeros.
                let mut bytes = str_bytes.to_vec();
                bytes.resize(size, 0);
                Ok(ParsedValue::ByteArray(bytes))
            }
        },
        IdlType::Primitive(p) if p == "u32" => {
            let parts: Vec<&str> = raw.split(',').map(|s| s.trim()).collect();
            if parts.len() != size {
                return Err(format!("Expected {} u32 values, got {}", size, parts.len()));
            }
            let mut vals = Vec::with_capacity(size);
            for p in &parts {
                vals.push(
                    p.parse::<u32>()
                        .map_err(|e| format!("Invalid u32 '{}': {}", p, e))?,
                );
            }
            Ok(ParsedValue::U32Array(vals))
        },
        _ => Ok(ParsedValue::Raw(raw.to_string())),
    }
}

fn parse_vec(raw: &str, elem_type: &IdlType) -> Result<ParsedValue, String> {
    match elem_type {
        IdlType::Array { array } => match &*array.0 {
            IdlType::Primitive(p) if p == "u8" => {
                let size = array.1;
                if raw.is_empty() {
                    return Ok(ParsedValue::ByteArrayVec(vec![]));
                }
                let parts: Vec<&str> = raw.split(',').map(|s| s.trim()).collect();
                let mut result = Vec::with_capacity(parts.len());
                for (i, part) in parts.iter().enumerate() {
                    if size == 32 {
                        let bytes = crate::hex::decode_bytes_32(part)
                            .map_err(|e| format!("Element [{}]: {}", i, e))?;
                        result.push(bytes.to_vec());
                    } else {
                        let hex = part
                            .strip_prefix("0x")
                            .or_else(|| part.strip_prefix("0X"))
                            .unwrap_or(part);
                        let bytes =
                            hex_decode(hex).map_err(|e| format!("Element [{}]: {}", i, e))?;
                        if bytes.len() != size {
                            return Err(format!(
                                "Element [{}]: expected {} bytes, got {} from '{}'",
                                i,
                                size,
                                bytes.len(),
                                part
                            ));
                        }
                        result.push(bytes);
                    }
                }
                Ok(ParsedValue::ByteArrayVec(result))
            },
            _ => Ok(ParsedValue::Raw(raw.to_string())),
        },
        // Vec<u8> / Vec<u32> — comma-separated decimal values. A bad element is an error naming
        // it, not a fallback that the serializer would refuse or (for u32) skip.
        IdlType::Primitive(p) if p == "u8" => {
            csv_elements(raw, p, |part| part.parse::<u8>()).map(ParsedValue::ByteArray)
        },
        IdlType::Primitive(p) if p == "u32" => {
            csv_elements(raw, p, |part| part.parse::<u32>()).map(ParsedValue::U32Array)
        },
        // Vec of the other integers, bool and account_id — comma-separated values, parsed
        // element by element with the primitive parser. An empty (or whitespace-only) string is
        // an empty list; an empty element inside a non-empty list (`"1,,2"`, `","`) is an error
        // rather than being silently dropped.
        IdlType::Primitive(p)
            if matches!(
                p.as_str(),
                "u16"
                    | "u64"
                    | "u128"
                    | "i8"
                    | "i16"
                    | "i32"
                    | "i64"
                    | "i128"
                    | "bool"
                    | "account_id"
            ) =>
        {
            if raw.trim().is_empty() {
                return Ok(ParsedValue::Seq(Vec::new()));
            }
            let mut items = Vec::new();
            for (i, part) in raw.split(',').map(str::trim).enumerate() {
                if part.is_empty() {
                    return Err(format!("Element [{}]: empty element in Vec<{}>", i, p));
                }
                let item =
                    parse_primitive(part, p).map_err(|e| format!("Element [{}]: {}", i, e))?;
                items.push(item);
            }
            Ok(ParsedValue::Seq(items))
        },
        _ => Ok(ParsedValue::Raw(raw.to_string())),
    }
}

/// The comma-separated elements of `raw`, each parsed with `parse`. An empty (or
/// whitespace-only) string is an empty list; an empty or invalid element is an error naming its
/// position.
fn csv_elements<T, E: std::fmt::Display>(
    raw: &str,
    elem: &str,
    parse: impl Fn(&str) -> Result<T, E>,
) -> Result<Vec<T>, String> {
    if raw.trim().is_empty() {
        return Ok(Vec::new());
    }
    raw.split(',')
        .map(str::trim)
        .enumerate()
        .map(|(i, part)| {
            if part.is_empty() {
                return Err(format!("Element [{i}]: empty element in Vec<{elem}>"));
            }
            parse(part).map_err(|e| format!("Element [{i}]: invalid {elem} '{part}': {e}"))
        })
        .collect()
}

/// Build a `ParsedValue::StringVec` from one or more repeated `--flag <value>`
/// occurrences on the CLI.  The caller is expected to have collected every
/// occurrence of the flag — empty input yields an empty vec, matching the
/// IDL contract `Vec<String>`.
pub fn parse_string_vec(values: &[String]) -> ParsedValue {
    ParsedValue::StringVec(values.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;
    use spel_framework_core::idl::IdlType;

    #[test]
    fn pda_seed_from_bytes32_arg() {
        // Simulate what happens when IDL has a [u8; 32] arg used as a PDA seed:
        // 1. IDL declares arg type as Array { array: (Primitive("u8"), 32) }
        // 2. User passes hex string on CLI
        // 3. parse_value should produce ParsedValue::ByteArray(...)
        // 4. PDA resolver should extract the 32 bytes as seed material

        let idl_type = IdlType::Array {
            array: (Box::new(IdlType::Primitive("u8".to_string())), 32),
        };

        let hex_input = "4343434343434343434343434343434343434343434343434343434343434343";
        let parsed =
            parse_value(hex_input, &idl_type, &[]).expect("should parse [u8; 32] from hex");

        // Must be ByteArray, not Raw — Raw causes PDA computation to fail
        match &parsed {
            ParsedValue::ByteArray(bytes) => {
                assert_eq!(bytes.len(), 32);
                assert_eq!(bytes[0], 0x43);
            },
            other => panic!("expected ByteArray, got {:?}", other),
        }
    }

    #[test]
    fn parse_string_vec_multiple_values() {
        let parsed = parse_string_vec(&["foo".to_string(), "bar".to_string(), "baz".to_string()]);
        match parsed {
            ParsedValue::StringVec(v) => assert_eq!(v, vec!["foo", "bar", "baz"]),
            other => panic!("expected StringVec, got {:?}", other),
        }
    }

    #[test]
    fn parse_string_vec_empty_input_yields_empty_vec() {
        match parse_string_vec(&[]) {
            ParsedValue::StringVec(v) => assert!(v.is_empty()),
            other => panic!("expected empty StringVec, got {:?}", other),
        }
    }

    #[test]
    fn parse_string_vec_single_element_yields_singleton() {
        match parse_string_vec(&["bafybeionly".to_string()]) {
            ParsedValue::StringVec(v) => assert_eq!(v, vec!["bafybeionly"]),
            other => panic!("expected StringVec, got {:?}", other),
        }
    }

    #[test]
    fn parse_string_vec_preserves_commas_in_elements() {
        // Repetition contract: an element containing a comma is one element,
        // never split.  This is the user-facing difference from the previous
        // CSV approach.
        let parsed = parse_string_vec(&["foo,bar".to_string(), "baz".to_string()]);
        match parsed {
            ParsedValue::StringVec(v) => assert_eq!(v, vec!["foo,bar", "baz"]),
            other => panic!("expected StringVec, got {:?}", other),
        }
    }

    #[test]
    fn primitive_bytes32_string_does_not_parse_as_byte_array() {
        // This is the bug: the macro emits Primitive("[u8; 32]") which
        // falls through to Raw instead of being parsed as a byte array.
        // This test documents the broken behavior that the macro fix addresses.
        let buggy_type = IdlType::Primitive("[u8; 32]".to_string());

        let hex_input = "4343434343434343434343434343434343434343434343434343434343434343";
        let parsed = parse_value(hex_input, &buggy_type, &[]).expect("should not error");

        // With Primitive("[u8; 32]"), parse_primitive doesn't recognize it → Raw
        assert!(
            matches!(&parsed, ParsedValue::Raw(_)),
            "Primitive('[u8; 32]') should fall through to Raw, got {:?}",
            parsed
        );
    }

    #[test]
    fn program_id_accepts_hex_and_canonical_base58() {
        // All legitimate ProgramId encodings still resolve to the same u32 limbs.
        let hex = "0000000100000002000000030000000400000005000000060000000700000008";
        let from_bare = parse_program_id(hex).expect("bare 64-char hex");
        let from_0x = parse_program_id(&format!("0x{hex}")).expect("0x-prefixed hex");
        assert_eq!(format!("{from_bare:?}"), format!("{from_0x:?}"));

        use base58::ToBase58;
        let bytes: [u8; 32] = crate::hex::decode_bytes_32(hex).unwrap();
        let from_b58 = parse_program_id(&bytes.to_base58()).expect("canonical base58 accepted");
        assert_eq!(format!("{from_b58:?}"), format!("{from_bare:?}"));
    }

    #[test]
    fn program_id_rejects_account_prefixed_input() {
        // #243: an account id (Public/Private prefix) must not be silently accepted
        // as a ProgramId — that would build the tx against the wrong program.
        use base58::ToBase58;
        let id = [7u8; 32].to_base58();

        let err = parse_program_id(&format!("Public/{id}"))
            .expect_err("Public/-prefixed account id must be rejected");
        assert!(err.contains("account id"), "unexpected error: {err}");

        assert!(
            parse_program_id(&format!("Private/{id}")).is_err(),
            "Private/-prefixed account id must be rejected"
        );

        // The bare 32-byte value is still a structurally valid ImageID (indistinguishable
        // from a program id without the prefix), so it is accepted.
        assert!(parse_program_id(&id).is_ok());
    }

    #[test]
    fn program_id_rejects_unrecognized_input() {
        // Fail-closed for junk that doesn't decode to a 32-byte ImageID.
        assert!(parse_program_id("not-a-program-id").is_err());
        assert!(parse_program_id("deadbeef").is_err());
    }

    fn vec_of(prim: &str) -> IdlType {
        IdlType::Vec {
            vec: Box::new(IdlType::Primitive(prim.to_string())),
        }
    }

    #[test]
    fn a_u16_parses() {
        let parsed = parse_value("65535", &IdlType::Primitive("u16".into()), &[]).unwrap();
        assert!(matches!(parsed, ParsedValue::U16(u16::MAX)));
        assert!(parse_value("65536", &IdlType::Primitive("u16".into()), &[]).is_err());
    }

    #[test]
    fn vecs_of_every_integer_parse_element_by_element() {
        for prim in ["u16", "i8", "i16", "i32", "i64", "i128"] {
            match parse_value("1, 0,2", &vec_of(prim), &[]) {
                Ok(ParsedValue::Seq(items)) => assert_eq!(items.len(), 3, "{prim}"),
                other => panic!("Vec<{prim}>: {other:?}"),
            }
        }
        assert!(parse_value("1,-1", &vec_of("i8"), &[]).is_ok());
    }

    #[test]
    fn a_bad_element_in_a_vec_of_u8_or_u32_is_named() {
        for prim in ["u8", "u32"] {
            let error = parse_value("1,x,3", &vec_of(prim), &[]).unwrap_err();
            assert!(
                error.contains("Element [1]") && error.contains("'x'"),
                "{prim}: {error}"
            );
            let error = parse_value("1,,3", &vec_of(prim), &[]).unwrap_err();
            assert!(error.contains("empty element"), "{prim}: {error}");
        }
    }

    #[test]
    fn an_empty_vec_of_u8_or_u32_is_an_empty_list() {
        assert!(matches!(
            parse_value("", &vec_of("u8"), &[]),
            Ok(ParsedValue::ByteArray(b)) if b.is_empty()
        ));
        assert!(matches!(
            parse_value(" ", &vec_of("u32"), &[]),
            Ok(ParsedValue::U32Array(v)) if v.is_empty()
        ));
    }

    #[test]
    fn a_vec_of_account_ids_encodes_like_borsh() {
        use lee_core::account::AccountId;
        let (a, b) = (AccountId::new([1; 32]), AccountId::new([2; 32]));
        let ty = vec_of("account_id");
        let parsed = parse_value(&format!("{a},{b}"), &ty, &[]).expect("parses");
        let bytes = crate::serialize::serialize_to_borsh(0, &[(&ty, &parsed)]).expect("encodes");
        // The variant's tag, then the field.
        let field = borsh::to_vec(&vec![[1_u8; 32], [2_u8; 32]]).unwrap();
        assert!(
            bytes.ends_with(&field) && bytes.len() - field.len() <= 4,
            "{bytes:?}"
        );
    }

    #[test]
    fn parse_vec_u128_from_csv() {
        let parsed = parse_value(
            "300, 700,340282366920938463463374607431768211455",
            &vec_of("u128"),
            &[],
        )
        .expect("Vec<u128> parses from a comma-separated list");
        match parsed {
            ParsedValue::Seq(items) => {
                assert_eq!(items.len(), 3);
                assert!(matches!(items[0], ParsedValue::U128(300)));
                assert!(matches!(items[1], ParsedValue::U128(700)));
                assert!(matches!(items[2], ParsedValue::U128(u128::MAX)));
            },
            other => panic!("expected ParsedValue::Seq, got {other:?}"),
        }
    }

    #[test]
    fn parse_vec_u64_and_bool_from_csv() {
        match parse_value("1,2,18446744073709551615", &vec_of("u64"), &[]).unwrap() {
            ParsedValue::Seq(items) => {
                assert!(matches!(items[2], ParsedValue::U64(u64::MAX)));
            },
            other => panic!("expected ParsedValue::Seq, got {other:?}"),
        }
        match parse_value("true,false, true", &vec_of("bool"), &[]).unwrap() {
            ParsedValue::Seq(items) => {
                assert!(matches!(items[0], ParsedValue::Bool(true)));
                assert!(matches!(items[1], ParsedValue::Bool(false)));
                assert!(matches!(items[2], ParsedValue::Bool(true)));
            },
            other => panic!("expected ParsedValue::Seq, got {other:?}"),
        }
    }

    #[test]
    fn parse_vec_u128_empty_string_is_empty_list() {
        for raw in ["", "  "] {
            match parse_value(raw, &vec_of("u128"), &[]).unwrap() {
                ParsedValue::Seq(items) => assert!(items.is_empty(), "{raw:?} must be empty"),
                other => panic!("expected ParsedValue::Seq, got {other:?}"),
            }
        }
    }

    #[test]
    fn parse_vec_rejects_empty_elements() {
        for (raw, idx) in [(",", 0), ("1,,2", 1), ("1, ,2", 1), ("1,2,", 2), (",1", 0)] {
            let err = parse_value(raw, &vec_of("u64"), &[]).unwrap_err();
            assert!(
                err.starts_with(&format!("Element [{idx}]:")),
                "{raw:?} -> {err}"
            );
            assert!(err.contains("empty element"), "{raw:?} -> {err}");
        }
        let err = parse_value("true,,false", &vec_of("bool"), &[]).unwrap_err();
        assert!(err.starts_with("Element [1]:"), "got: {err}");
    }

    #[test]
    fn parse_vec_u128_reports_the_offending_element() {
        let err = parse_value("300,seven,700", &vec_of("u128"), &[]).unwrap_err();
        assert!(err.starts_with("Element [1]:"), "got: {err}");
        assert!(err.contains("seven"), "got: {err}");
    }

    #[test]
    fn parse_vec_u128_display_is_bracketed_list() {
        let parsed = parse_value("300,700", &vec_of("u128"), &[]).unwrap();
        assert_eq!(parsed.to_string(), "[300, 700]");
    }

    #[test]
    fn parse_vec_u8_and_u32_keep_their_existing_representation() {
        assert!(matches!(
            parse_value("1,2", &vec_of("u8"), &[]).unwrap(),
            ParsedValue::ByteArray(_)
        ));
        assert!(matches!(
            parse_value("1,2", &vec_of("u32"), &[]).unwrap(),
            ParsedValue::U32Array(_)
        ));
    }
}
