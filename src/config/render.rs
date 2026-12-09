//! Render: the merged config as TOML, and how a setting prints.

use std::fmt::{self, Display, Formatter, Write as _};

use crate::config::{Config, Paths, RuleDir, RuleSettings, Setting, Sourced};
use crate::ctx::Ctx;
use crate::rules::DEFAULT_SOURCE;
use crate::settings;

impl Display for Setting {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.pad(self.as_str())
    }
}

// ---------------------------------------------------------------------
// Showing the merged config.

impl Config {
    /// The effective config as TOML, each value commented with the file it
    /// came from.
    #[must_use]
    pub fn render(&self, ctx: &Ctx) -> String {
        let mut out = String::new();
        if self.files.is_empty() {
            out.push_str("# No config files; every value is a built-in default.\n");
        } else {
            let _ = writeln!(out, "# Merged from: {}", self.files.join(", "));
        }
        if !self.inherited.global || !self.inherited.project {
            out.push_str("# inherit = false: lower layers and their ignores are left out.\n");
        }
        out.push_str("schema = 1\n");

        let rules: Vec<String> = self
            .rules
            .value
            .iter()
            .map(|d| match d {
                RuleDir::Builtin => settings::quote(DEFAULT_SOURCE),
                RuleDir::Dir { path, prefix } => format!(
                    "{{ path = {}, prefix = {} }}",
                    settings::quote(&ctx.display(path)),
                    settings::quote(prefix)
                ),
            })
            .collect();
        line(
            &mut out,
            "rules",
            &format!("[{}]", rules.join(", ")),
            &self.rules.origin,
        );
        line(
            &mut out,
            "fail-on",
            &settings::quote(self.fail_on.value.as_str()),
            &self.fail_on.origin,
        );
        list(&mut out, "accept", &self.accept);
        list(&mut out, "mask", &self.mask);

        out.push_str("\n[check]\n");
        list(&mut out, "exclude", &self.exclude.written);
        line(
            &mut out,
            "quoted-text",
            &self.quoted_text.value.to_string(),
            &self.quoted_text.origin,
        );
        line(
            &mut out,
            "code-blocks",
            &self.code_blocks.value.to_string(),
            &self.code_blocks.origin,
        );
        let keys: Vec<String> = self
            .front_matter
            .value
            .iter()
            .map(|k| settings::quote(k))
            .collect();
        line(
            &mut out,
            "front-matter",
            &format!("[{}]", keys.join(", ")),
            &self.front_matter.origin,
        );
        line(
            &mut out,
            "output",
            &settings::quote(self.output.value.as_str()),
            &self.output.origin,
        );

        if !self.formats.is_empty() {
            out.push_str("\n[formats]\n");
        }
        for (i, row) in self.formats.iter().enumerate() {
            // A key can't come twice, so a row whose key comes again is a
            // comment. It never wins when it matches the same files, but
            // a key from another config's base still matches its own.
            let later = &self.formats[i + 1..];
            let (comment, note) = if later.iter().any(|l| l.paths.globs == row.paths.globs) {
                ("# ", ", replaced below")
            } else if later.iter().any(|l| same_patterns(&l.paths, &row.paths)) {
                ("# ", ", still applies; its key repeats below")
            } else {
                ("", "")
            };
            for p in &row.paths.written {
                let _ = writeln!(
                    out,
                    "{comment}{} = {}  # {}{note}",
                    settings::quote(&p.value),
                    settings::quote(row.format.name()),
                    p.origin
                );
            }
        }

        for (id, settings) in &self.rule {
            let _ = writeln!(out, "\n[rule.{}]", settings::quote(id));
            rule_settings(&mut out, "", settings);
        }
        for o in &self.overrides {
            let _ = writeln!(out, "\n[[overrides]]  # {}", o.origin);
            let written: Vec<String> = o
                .paths
                .written
                .iter()
                .map(|p| settings::quote(&p.value))
                .collect();
            let _ = writeln!(out, "paths = [{}]", written.join(", "));
            if !o.accept.is_empty() {
                let accept: Vec<String> = o.accept.iter().map(|a| settings::quote(a)).collect();
                let _ = writeln!(out, "accept = [{}]", accept.join(", "));
            }
            for (id, settings) in &o.rule {
                rule_settings(
                    &mut out,
                    &format!("rule.{}.", settings::quote(id)),
                    settings,
                );
            }
        }
        out
    }
}

fn line(out: &mut String, key: &str, value: &str, origin: &str) {
    let _ = writeln!(out, "{key} = {value}  # {origin}");
}

/// Whether `a` and `b` are written the same, wherever each was.
fn same_patterns(a: &Paths, b: &Paths) -> bool {
    let (a, b) = (&a.written, &b.written);
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.value == y.value)
}

fn list(out: &mut String, key: &str, items: &[Sourced<String>]) {
    if items.is_empty() {
        let _ = writeln!(out, "{key} = []");
        return;
    }
    let _ = writeln!(out, "{key} = [");
    for item in items {
        let _ = writeln!(
            out,
            "    {},  # {}",
            settings::quote(&item.value),
            item.origin
        );
    }
    out.push_str("]\n");
}

fn rule_settings(out: &mut String, prefix: &str, settings: &RuleSettings) {
    if let Some(level) = &settings.level {
        line(
            out,
            &format!("{prefix}level"),
            &settings::quote(level.value.as_str()),
            &level.origin,
        );
    }
    if !settings.accept.is_empty() {
        list(out, &format!("{prefix}accept"), &settings.accept);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Layer, LayerKind, merge, parse};

    fn ctx() -> Ctx {
        Ctx::new("/work/proj".into(), Some("/home/me".into()), None, false)
    }

    /// A layer as `load` reads it, in the project `/work/proj`, in a group
    /// of its own.
    fn layer(kind: LayerKind, base: &str, origin: &str, text: &str) -> Layer {
        Layer {
            kind,
            base: base.into(),
            within: Some("/work/proj".into()),
            origin: origin.into(),
            group: kind as usize,
            file: parse(text).unwrap(),
        }
    }

    #[test]
    fn render_shows_where_values_came_from() {
        let user = layer(
            LayerKind::User,
            "/u",
            "~/.config/proserunner/config.toml",
            "schema = 1\naccept = [\"Kubernetes\"]\n[rule.\"default/hedging\"]\nlevel = \"off\"\n[[overrides]]\npaths = [\"legal/\"]\nrule.\"default/jargon\".level = \"error\"",
        );
        let text = merge(&ctx(), vec![user]).unwrap().render(&ctx());
        assert!(
            text.contains("fail-on = \"warning\"  # built-in default"),
            "{text}"
        );
        assert!(
            text.contains("front-matter = [\"title\", \"subtitle\", \"description\", \"summary\", \"abstract\", \"excerpt\"]  # built-in default"),
            "{text}"
        );
        assert!(
            text.contains("    \"Kubernetes\",  # ~/.config/proserunner/config.toml"),
            "{text}"
        );
        assert!(
            text.contains("[rule.\"default/hedging\"]\nlevel = \"off\"  # ~/"),
            "{text}"
        );
        assert!(
            text.contains("rule.\"default/jargon\".level = \"error\""),
            "{text}"
        );
        // What it prints is a config file this version reads.
        parse(&text).unwrap();
    }

    #[test]
    fn render_shows_formats_and_replaced_rows() {
        let user = layer(
            LayerKind::User,
            "/u",
            "u.toml",
            "schema = 1\n[formats]\n\"*.mdx\" = \"org\"\n\"docs/*.txt\" = \"org\"",
        );
        let project = layer(
            LayerKind::Project,
            "/work/proj",
            "p.toml",
            "schema = 1\n[formats]\n\"*.mdx\" = \"markdown\"",
        );
        let text = merge(&ctx(), vec![user, project]).unwrap().render(&ctx());
        assert!(
            text.contains(
                "\n[formats]\n\
                 # \"*.mdx\" = \"org\"  # u.toml, replaced below\n\
                 \"docs/*.txt\" = \"org\"  # u.toml\n\
                 \"*.mdx\" = \"markdown\"  # p.toml\n"
            ),
            "{text}"
        );
        assert_eq!(parse(&text).unwrap().formats.len(), 2);

        // The same key from two bases matches different files, so both
        // apply, but only the last can be a key.
        let user = layer(
            LayerKind::User,
            "/u",
            "u.toml",
            "schema = 1\n[formats]\n\"docs/*.txt\" = \"org\"",
        );
        let project = layer(
            LayerKind::Project,
            "/work/proj",
            "p.toml",
            "schema = 1\n[formats]\n\"docs/*.txt\" = \"markdown\"",
        );
        let text = merge(&ctx(), vec![user, project]).unwrap().render(&ctx());
        assert!(
            text.contains(
                "# \"docs/*.txt\" = \"org\"  # u.toml, still applies; its key repeats below\n\
                 \"docs/*.txt\" = \"markdown\"  # p.toml\n"
            ),
            "{text}"
        );
        assert_eq!(parse(&text).unwrap().formats.len(), 1);
        let none = merge(&ctx(), vec![]).unwrap().render(&ctx());
        assert!(!none.contains("[formats]"), "{none}");
    }
}
