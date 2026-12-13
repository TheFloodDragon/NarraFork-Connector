//! NF accepts line/block comments and trailing commas in hand-edited server settings. Keep all
//! Connector-owned records strict JSON. As in NF, a successful settings save emits plain JSON.
use serde_json::Value;

pub(crate) fn parse_server(mut bytes: Vec<u8>) -> Option<Value> {
    // Keep separators as whitespace so a comment can never join two tokens into a new value.
    let mut i = 0;
    let mut prev = None;
    let mut trailing = None;
    if bytes.starts_with(b"\xef\xbb\xbf") {
        i = 3;
    }
    let start = i;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                i += 1;
                while *bytes.get(i)? != b'"' {
                    if bytes[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                let begin = i;
                i += 2;
                while i < bytes.len() && !matches!(bytes[i], b'\r' | b'\n') {
                    i += 1;
                }
                bytes[begin..i].fill(b' ');
                continue;
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                let begin = i;
                i += 2;
                i += bytes[i..].windows(2).position(|w| w == b"*/")? + 2;
                bytes[begin..i].fill(b' ');
                continue;
            }
            b' ' | b'\t' | b'\n' | b'\r' => {
                i += 1;
                continue;
            }
            b'}' | b']' => {
                if let Some(index) = trailing {
                    bytes[index] = b' ';
                }
            }
            _ => {}
        }
        trailing =
            (bytes[i] == b',' && !matches!(prev, None | Some(b'[' | b'{' | b','))).then_some(i);
        prev = Some(bytes[i]);
        i += 1;
    }
    serde_json::from_slice::<Value>(&bytes[start..])
        .ok()
        .filter(Value::is_object)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn settings_match_nf_jsonc_without_corrupting_strings() {
        let text = br#"{ // defaults
            "url": "https://example.test/a/*b*/", "text":"\" ,] //",
            "nested": [1, { "yes": true, /* trailing */ },],
        }"#;
        assert_eq!(
            parse_server(text.to_vec()),
            Some(json!({
                "url": "https://example.test/a/*b*/", "text":"\" ,] //", "nested":[1, {"yes":true}]
            }))
        );
    }

    #[test]
    fn malformed_settings_are_not_repaired_by_guessing() {
        for raw in [
            "[,]",
            "{,}",
            "{}/*",
            r#"{"a":1/*x*/2}"#,
            r#"{"a":[,]}"#,
            r#"{"a":1,,}"#,
            r#"{"x":"unterminated}"#,
        ] {
            assert!(parse_server(raw.as_bytes().to_vec()).is_none());
        }
    }
}
