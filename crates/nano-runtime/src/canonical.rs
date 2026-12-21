//! RFC 8785 argument canonicalization and SHA-256 argument hashes.

use nano_prebuilt::ToolDescriptor;
use nano_types::{GraphError, Result};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::backend::normalize_virtual_path;

/// Canonical arguments plus their lowercase hex SHA-256 hash.
#[derive(Clone, Debug, PartialEq)]
pub struct CanonicalCall {
    /// Canonical JSON object.
    pub arguments: Value,
    /// Lowercase hex SHA-256 of the canonical bytes.
    pub args_hash: String,
    /// Canonical bytes used to compute [`Self::args_hash`].
    pub bytes: Vec<u8>,
}

/// Canonicalizes tool arguments and returns the SHA-256 hash.
pub fn canonicalize_arguments(
    arguments: &Value,
    descriptor: &ToolDescriptor,
) -> Result<CanonicalCall> {
    let mut object = match arguments {
        Value::Object(map) => map.clone(),
        other => {
            let mut wrapped = Map::new();
            wrapped.insert("value".into(), other.clone());
            wrapped
        }
    };
    normalize_argument_paths(&mut object, descriptor)?;
    mark_shell_command(&mut object, descriptor);
    let arguments = Value::Object(object);
    let bytes = canonical_json_bytes(&arguments)?;
    let args_hash = sha256_hex(&bytes);
    Ok(CanonicalCall {
        arguments,
        args_hash,
        bytes,
    })
}

/// Serializes `value` with RFC 8785 JSON Canonicalization Scheme rules.
pub fn canonical_json_bytes(value: &Value) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    write_canonical(value, &mut out)?;
    Ok(out)
}

/// Returns the lowercase hex SHA-256 of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex
}

fn normalize_argument_paths(
    object: &mut Map<String, Value>,
    descriptor: &ToolDescriptor,
) -> Result<()> {
    let mut keys = descriptor.argument_paths.clone();
    for key in ["path", "cwd", "base"] {
        if !keys.iter().any(|existing| existing == key) {
            keys.push(key.to_owned());
        }
    }
    for key in keys {
        let Some(value) = object.get_mut(&key) else {
            continue;
        };
        match value {
            Value::String(path) => {
                *path = normalize_policy_path(path)?;
            }
            Value::Null => {}
            _ => {
                return Err(GraphError::InvalidToolArguments(format!(
                    "path argument `{key}` must be a string"
                )));
            }
        }
    }
    Ok(())
}

fn mark_shell_command(object: &mut Map<String, Value>, descriptor: &ToolDescriptor) {
    let has_argv = object
        .get("argv")
        .and_then(Value::as_array)
        .is_some_and(|argv| !argv.is_empty());
    let command_keys = if descriptor.argument_commands.is_empty() {
        vec!["command".to_owned()]
    } else {
        descriptor.argument_commands.clone()
    };
    let has_shell_string = command_keys.iter().any(|key| {
        object
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|command| !command.is_empty())
    });
    if has_shell_string && !has_argv {
        object.insert("shell".into(), Value::Bool(true));
    }
}

/// Normalizes a policy path with the same POSIX rules as the backend.
pub fn normalize_policy_path(path: &str) -> Result<String> {
    normalize_virtual_path(path).map_err(|error| {
        GraphError::InvalidToolArguments(format!("path `{path}` is invalid: {error}"))
    })
}

fn write_canonical(value: &Value, out: &mut Vec<u8>) -> Result<()> {
    match value {
        Value::Null => out.extend_from_slice(b"null"),
        Value::Bool(true) => out.extend_from_slice(b"true"),
        Value::Bool(false) => out.extend_from_slice(b"false"),
        Value::Number(number) => write_canonical_number(number, out)?,
        Value::String(text) => write_canonical_string(text, out),
        Value::Array(items) => {
            out.push(b'[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(b',');
                }
                write_canonical(item, out)?;
            }
            out.push(b']');
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push(b'{');
            for (index, key) in keys.iter().enumerate() {
                if index > 0 {
                    out.push(b',');
                }
                write_canonical_string(key, out);
                out.push(b':');
                write_canonical(&map[*key], out)?;
            }
            out.push(b'}');
        }
    }
    Ok(())
}

fn write_canonical_number(number: &serde_json::Number, out: &mut Vec<u8>) -> Result<()> {
    if let Some(value) = number.as_i64() {
        out.extend_from_slice(value.to_string().as_bytes());
        return Ok(());
    }
    if let Some(value) = number.as_u64() {
        out.extend_from_slice(value.to_string().as_bytes());
        return Ok(());
    }
    let Some(value) = number.as_f64() else {
        return Err(GraphError::InvalidToolArguments(
            "non-finite JSON number".into(),
        ));
    };
    if !value.is_finite() {
        return Err(GraphError::InvalidToolArguments(
            "non-finite JSON number".into(),
        ));
    }
    if value == 0.0 {
        out.extend_from_slice(b"0");
        return Ok(());
    }
    let rendered = es6_number(value);
    out.extend_from_slice(rendered.as_bytes());
    Ok(())
}

fn es6_number(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() <= 9_007_199_254_740_991.0 {
        return format!("{value:.0}");
    }
    let mut rendered = format!("{value}");
    if rendered.contains('e') || rendered.contains('E') {
        rendered = rendered.replace('E', "e");
    }
    rendered
}

fn write_canonical_string(text: &str, out: &mut Vec<u8>) {
    out.push(b'"');
    for ch in text.chars() {
        match ch {
            '"' => out.extend_from_slice(br#"\""#),
            '\\' => out.extend_from_slice(br#"\\"#),
            '\u{0008}' => out.extend_from_slice(br#"\b"#),
            '\u{000c}' => out.extend_from_slice(br#"\f"#),
            '\n' => out.extend_from_slice(br#"\n"#),
            '\r' => out.extend_from_slice(br#"\r"#),
            '\t' => out.extend_from_slice(br#"\t"#),
            ch if (ch as u32) < 0x20 => {
                out.extend_from_slice(format!("\\u{:04x}", ch as u32).as_bytes());
            }
            ch => {
                let mut buf = [0; 4];
                out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
            }
        }
    }
    out.push(b'"');
}

#[cfg(test)]
mod tests {
    use super::*;
    use nano_prebuilt::{Effect, ToolDescriptor};
    use serde_json::json;

    fn read_descriptor() -> ToolDescriptor {
        let mut descriptor = ToolDescriptor::with_effects("read_file", "read", vec![Effect::Read]);
        descriptor.argument_paths = vec!["path".into()];
        descriptor
    }

    #[test]
    fn canonical_hash_is_stable_across_key_order() {
        let left = canonicalize_arguments(
            &json!({ "b": 1, "a": { "z": true, "m": "x" } }),
            &read_descriptor(),
        )
        .expect("left");
        let right = canonicalize_arguments(
            &json!({ "a": { "m": "x", "z": true }, "b": 1 }),
            &read_descriptor(),
        )
        .expect("right");
        assert_eq!(left.args_hash, right.args_hash);
        assert_eq!(
            String::from_utf8(left.bytes).unwrap(),
            r#"{"a":{"m":"x","z":true},"b":1}"#
        );
    }

    #[test]
    fn path_normalization_and_invalid_paths() {
        let canonical = canonicalize_arguments(
            &json!({ "path": "/workspace/./a/../b.rs" }),
            &read_descriptor(),
        )
        .expect("normalize");
        assert_eq!(canonical.arguments["path"], json!("/workspace/b.rs"));
        let error = canonicalize_arguments(&json!({ "path": "/ok/\0/x" }), &read_descriptor())
            .expect_err("nul");
        assert_eq!(
            error.error_code(),
            nano_types::ErrorCode::InvalidToolArguments
        );
        let error = canonicalize_arguments(&json!({ "path": "../secret" }), &read_descriptor())
            .expect_err("escape");
        assert_eq!(
            error.error_code(),
            nano_types::ErrorCode::InvalidToolArguments
        );
    }

    #[test]
    fn shell_string_is_marked_without_argv() {
        let mut descriptor = ToolDescriptor::with_effects("execute", "exec", vec![Effect::Exec]);
        descriptor.argument_commands = vec!["command".into()];
        descriptor.argument_paths = vec!["cwd".into()];
        let canonical = canonicalize_arguments(
            &json!({ "command": "echo hi", "cwd": "/tmp/./work" }),
            &descriptor,
        )
        .expect("shell");
        assert_eq!(canonical.arguments["shell"], json!(true));
        assert_eq!(canonical.arguments["cwd"], json!("/tmp/work"));
    }
}
