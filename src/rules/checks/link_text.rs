//! `link-text = ["here", "click here"]`: links whose text doesn't say where
//! they go. A word is fine in a sentence, so only a link's whole text
//! counts.

use super::{Check, Description, Found, Spec};
use crate::prose;
use crate::rules::expand;
use crate::rules::rule_file::Case;
use crate::scan::{self, Block};
use crate::settings;

pub(super) const SPEC: Spec = Spec {
    key: "link-text",
    vars: &[],
    message: "Say where the link goes, not “{match}”.",
    suggest: &[],
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LinkText {
    /// As written.
    written: Vec<String>,
    /// Each expansion, folded as `case` says.
    texts: Vec<String>,
    case: Case,
}

pub(super) fn compile(written: &[String], case: Case) -> Result<Option<Check>, String> {
    if written.is_empty() {
        return Ok(None);
    }
    let mut texts = Vec::new();
    for text in written {
        for expanded in expand::expand(text)? {
            let folded = fold(&expanded, case);
            if folded.is_empty() {
                return Err(format!("`{text}`: a link's text can't be only punctuation"));
            }
            texts.push(folded);
        }
    }
    Ok(Some(Check::LinkText(LinkText {
        written: written.to_vec(),
        texts,
        case,
    })))
}

/// What's compared: the text without punctuation around it, so "here" is
/// "Here." too. Code or an image stays, since it can say where a link goes.
fn fold(text: &str, case: Case) -> String {
    let text = prose::normalize(text);
    case.fold(text.trim_matches(|c: char| !c.is_alphanumeric() && !scan::is_hidden(c)))
}

impl LinkText {
    pub(super) fn block(&self, block: &Block, out: &mut Vec<Found>) {
        for range in &block.links {
            let shown = fold(&block.text[range.clone()], self.case);
            if self.texts.contains(&shown) {
                out.push(Found {
                    range: range.clone(),
                    args: Vec::new(),
                });
            }
        }
    }

    pub(super) fn describe(&self) -> Description {
        let list: Vec<String> = self.written.iter().map(|t| settings::quote(t)).collect();
        Description {
            written: format!("{} = [{}]", SPEC.key, list.join(", ")),
            finds: "a link whose whole text is one of these".into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::{Format, Options, scan};

    fn found(texts: &[&str], case: Case, src: &str) -> Vec<String> {
        let texts: Vec<String> = texts.iter().map(|&t| t.to_owned()).collect();
        let Some(Check::LinkText(check)) = compile(&texts, case).unwrap() else {
            panic!("no check");
        };
        let mut shown = Vec::new();
        for block in scan(Format::Markdown, src, Options::default()).blocks {
            let mut out = Vec::new();
            check.block(&block, &mut out);
            shown.extend(out.into_iter().map(|f| block.text[f.range].to_owned()));
        }
        shown
    }

    #[test]
    fn only_a_links_whole_text() {
        let src = "Here: [Here](a), [right here](b), [click\n*here*.](c) and [`x`](d) here.\n";
        assert_eq!(
            found(&["{,click }here"], Case::Insensitive, src),
            ["Here", "click here."]
        );
        assert_eq!(
            found(&["{,click }here"], Case::Sensitive, src),
            ["click here."]
        );
    }

    #[test]
    fn a_link_that_shows_code_or_an_image_names_its_target() {
        let src = "[this `Config`](a), [`serde` link](b), [![logo](c) here](d) and [this](e).\n";
        assert_eq!(
            found(&["this", "link", "here"], Case::Insensitive, src),
            ["this"]
        );
    }

    #[test]
    fn a_list_of_nothing() {
        assert_eq!(compile(&[], Case::Insensitive), Ok(None));
        assert!(compile(&["…".into()], Case::Insensitive).is_err());
    }
}
