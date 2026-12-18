/// Names for the six reactions the Teams hover bar shows, so a shell user need not type emoji.
const NAMES: [(&str, &str); 6] = [
    ("like", "\u{1F44D}"),
    ("heart", "\u{2764}\u{FE0F}"),
    ("laugh", "\u{1F606}"),
    ("surprised", "\u{1F62E}"),
    ("sad", "\u{1F622}"),
    ("angry", "\u{1F621}"),
];

pub fn resolve(input: &str) -> String {
    let name = input.trim().trim_matches(':').to_lowercase();
    NAMES
        .iter()
        .find(|(known, _)| *known == name)
        .map(|(_, emoji)| (*emoji).to_owned())
        .unwrap_or_else(|| input.trim().to_owned())
}

pub fn names() -> String {
    NAMES
        .iter()
        .map(|(name, emoji)| format!("{name} {emoji}"))
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_colon_names_become_emoji() {
        assert_eq!(resolve("like"), "\u{1F44D}");
        assert_eq!(resolve(":Heart:"), "\u{2764}\u{FE0F}");
    }

    #[test]
    fn an_emoji_passes_through() {
        assert_eq!(resolve("\u{1F389}"), "\u{1F389}");
    }
}
