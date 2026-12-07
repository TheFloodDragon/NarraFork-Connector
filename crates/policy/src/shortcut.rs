// Shared by the persisted policy and the native WebView2 key router.
// An empty string is an explicit unbind; a missing override means inherit.
pub(super) fn valid(s: &str) -> bool {
    if s.is_empty() {
        return true;
    }
    let Some((prefix, key)) = s.rsplit_once('+') else {
        return false;
    };
    let allowed_key = key == "Tab" || matches!(key.as_bytes(), [b'A'..=b'Z' | b'0'..=b'9']);
    allowed_key
        && match prefix {
            // Leave editing, the site's Ctrl+K and OS/browser commands alone.
            "Ctrl" => !matches!(
                key,
                "A" | "B"
                    | "C"
                    | "I"
                    | "K"
                    | "L"
                    | "N"
                    | "O"
                    | "P"
                    | "R"
                    | "T"
                    | "U"
                    | "V"
                    | "X"
                    | "Y"
                    | "Z"
            ),
            "Ctrl+Shift" => !matches!(key, "C" | "I" | "J" | "N" | "T" | "V" | "W" | "Z"),
            // Alt+Shift+N/L/S are existing manager shortcuts; Alt+Tab belongs to Windows.
            "Alt+Shift" => !matches!(key, "Tab" | "L" | "N" | "S"),
            _ => false,
        }
}

#[cfg(test)]
mod tests {
    use super::valid;

    #[test]
    fn only_canonical_non_reserved_chords_or_an_explicit_unbind() {
        for accepted in [
            "",
            "Ctrl+S",
            "Ctrl+F",
            "Ctrl+Tab",
            "Ctrl+Shift+Tab",
            "Ctrl+W",
            "Ctrl+J",
            "Ctrl+Shift+8",
            "Alt+Shift+Q",
        ] {
            assert!(valid(accepted), "{accepted:?}");
        }
        for rejected in [
            " ",
            "A",
            "Ctrl+A",
            "Ctrl+K",
            "Ctrl+Shift+C",
            "Alt+Tab",
            "Alt+Shift+Tab",
            "Alt+Shift+L",
            "Ctrl+Alt+Q",
            "Ctrl+F4",
            "Ctrl+Space",
            "ctrl+s",
            "Ctrl+KeyS",
            "Shift+Ctrl+F",
            "Ctrl+F\n",
            "Ctrl+Å",
            "Ctrl+0+S",
        ] {
            assert!(!valid(rejected), "{rejected:?}");
        }
    }
}
