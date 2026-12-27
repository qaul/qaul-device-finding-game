//! Avatars as they are shown in the qaul app: the picture of the profile, or
//! the initials on a colour derived from the user id.

use unicode_segmentation::UnicodeSegmentation;

/// Flutter's `Colors.primaries` and `Colors.accents` in shade 700
const COLORS: [&str; 34] = [
    "#d32f2f", "#c2185b", "#7b1fa2", "#512da8", "#303f9f", "#1976d2", "#0288d1", "#0097a7",
    "#00796b", "#388e3c", "#689f38", "#afb42b", "#fbc02d", "#ffa000", "#f57c00", "#e64a19",
    "#5d4037", "#455a64", "#d50000", "#c51162", "#aa00ff", "#6200ea", "#304ffe", "#2962ff",
    "#0091ea", "#00b8d4", "#00bfa5", "#00c853", "#64dd17", "#aeea00", "#ffd600", "#ffab00",
    "#ff6d00", "#dd2c00",
];

/// The colour of a user, `colorGenerationStrategy` in the qaul app
pub fn color(id: &str) -> &'static str {
    COLORS[dart_hash_code(id) as usize % COLORS.len()]
}

/// `String.hashCode` of the Dart VM
fn dart_hash_code(text: &str) -> u32 {
    let mut hash = 0u32;
    for unit in text.encode_utf16() {
        hash = hash.wrapping_add(unit.into());
        hash = hash.wrapping_add(hash << 10);
        hash ^= hash >> 6;
    }
    hash = hash.wrapping_add(hash << 3);
    hash ^= hash >> 11;
    hash = hash.wrapping_add(hash << 15);
    (hash & ((1 << 30) - 1)).max(1)
}

/// The first emoji, or the first letters of the first two words
pub fn initials(name: &str) -> String {
    if let Some(emoji) = name.graphemes(true).find(|g| is_emoji(g)) {
        return emoji.to_string();
    }
    name.split_whitespace()
        .take(2)
        .filter_map(|word| word.graphemes(true).next())
        .collect::<String>()
        .to_uppercase()
}

fn is_emoji(grapheme: &str) -> bool {
    grapheme
        .chars()
        .any(|c| matches!(c, '\u{1f000}'..='\u{1faff}' | '\u{2600}'..='\u{27bf}' | '\u{fe0f}'))
}

/// The media type of an avatar picture. `None` for everything which isn't a
/// plain bitmap, as avatars are untrusted.
pub fn media_type(bytes: &[u8]) -> Option<&'static str> {
    match bytes {
        [0x89, b'P', b'N', b'G', ..] => Some("image/png"),
        [0xff, 0xd8, 0xff, ..] => Some("image/jpeg"),
        [b'G', b'I', b'F', b'8', ..] => Some("image/gif"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some("image/webp"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test cases of the qaul app, `qaul_ui/packages/utils/test/utils_test.dart`
    #[test]
    fn colors_match_the_qaul_app() {
        for (id, expected) in [
            (
                "12D3KooWKpbco5QyiKZ62CWaYrsznDBd6EpheAm25V9L4XJUwQoD",
                "#5d4037",
            ),
            (
                "12D3KooWDnc9w3G99BoabkEWjgMFvHkJF7LKR9jq7SJ2E1jhcg8Q",
                "#d50000",
            ),
            (
                "12D3KooWBqHe7MfH7kExsAGZ85heGbcLo1poUVEGdGPQinTCAkit",
                "#1976d2",
            ),
            (
                "12D3KooWEbzJbVGua4EQNKQVUYoA46vcXnfePfm3ZL7C8pGGqDNX",
                "#0091ea",
            ),
            (
                "12D3KooWReEW9zqjFj7v3QYVUBDNZtmKQ6FhYskJz2eN5M69TS4d",
                "#aeea00",
            ),
            (
                "12D3KooWEz45yVfCRmzVSnEgqrCy56MxCmtXkagNaqQ5FurL7EMQ",
                "#fbc02d",
            ),
            (
                "12D3KooWD4R3RWm3FaZzp9L66ywEcpFAmEPNLK6HphdwsBhgxZv8",
                "#dd2c00",
            ),
        ] {
            assert_eq!(color(id), expected, "{id}");
        }
    }

    #[test]
    fn initials_match_the_qaul_app() {
        for (name, expected) in [
            ("Name", "N"),
            ("na me ye be", "NM"),
            ("  NAME NAME MENA ANEM", "NN"),
            ("l🤣h😌o", "🤣"),
            ("🫠 user", "🫠"),
            ("👨‍👩‍👧‍👦", "👨‍👩‍👧‍👦"),
        ] {
            assert_eq!(initials(name), expected, "{name}");
        }
    }

    #[test]
    fn only_bitmaps_are_accepted() {
        assert_eq!(media_type(&[0xff, 0xd8, 0xff, 0xe0]), Some("image/jpeg"));
        assert_eq!(media_type(b"<svg onload='alert(1)'>"), None);
        assert_eq!(media_type(b""), None);
    }
}
