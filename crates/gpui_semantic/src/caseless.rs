fn lowercase(text: &str) -> impl Iterator<Item = char> + '_ {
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

const INLINE_CAPACITY: usize = 64;

enum Pattern {
    Inline {
        chars: [char; INLINE_CAPACITY],
        lps: [usize; INLINE_CAPACITY],
        len: usize,
    },
    Heap {
        chars: Vec<char>,
        lps: Vec<usize>,
    },
}

impl Pattern {
    fn new(mut folded: impl Iterator<Item = char>) -> Self {
        let mut chars = ['\0'; INLINE_CAPACITY];
        let mut len = 0;
        for (slot, character) in chars.iter_mut().zip(folded.by_ref()) {
            *slot = character;
            len += 1;
        }

        if let Some(extra) = folded.next() {
            let mut heap = Vec::with_capacity(INLINE_CAPACITY * 2);
            heap.extend(chars);
            heap.push(extra);
            heap.extend(folded);
            let mut lps = vec![0; heap.len()];
            build_prefix_table(&heap, &mut lps);
            Self::Heap { chars: heap, lps }
        } else {
            let mut lps = [0; INLINE_CAPACITY];
            build_prefix_table(&chars[..len], &mut lps[..len]);
            Self::Inline { chars, lps, len }
        }
    }

    fn as_slices(&self) -> (&[char], &[usize]) {
        match self {
            Self::Inline { chars, lps, len } => (&chars[..*len], &lps[..*len]),
            Self::Heap { chars, lps } => (chars, lps),
        }
    }
}

pub(crate) struct CaselessQuery {
    ascii: bool,
    pattern: Pattern,
}

impl CaselessQuery {
    pub(crate) fn new(query: &str) -> Self {
        let ascii = query.is_ascii();
        let pattern = if ascii {
            Pattern::new(ascii_lowercase(query))
        } else {
            Pattern::new(lowercase(query))
        };
        Self { ascii, pattern }
    }

    pub(crate) fn contains_caseless(&self, text: &str) -> bool {
        let (pattern, lps) = self.pattern.as_slices();
        if pattern.is_empty() {
            true
        } else if self.ascii && text.is_ascii() {
            pattern.len() <= text.len() && search(ascii_lowercase(text), pattern, lps)
        } else {
            search(lowercase(text), pattern, lps)
        }
    }
}

fn ascii_lowercase(text: &str) -> impl Iterator<Item = char> + '_ {
    text.bytes()
        .map(|byte| char::from(byte.to_ascii_lowercase()))
}

fn search(mut text: impl Iterator<Item = char>, pattern: &[char], lps: &[usize]) -> bool {
    let mut matched = 0;
    text.any(|character| {
        matched = advance(pattern, lps, matched, character);
        matched == pattern.len()
    })
}

fn build_prefix_table(pattern: &[char], lps: &mut [usize]) {
    // Each entry records the longest proper prefix that also ends here.
    let mut matched = 0;
    for index in 1..pattern.len() {
        matched = advance(pattern, &lps[..index], matched, pattern[index]);
        lps[index] = matched;
    }
}

fn advance(pattern: &[char], lps: &[usize], mut matched: usize, character: char) -> usize {
    loop {
        if equal(pattern[matched], character) {
            return matched + 1;
        }
        if matched == 0 {
            return 0;
        }
        // Keep the longest matching suffix and retry the same character.
        matched = lps[matched - 1];
    }
}

#[inline]
fn equal(left: char, right: char) -> bool {
    #[cfg(test)]
    COMPARISONS.set(COMPARISONS.get() + 1);
    left == right
}

#[cfg(test)]
thread_local! {
    static COMPARISONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
#[path = "tests/caseless.rs"]
mod tests;
