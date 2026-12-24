//! Hangman secrets by category (Spec §93.13), written for this project.

use std::sync::LazyLock;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HangmanSecret {
    pub category: &'static str,
    /// Lowercase; spaces and punctuation are shown from the start.
    pub text: &'static str,
}

static SECRETS: LazyLock<Vec<HangmanSecret>> = LazyLock::new(|| {
    include_str!("../data/hangman/secrets.tsv")
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .map(|(category, text)| HangmanSecret { category, text })
        .collect()
});

#[must_use]
pub fn hangman_secrets() -> &'static [HangmanSecret] {
    &SECRETS
}

#[cfg(test)]
mod tests {
    use super::hangman_secrets;

    #[test]
    fn secrets_are_unique_and_can_be_guessed_letter_by_letter() {
        let mut seen = std::collections::HashSet::new();
        for secret in hangman_secrets() {
            assert!(seen.insert(secret.text), "{}", secret.text);
            assert!((3..=60).contains(&secret.text.len()), "{}", secret.text);
            assert!(
                secret
                    .text
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || matches!(c, ' ' | '\'')),
                "{}",
                secret.text
            );
        }
        assert!(seen.len() >= 400);
    }
}
