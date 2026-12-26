use super::{checked_size, Result, WireError};
use crate::model::{Atom, Role};
use serde_json::Value;

pub(super) const TEXT_BYTES: usize = 64 * 1024;
const TOTAL_TEXT: usize = 512 * 1024;
const MAX_ATOMS: usize = 8192;

#[derive(Default)]
pub(super) struct Budget {
    atoms: usize,
    bytes: usize,
}
impl Budget {
    pub(super) fn atom(&mut self, atom: Atom) -> Result<Atom> {
        self.atoms += 1;
        checked_size(self.atoms, MAX_ATOMS)?;
        if let Atom::Text(s) = &atom {
            self.bytes += s.len();
            checked_size(self.bytes, TOTAL_TEXT)?;
        }
        Ok(atom)
    }
}

pub(super) fn role(row: &Value) -> Result<Role> {
    Ok(match row["role"].as_str().ok_or(WireError::Malformed)? {
        "user" => Role::User,
        "assistant" => Role::Assistant,
        "system" | "sys" => Role::System,
        _ => Role::Other,
    })
}

/// A command or an injection can have a second, superficially ordinary `text`
/// element containing its model-facing mirror. Do not use it as human prose.
pub(super) fn ordinary(row: &Value, role: Role) -> bool {
    let origin_ok = match row.get("origin") {
        None | Some(Value::Null) => true,
        Some(o) => matches!(
            (role, o.as_str()),
            (Role::User, Some("user")) | (Role::Assistant, Some("assistant"))
        ),
    };
    origin_ok
        && matches!(role, Role::User | Role::Assistant)
        && [
            "commandText",
            "command",
            "inputDocument",
            "approval",
            "form",
            "reasoning",
            "thinking",
        ]
        .iter()
        .all(|k| row[*k].is_null())
}

pub(super) fn user_parts_ok(parts: &[Value]) -> bool {
    parts.iter().all(|p| {
        matches!(
            p["type"].as_str(),
            Some("text" | "image" | "text_file" | "file_reference" | "audio" | "video" | "file")
        )
    })
}

fn plain_element(e: &Value) -> bool {
    e.as_object().is_some_and(|m| {
        m.keys().all(|k| {
            matches!(
                k.as_str(),
                "type"
                    | "text"
                    | "id"
                    | "outputIndex"
                    | "completed"
                    | "revision"
                    | "textOffset"
                    | "citations"
                    | "fileReferenceContext"
            )
        })
    })
}

pub(super) fn literal(text: &str, user_input: bool) -> Result<Atom> {
    checked_size(text.len(), TEXT_BYTES)?;
    let s = text.to_ascii_lowercase();
    // A URL or embedded credential is not an offline attachment. Treat the whole
    // element as opaque, rather than splitting a signed URL or returning half a label.
    let linked = [
        "://",
        "data:",
        "blob:",
        "javascript:",
        "](",
        "access_token=",
        "token=",
        "ticket=",
        // Share byte routes are capabilities even when written without an origin or Markdown.
        "api/shares/",
        "signature=",
        "authorization:",
        "<form",
        "<input",
        "<attachment",
        "<script",
    ]
    .iter()
    .any(|n| s.contains(*n))
        || s.split_whitespace()
            .any(|w| w.split_once('?').is_some_and(|(_, q)| q.contains('=')));
    let command = user_input && s.trim_start().starts_with(['/', '!']);
    let controls = text.chars().any(|c| {
        (c.is_control() && !matches!(c, '\t' | '\n' | '\r'))
            || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    });
    Ok(if linked || command || controls {
        Atom::Unknown
    } else {
        Atom::Text(text.to_owned())
    })
}

pub(super) fn element(
    e: &Value,
    allow_text: bool,
    user: bool,
    budget: &mut Budget,
) -> Result<Atom> {
    let kind = e.get("type").and_then(Value::as_str);
    let atom = match kind {
        Some("text") if allow_text && plain_element(e) => {
            literal(e["text"].as_str().ok_or(WireError::Malformed)?, user)?
        }
        Some("tool_use" | "tool_result" | "web_search" | "image_generation") => Atom::Tool,
        _ => Atom::Unknown,
    };
    budget.atom(atom)
}

// SQLite/JS createdAt in these commits is a date string. Only convert a
// recognizable timestamp with an explicit offset; never retain an unknown string.
pub(super) fn time(row: &Value) -> Option<i64> {
    iso_millis(row.get("createdAt")?.as_str()?)
}
fn iso_millis(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if !(20..=35).contains(&b.len())
        || !s.is_ascii()
        || (b[4], b[7], b[10], b[13], b[16]) != (b'-', b'-', b'T', b':', b':')
    {
        return None;
    }
    let n = |a: usize, end: usize| -> Option<i64> {
        let digits = b.get(a..end)?;
        if !digits.iter().all(u8::is_ascii_digit) {
            return None;
        }
        Some(
            digits
                .iter()
                .fold(0, |acc, ch| acc * 10 + i64::from(*ch - b'0')),
        )
    };
    let (year, month, day) = (n(0, 4)?, n(5, 7)?, n(8, 10)?);
    let (hour, minute, second) = (n(11, 13)?, n(14, 16)?, n(17, 19)?);
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let last = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return None,
    };
    if year == 0 || day == 0 || day > last || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let mut pos = 19;
    let mut ms = 0;
    if b[pos] == b'.' {
        pos += 1;
        let start = pos;
        while b.get(pos).is_some_and(u8::is_ascii_digit) {
            if pos - start < 3 {
                ms += i64::from(b[pos] - b'0') * [100, 10, 1][pos - start];
            }
            pos += 1;
        }
        if pos == start || pos - start > 9 {
            return None;
        }
    }
    let offset = match b.get(pos..)? {
        b"Z" => 0,
        [sign @ (b'+' | b'-'), _, _, b':', _, _] => {
            let (h, m) = (n(pos + 1, pos + 3)?, n(pos + 4, pos + 6)?);
            if h > 23 || m > 59 {
                return None;
            }
            (if *sign == b'+' { 1 } else { -1 }) * (h * 3600 + m * 60)
        }
        _ => return None,
    };
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let shifted_month = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * shifted_month + 2) / 5 + day - 1;
    let days = era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719468;
    Some((days * 86400 + hour * 3600 + minute * 60 + second - offset) * 1000 + ms)
}
