//! Finds every rule's `words` in one pass over a text's words.
//!
//! A literal that starts with a word character only matches at the start
//! of a word, so its first word finds it: a hash table from first words
//! to literals needs one lookup per word of text, and builds far faster
//! than an automaton, which matters because every run builds it. The few
//! literals that start with something else, such as `.NET`, can match
//! anywhere, and go into an Aho-Corasick automaton.

use aho_corasick::{AhoCorasick, AhoCorasickKind, MatchKind};

use super::rule_file::Case;
use super::rule_set::Target;
use crate::prose;

/// Ends a chain in [`WordStarts`].
const NONE: u32 = u32::MAX;

/// The literals of one case mode, each with the target of its matches.
pub(crate) struct Literals {
    case: Case,
    by_word: WordStarts,
    anywhere: Option<Anywhere>,
}

impl Literals {
    /// `None` when there are no `words`. In [`Case::Insensitive`], they
    /// must be ASCII.
    pub(super) fn try_new(
        words: Vec<(String, Target)>,
        case: Case,
    ) -> Result<Option<Literals>, String> {
        if words.is_empty() {
            return Ok(None);
        }
        let (by_word, anywhere) = words.into_iter().partition(|(_, target)| target.left);
        Ok(Some(Literals {
            case,
            by_word: WordStarts::new(by_word, case),
            anywhere: Anywhere::try_new(anywhere, case)?,
        }))
    }

    /// Calls `found` with the target, start and end of each place a
    /// literal is in `text`. It can still end inside a word: the caller
    /// checks edges. `scratch` is reused between calls.
    pub(crate) fn each(
        &self,
        text: &str,
        scratch: &mut String,
        mut found: impl FnMut(&Target, usize, usize),
    ) {
        self.by_word.each(text, self.case, &mut found);
        let Some(anywhere) = &self.anywhere else {
            return;
        };
        let text = match self.case {
            Case::Sensitive => text,
            Case::Insensitive => {
                // Same length as `text`, so offsets carry over.
                scratch.clear();
                scratch.push_str(text);
                scratch.make_ascii_lowercase();
                scratch.as_str()
            }
        };
        for m in anywhere.automaton.find_overlapping_iter(text) {
            if let Some(target) = anywhere.targets.get(m.pattern().as_usize()) {
                found(target, m.start(), m.end());
            }
        }
    }

    /// Every literal's target.
    #[cfg(test)]
    pub(super) fn targets(&self) -> impl Iterator<Item = &Target> {
        let anywhere = self.anywhere.iter().flat_map(|a| &a.targets);
        self.by_word.literals.iter().map(|(_, t)| t).chain(anywhere)
    }
}

/// Literals that start with a word character, by their first word.
struct WordStarts {
    literals: Vec<(String, Target)>,
    /// Per literal.
    links: Vec<Link>,
    /// The first literal of each chain. A power of two long, so a hash's
    /// low bits choose the chain.
    heads: Vec<u32>,
}

/// What rules a literal out without reading it.
struct Link {
    /// Its first word's.
    hash: u32,
    /// The byte after its first word and the next, folded to the table's
    /// case, or `None` when it has no two such bytes. Phrases that start
    /// with a common word, such as "in", mostly differ here.
    tail: Option<[u8; 2]>,
    /// The next literal in its chain, or [`NONE`].
    next: u32,
}

/// The two bytes of `text` from `at`, folded to `case`.
fn tail(text: &str, at: usize, case: Case) -> Option<[u8; 2]> {
    let two = text.as_bytes().get(at..at + 2)?;
    Some([fold(two[0], case), fold(two[1], case)])
}

fn fold(byte: u8, case: Case) -> u8 {
    match case {
        Case::Sensitive => byte,
        Case::Insensitive => byte.to_ascii_lowercase(),
    }
}

impl WordStarts {
    fn new(literals: Vec<(String, Target)>, case: Case) -> WordStarts {
        // Mostly empty, so most words that start no literal stop here.
        let mut heads = vec![NONE; (literals.len() * 4).next_power_of_two()];
        let mask = heads.len() - 1;
        let links = literals
            .iter()
            .enumerate()
            .map(|(i, (literal, _))| {
                let word = next_word(literal, 0, case);
                let hash = word.as_ref().map_or(0, |w| w.hash);
                let head = &mut heads[hash as usize & mask];
                let next = *head;
                *head = i as u32;
                Link {
                    hash,
                    tail: word.and_then(|w| tail(literal, w.end, case)),
                    next,
                }
            })
            .collect();
        WordStarts {
            literals,
            links,
            heads,
        }
    }

    fn each(&self, text: &str, case: Case, found: &mut impl FnMut(&Target, usize, usize)) {
        if self.literals.is_empty() {
            return;
        }
        let mask = self.heads.len() - 1;
        let mut at = 0;
        while let Some(word) = next_word(text, at, case) {
            at = word.end;
            let mut next = self.heads[word.hash as usize & mask];
            if next == NONE {
                continue;
            }
            let after = tail(text, word.end, case);
            while next != NONE {
                let i = next as usize;
                let link = &self.links[i];
                next = link.next;
                if link.hash != word.hash || (link.tail.is_some() && link.tail != after) {
                    continue;
                }
                let (literal, target) = &self.literals[i];
                let end = word.start + literal.len();
                let same = text
                    .as_bytes()
                    .get(word.start..end)
                    .is_some_and(|there| match case {
                        Case::Sensitive => there == literal.as_bytes(),
                        Case::Insensitive => there.eq_ignore_ascii_case(literal.as_bytes()),
                    });
                if same {
                    found(target, word.start, end);
                }
            }
        }
    }
}

/// A run of word characters. Unlike [`prose::words`], a hyphen or an
/// apostrophe ends it.
struct Word {
    start: usize,
    end: usize,
    /// The same for words that differ only in ASCII case, when `case`
    /// ignores it.
    hash: u32,
}

/// The first word of `text` at or after `at`, which must be outside one.
fn next_word(text: &str, mut at: usize, case: Case) -> Option<Word> {
    loop {
        match prose::word_char_len(text, at)? {
            Ok(_) => break,
            Err(len) => at += len,
        }
    }
    let start = at;
    // FNV-1a: short words, and nobody to defend against.
    let mut hash = 0x811c_9dc5_u32;
    while let Some(Ok(len)) = prose::word_char_len(text, at) {
        for &b in &text.as_bytes()[at..at + len] {
            hash = (hash ^ u32::from(fold(b, case))).wrapping_mul(0x0100_0193);
        }
        at += len;
    }
    Some(Word {
        start,
        end: at,
        hash,
    })
}

/// Literals that can start inside a word.
struct Anywhere {
    automaton: AhoCorasick,
    /// Indexed by pattern.
    targets: Vec<Target>,
}

impl Anywhere {
    fn try_new(literals: Vec<(String, Target)>, case: Case) -> Result<Option<Anywhere>, String> {
        if literals.is_empty() {
            return Ok(None);
        }
        let (mut words, targets): (Vec<String>, Vec<Target>) = literals.into_iter().unzip();
        if case == Case::Insensitive {
            // Searched against lowercased text: building with
            // `ascii_case_insensitive` takes four times as long.
            for word in &mut words {
                word.make_ascii_lowercase();
            }
        }
        let automaton = AhoCorasick::builder()
            .match_kind(MatchKind::Standard)
            .kind(Some(AhoCorasickKind::ContiguousNFA))
            .build(&words)
            .map_err(|e| e.to_string())?;
        Ok(Some(Anywhere { automaton, targets }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::{EntryRef, RuleIndex};

    fn target(word: &str) -> Target {
        Target {
            rule: RuleIndex::new(0),
            entry: EntryRef::Entry(0),
            tag: 0,
            left: word.starts_with(prose::is_word_char),
            right: word.ends_with(prose::is_word_char),
            captures: false,
        }
    }

    /// Where `literals` are in `text`, in text order, less those that end
    /// inside a word, which the caller drops.
    fn places(literals: &Literals, text: &str) -> Vec<(usize, String)> {
        let mut out = Vec::new();
        literals.each(text, &mut String::new(), |target, start, end| {
            if !(target.right && text[end..].starts_with(prose::is_word_char)) {
                out.push((start, text[start..end].to_owned()));
            }
        });
        out.sort_unstable();
        out
    }

    /// Where each of `words` is in `text`, in text order.
    fn found(words: &[&str], case: Case, text: &str) -> Vec<(usize, String)> {
        let words = words.iter().map(|w| ((*w).to_owned(), target(w)));
        let literals = Literals::try_new(words.collect(), case).unwrap().unwrap();
        places(&literals, text)
    }

    #[test]
    fn literals_that_share_a_first_word_are_all_found() {
        assert_eq!(
            found(
                &["in", "in order", "in order to"],
                Case::Insensitive,
                "In Order to, in."
            ),
            [
                (0, "In".into()),
                (0, "In Order".into()),
                (0, "In Order to".into()),
                (13, "in".into())
            ]
        );
    }

    #[test]
    fn equal_literals_are_each_found() {
        assert_eq!(found(&["a", "A"], Case::Insensitive, "a").len(), 2);
        assert_eq!(found(&["a", "A"], Case::Sensitive, "a").len(), 1);
    }

    #[test]
    fn a_literal_starts_a_word_unless_it_starts_with_a_symbol() {
        assert!(found(&["cat"], Case::Insensitive, "concat cats").is_empty());
        assert_eq!(
            found(&[".net"], Case::Insensitive, "ASP.NET .net"),
            [(3, ".NET".into()), (8, ".net".into())]
        );
    }

    /// Every text of up to six characters from a few that matter, against
    /// a search that tries each literal at each character.
    #[test]
    fn finds_what_a_naive_search_does() {
        const LITERALS: [&str; 8] = ["a", "ab", "a b", "a b a", "b-a", "-a", "b ", "é"];
        const CHARS: [char; 5] = ['a', 'B', ' ', '-', 'é'];
        let naive = |text: &str| {
            let mut out = Vec::new();
            for (at, _) in text.char_indices() {
                for literal in LITERALS {
                    let end = at + literal.len();
                    let Some(there) = text.get(at..end) else {
                        continue;
                    };
                    let starts_inside = literal.starts_with(prose::is_word_char)
                        && text[..at].ends_with(prose::is_word_char);
                    let ends_inside = literal.ends_with(prose::is_word_char)
                        && text[end..].starts_with(prose::is_word_char);
                    if there.eq_ignore_ascii_case(literal) && !starts_inside && !ends_inside {
                        out.push((at, there.to_owned()));
                    }
                }
            }
            out.sort_unstable();
            out
        };
        let literals = LITERALS.iter().map(|w| ((*w).to_owned(), target(w)));
        let literals = Literals::try_new(literals.collect(), Case::Insensitive)
            .unwrap()
            .unwrap();
        let mut texts = vec![String::new()];
        for _ in 0..6 {
            texts = texts
                .iter()
                .flat_map(|t| CHARS.iter().map(move |c| format!("{t}{c}")))
                .collect();
            for text in &texts {
                assert_eq!(places(&literals, text), naive(text), "{text:?}");
            }
        }
    }

    #[test]
    fn words_past_ascii_are_whole() {
        assert_eq!(
            found(&["Ünder", "é"], Case::Sensitive, "Ünder éa é"),
            [(0, "Ünder".into()), (11, "é".into())]
        );
        assert!(found(&["caf"], Case::Insensitive, "café").is_empty());
    }
}
