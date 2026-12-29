//! Render: the merged config as TOML, and how a setting prints.

use std::fmt::{self, Display, Formatter, Write as _};

use crate::config::{Config, Override, Paths, RuleDir, RuleSettings, Setting, Sourced};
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
        // Named in full, so a setting added to config doesn't compile until
        // it's shown.
        let Config {
            files,
            inherited,
            rules,
            fail_on,
            accept,
            mask,
            exclude,
            quoted_text,
            code_blocks,
            comments,
            front_matter,
            output,
            formats,
            rule,
            overrides,
        } = self;
        let mut out = String::new();
        if files.is_empty() {
            out.push_str("# No config files; every value is a built-in default.\n");
        } else {
            let _ = writeln!(out, "# Merged from: {}", files.join(", "));
        }
        if !inherited.global || !inherited.project {
            out.push_str("# inherit = false: lower layers and their ignores are left out.\n");
        }
        out.push_str("schema = 1\n");

        let dirs: Vec<String> = rules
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
            &format!("[{}]", dirs.join(", ")),
            &rules.origin,
        );
        line(
            &mut out,
            "fail-on",
            &settings::quote(fail_on.value.as_str()),
            &fail_on.origin,
        );
        list(&mut out, "accept", accept);
        list(&mut out, "mask", mask);

        out.push_str("\n[check]\n");
        list(&mut out, "exclude", exclude.written());
        line(
            &mut out,
            "quoted-text",
            &quoted_text.value.to_string(),
            &quoted_text.origin,
        );
        line(
            &mut out,
            "code-blocks",
            &code_blocks.value.to_string(),
            &code_blocks.origin,
        );
        line(
            &mut out,
            "comments",
            &comments.value.to_string(),
            &comments.origin,
        );
        let keys: Vec<String> = front_matter
            .value
            .iter()
            .map(|k| settings::quote(k))
            .collect();
        line(
            &mut out,
            "front-matter",
            &format!("[{}]", keys.join(", ")),
            &front_matter.origin,
        );
        line(
            &mut out,
            "output",
            &settings::quote(output.value.as_str()),
            &output.origin,
        );

        if !formats.is_empty() {
            out.push_str("\n[formats]\n");
        }
        for (i, row) in formats.iter().enumerate() {
            // A key can't come twice, so a row whose key comes again is a
            // comment. It never wins when it matches the same files, but
            // a key from another config's base still matches its own.
            let later = &formats[i + 1..];
            let (comment, note) = if later.iter().any(|l| l.paths.same_files(&row.paths)) {
                ("# ", ", replaced below")
            } else if later.iter().any(|l| same_patterns(&l.paths, &row.paths)) {
                ("# ", ", still applies; its key repeats below")
            } else {
                ("", "")
            };
            for p in row.paths.written() {
                let _ = writeln!(
                    out,
                    "{comment}{} = {}  # {}{note}",
                    settings::quote(&p.value),
                    settings::quote(row.format.name()),
                    p.origin
                );
            }
        }

        for (id, settings) in rule {
            let _ = writeln!(out, "\n[rule.{}]", settings::quote(id));
            rule_settings(&mut out, "", settings);
        }
        for o in overrides {
            let Override {
                origin,
                paths,
                accept,
                rule,
            } = o;
            let _ = writeln!(out, "\n[[overrides]]  # {origin}");
            let written: Vec<String> = paths
                .written()
                .iter()
                .map(|p| settings::quote(&p.value))
                .collect();
            let _ = writeln!(out, "paths = [{}]", written.join(", "));
            if !accept.is_empty() {
                let accept: Vec<String> = accept.iter().map(|a| settings::quote(a)).collect();
                let _ = writeln!(out, "accept = [{}]", accept.join(", "));
            }
            for (id, settings) in rule {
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
    let (a, b) = (a.written(), b.written());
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
    let RuleSettings { level, accept } = settings;
    if let Some(level) = level {
        line(
            out,
            &format!("{prefix}level"),
            &settings::quote(level.value.as_str()),
            &level.origin,
        );
    }
    if !accept.is_empty() {
        list(out, &format!("{prefix}accept"), accept);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{from_texts, parse};

    fn ctx() -> Ctx {
        Ctx::new("/work/proj".into(), Some("/home/me".into()), None, false)
    }

    #[test]
    fn render_shows_where_values_came_from() {
        let user = (
            "/u",
            "~/.config/proserunner/config.toml",
            "schema = 1\naccept = [\"Kubernetes\"]\n[rule.\"default/hedging\"]\nlevel = \"off\"\n[[overrides]]\npaths = [\"legal/\"]\nrule.\"default/jargon\".level = \"error\"",
        );
        let text = from_texts(&ctx(), &[user]).unwrap().render(&ctx());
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
        let user = (
            "/u",
            "u.toml",
            "schema = 1\n[formats]\n\"*.mdx\" = \"org\"\n\"docs/*.txt\" = \"org\"",
        );
        let project = (
            "/work/proj",
            "p.toml",
            "schema = 1\n[formats]\n\"*.mdx\" = \"markdown\"",
        );
        let text = from_texts(&ctx(), &[user, project]).unwrap().render(&ctx());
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
        let user = (
            "/u",
            "u.toml",
            "schema = 1\n[formats]\n\"docs/*.txt\" = \"org\"",
        );
        let project = (
            "/work/proj",
            "p.toml",
            "schema = 1\n[formats]\n\"docs/*.txt\" = \"markdown\"",
        );
        let text = from_texts(&ctx(), &[user, project]).unwrap().render(&ctx());
        assert!(
            text.contains(
                "# \"docs/*.txt\" = \"org\"  # u.toml, still applies; its key repeats below\n\
                 \"docs/*.txt\" = \"markdown\"  # p.toml\n"
            ),
            "{text}"
        );
        assert_eq!(parse(&text).unwrap().formats.len(), 1);
        let none = from_texts(&ctx(), &[]).unwrap().render(&ctx());
        assert!(!none.contains("[formats]"), "{none}");
    }

    /// Every key set to something other than its default comes back the
    /// same when what's shown is read again.
    #[test]
    fn what_render_shows_reads_back_the_same() {
        const ORIGIN: &str = "p.toml";
        let every_key = r#"schema = 1
rules = [{ path = "house", prefix = "house" }]
fail-on = "error"
accept = ["kubernetes"]
mask = ['x+']
[check]
exclude = ["drafts/", "docs/a.md"]
quoted-text = true
code-blocks = true
comments = true
front-matter = ["title"]
output = "json"
[formats]
"*.mdx" = "org"
[rule."default/jargon"]
level = "hint"
accept = ["synergy"]
[[overrides]]
paths = ["legal/"]
accept = ["herein"]
[overrides.rule."default/jargon"]
level = "off"
"#;
        let shown = |text: &str| {
            from_texts(&ctx(), &[("/work/proj", ORIGIN, text)])
                .unwrap()
                .render(&ctx())
        };
        let once = shown(every_key);
        assert!(!once.contains("built-in default"), "{once}");
        assert_eq!(shown(&once), once);
    }
}
