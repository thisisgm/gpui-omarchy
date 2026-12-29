fn lowercase(text: &str) -> impl Iterator<Item = char> + Clone + '_ {
    text.chars().flat_map(|character| {
        // Use the same lowercase form for both Greek sigma variants.
        match character {
            '\u{03c2}' => '\u{03c3}',
            character => character,
        }
        .to_lowercase()
    })
}

fn matches_prefix(
    mut text: impl Iterator<Item = char>,
    mut prefix: impl Iterator<Item = char>,
) -> bool {
    prefix.all(|character| text.next() == Some(character))
}

pub(crate) fn starts_with_caseless(text: &str, prefix: &str) -> bool {
    matches_prefix(lowercase(text), lowercase(prefix))
}

pub(crate) fn contains_caseless(text: &str, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    let mut text = lowercase(text).peekable();
    let query = lowercase(query);
    while text.peek().is_some() {
        if matches_prefix(text.clone(), query.clone()) {
            return true;
        }
        text.next();
    }
    false
}

#[cfg(test)]
#[test]
fn lowercase_expansions_can_match_at_each_folded_character() {
    assert!(starts_with_caseless("\u{0130}ST", "i\u{0307}s"));
    assert!(contains_caseless("\u{0130}ST", "\u{0307}s"));
    assert!(!starts_with_caseless("\u{0130}ST", "is"));
    assert!(!contains_caseless("\u{0130}ST", "ist"));
}
