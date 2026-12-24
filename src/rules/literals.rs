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

/// One of a rule's `words`, and where its matches go.
pub(crate) struct Literal {
    /// ASCII when `case` is [`Case::Insensitive`].
    pub text: String,
    pub case: Case,
    pub target: Target,
}

impl Literal {
    /// Where it ends in `text` when it starts at byte `start`, or `None`
    /// when it isn't there.
    fn end_at(&self, text: &str, start: usize) -> Option<usize> {
        let end = start + self.text.len();
        let there = text.as_bytes().get(start..end)?;
        let same = match self.case {
            Case::Sensitive => there == self.text.as_bytes(),
            Case::Insensitive => there.eq_ignore_ascii_case(self.text.as_bytes()),
        };
        same.then_some(end)
    }
}

/// Every rule's literals. Both parts look them up without regard to ASCII
/// case, and [`Literal::end_at`] decides, so one pass serves both cases.
#[derive(Default)]
pub(crate) struct Literals {
    by_word: WordStarts,
    anywhere: Option<Anywhere>,
}

impl Literals {
    pub(super) fn try_new(literals: Vec<Literal>) -> Result<Literals, String> {
        let (by_word, anywhere) = literals.into_iter().partition(|l| l.target.left);
        Ok(Literals {
            by_word: WordStarts::new(by_word),
            anywhere: Anywhere::try_new(anywhere)?,
        })
    }

    /// Calls `found` with the target, start and end of each place a
    /// literal is in `text`. It can still end inside a word: the caller
    /// checks edges.
    pub(crate) fn each(&self, text: &str, mut found: impl FnMut(&Target, usize, usize)) {
        self.by_word.each(text, &mut found);
        if let Some(anywhere) = &self.anywhere {
            anywhere.each(text, &mut found);
        }
    }

    /// Every literal's target.
    #[cfg(test)]
    pub(super) fn targets(&self) -> impl Iterator<Item = &Target> {
        let anywhere = self.anywhere.iter().flat_map(|a| &a.literals);
        self.by_word
            .literals
            .iter()
            .chain(anywhere)
            .map(|l| &l.target)
    }
}

/// Literals that start with a word character, by their first word.
#[derive(Default)]
struct WordStarts {
    literals: Vec<Literal>,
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
    /// The byte after its first word and the next, in lowercase, or `None`
    /// when it has no two such bytes. Phrases that start with a common
    /// word, such as "in", mostly differ here.
    tail: Option<[u8; 2]>,
    /// The next literal in its chain, or [`NONE`].
    next: u32,
}

/// The two bytes of `text` from `at`, in lowercase.
fn tail(text: &str, at: usize) -> Option<[u8; 2]> {
    let two = text.as_bytes().get(at..at + 2)?;
    Some([two[0].to_ascii_lowercase(), two[1].to_ascii_lowercase()])
}

impl WordStarts {
    fn new(literals: Vec<Literal>) -> WordStarts {
        // Mostly empty, so most words that start no literal stop here.
        let mut heads = vec![NONE; (literals.len() * 4).next_power_of_two()];
        let mask = heads.len() - 1;
        let links = literals
            .iter()
            .enumerate()
            .map(|(i, literal)| {
                let word = next_word(&literal.text, 0);
                let hash = word.as_ref().map_or(0, |w| w.hash);
                let head = &mut heads[hash as usize & mask];
                let next = *head;
                *head = i as u32;
                Link {
                    hash,
                    tail: word.and_then(|w| tail(&literal.text, w.end)),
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

    fn each(&self, text: &str, found: &mut impl FnMut(&Target, usize, usize)) {
        if self.literals.is_empty() {
            return;
        }
        let mask = self.heads.len() - 1;
        let mut at = 0;
        while let Some(word) = next_word(text, at) {
            at = word.end;
            let mut next = self.heads[word.hash as usize & mask];
            if next == NONE {
                continue;
            }
            let after = tail(text, word.end);
            while next != NONE {
                let i = next as usize;
                let link = &self.links[i];
                next = link.next;
                if link.hash != word.hash || (link.tail.is_some() && link.tail != after) {
                    continue;
                }
                let literal = &self.literals[i];
                if let Some(end) = literal.end_at(text, word.start) {
                    found(&literal.target, word.start, end);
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
    /// The same for words that differ only in ASCII case.
    hash: u32,
}

/// The first word of `text` at or after `at`, which must be outside one.
fn next_word(text: &str, mut at: usize) -> Option<Word> {
    while let (false, len) = prose::word_char_at(text, at)? {
        at += len;
    }
    let start = at;
    // FNV-1a: short words, and nobody to defend against.
    let mut hash = 0x811c_9dc5_u32;
    while let Some((true, len)) = prose::word_char_at(text, at) {
        for b in &text.as_bytes()[at..at + len] {
            hash = (hash ^ u32::from(b.to_ascii_lowercase())).wrapping_mul(0x0100_0193);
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
    literals: Vec<Literal>,
}

impl Anywhere {
    fn try_new(literals: Vec<Literal>) -> Result<Option<Anywhere>, String> {
        if literals.is_empty() {
            return Ok(None);
        }
        let automaton = AhoCorasick::builder()
            .match_kind(MatchKind::Standard)
            .kind(Some(AhoCorasickKind::ContiguousNFA))
            .ascii_case_insensitive(true)
            .build(literals.iter().map(|l| &l.text))
            .map_err(|e| e.to_string())?;
        Ok(Some(Anywhere {
            automaton,
            literals,
        }))
    }

    fn each(&self, text: &str, found: &mut impl FnMut(&Target, usize, usize)) {
        for m in self.automaton.find_overlapping_iter(text) {
            let literal = &self.literals[m.pattern().as_usize()];
            if let Some(end) = literal.end_at(text, m.start()) {
                found(&literal.target, m.start(), end);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::{EntryRef, RuleIndex};

    fn literals(words: &[&str], case: Case) -> Literals {
        let literal = |word: &&str| Literal {
            text: (*word).to_owned(),
            case,
            target: Target {
                rule: RuleIndex::new(0),
                entry: EntryRef::Entry(0),
                tag: 0,
                left: word.starts_with(prose::is_word_char),
                right: word.ends_with(prose::is_word_char),
                captures: false,
            },
        };
        Literals::try_new(words.iter().map(literal).collect()).unwrap()
    }

    /// Where `literals` are in `text`, in text order, less those that end
    /// inside a word, which the caller drops.
    fn places(literals: &Literals, text: &str) -> Vec<(usize, String)> {
        let mut out = Vec::new();
        literals.each(text, |target, start, end| {
            if !(target.right && text[end..].starts_with(prose::is_word_char)) {
                out.push((start, text[start..end].to_owned()));
            }
        });
        out.sort_unstable();
        out
    }

    /// Where each of `words` is in `text`, in text order.
    fn found(words: &[&str], case: Case, text: &str) -> Vec<(usize, String)> {
        places(&literals(words, case), text)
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
        assert_eq!(
            found(&[".net"], Case::Sensitive, "ASP.NET .net"),
            [(8, ".net".into())]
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
        let literals = literals(&LITERALS, Case::Insensitive);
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
