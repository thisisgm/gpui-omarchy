use super::{COMPARISONS, CaselessQuery, starts_with_caseless};

#[test]
fn lowercase_expansions_can_match_at_each_folded_character() {
    assert!(starts_with_caseless("\u{0130}ST", "i\u{0307}s"));
    assert!(CaselessQuery::new("\u{0307}s").contains_caseless("\u{0130}ST"));
    assert!(!starts_with_caseless("\u{0130}ST", "is"));
    assert!(!CaselessQuery::new("ist").contains_caseless("\u{0130}ST"));
}

fn assert_linear_comparisons(repeated: char, folded_query_char: char) {
    let measurements = [128, 256, 512].map(|n| {
        let text = format!("{}b", repeated.to_string().repeat(n));
        let query = format!("{}B", folded_query_char.to_string().repeat(n / 2));

        COMPARISONS.set(0);
        assert!(CaselessQuery::new(&query).contains_caseless(&text));
        let comparisons = COMPARISONS.get();
        let limit = 4 * (n + 1 + n / 2 + 1);
        (n, comparisons, limit)
    });
    eprintln!("(repetitions, comparisons, limit) = {measurements:?}");
    assert!(
        measurements.iter().all(|&(_, count, limit)| count <= limit),
        "expected at most four comparisons per folded input character"
    );
}

#[test]
fn ascii_comparison_count_is_linear() {
    assert_linear_comparisons('a', 'A');
}

#[test]
fn unicode_comparison_count_is_linear() {
    assert_linear_comparisons('\u{03c3}', '\u{03c2}');
}

#[test]
fn substring_matches_reference_folding() {
    fn fold(text: &str) -> String {
        text.chars()
            .flat_map(|c| match c {
                '\u{03c2}' => '\u{03c3}'.to_lowercase(),
                _ => c.to_lowercase(),
            })
            .collect()
    }

    let samples = [
        "".to_owned(),
        "xABABABACy".into(),
        "ababac".into(),
        "bAc".into(),
        "\0a\0B\0".into(),
        "\u{039f}\u{03a3}\u{0391}".into(),
        "\u{03bf}\u{03c2}".into(),
        "\u{03c3}".into(),
        "\u{0130}ST".into(),
        "\u{0307}s".into(),
        "ist".into(),
        "Stra\u{00df}e".into(),
        "STRA\u{1e9e}E".into(),
        "strasse".into(),
        "\u{212a}ey".into(),
        "key".into(),
        "Ab".repeat(32),
        "ab".repeat(33),
        "\u{0130}".repeat(32),
        format!("{}s", "\u{0130}".repeat(32)),
        format!("-{}S-", "i\u{0307}".repeat(33)),
    ];
    for query in &samples {
        let matcher = CaselessQuery::new(query);
        let folded_query = fold(query);
        for text in &samples {
            assert_eq!(
                matcher.contains_caseless(text),
                fold(text).contains(&folded_query),
                "text {text:?}, query {query:?}"
            );
        }
    }
}
