//! Config files: one schema for every layer, merged in a fixed order.
//!
//! Layers, lowest first: built-in defaults, the user config
//! (`~/.config/proserunner/config.toml`), the project config
//! (`.proserunner/config.toml`), then `--config FILE`. Each can name
//! configs it `extends`, which are layers just below it. Tables merge key
//! by key. A later layer's scalars and lists replace earlier ones, except
//! `accept`, `mask` and `exclude`, which append, and `rules` within one
//! layer and what it extends, which append too; `[formats]` rows and
//! `[[overrides]]` append and apply in order. `inherit = false` drops
//! every layer below the one that says it, unread, except the configs
//! that one extends.
//!
//! Paths are relative to the layer's base: the project root for a project
//! config, otherwise the directory that holds the file. `~/` is the home
//! directory. Path patterns follow gitignore: one with no slash matches at
//! any depth below the project root (or the working directory, outside a
//! project), never a directory above it, and one with a slash (or a
//! leading `/`) is anchored to the base.
//!
//! Every value remembers the file it came from, for `proserunner config`.

pub mod edit;
mod file;
mod load;
mod merged;
mod paths;
pub mod render;

pub use file::{
    CheckTable, ConfigFile, FormatPattern, OverrideTable, RuleTable, Setting, SourceSpec, parse,
};
#[cfg(test)]
pub(crate) use load::from_texts;
pub use load::load;
pub use merged::{
    Config, FormatRow, Inherited, Override, RuleDir, RuleSettings, Sourced, pattern_source,
};
pub use paths::Paths;

/// The only config format this version reads.
pub const SCHEMA: u32 = 1;

/// A config file's name, in the user config directory and in
/// `.proserunner/`.
pub const FILE: &str = "config.toml";

/// The origin of a value no layer set.
const BUILT_IN: &str = "built-in default";

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use super::*;
    use crate::ctx::{self, Ctx, ListScope, PROJECT_DIR};
    use crate::error::Error;
    use crate::rules::Level;
    use crate::scan::{self, Format, Language};
    use crate::settings;

    fn ctx() -> Ctx {
        Ctx::new("/work/proj".into(), Some("/home/me".into()), None, false)
    }

    #[test]
    fn unknown_keys_and_bad_values_are_errors() {
        let e = parse("schema = 1\nfail_on = \"error\"").unwrap_err();
        assert!(e.contains("unknown field `fail_on`"), "{e}");
        let e = parse("schema = 1\n[rule.\"default/x\"]\nlevel = \"loud\"").unwrap_err();
        assert!(e.contains("loud"), "{e}");
        let e = parse("schema = 1\nrules = [{ dir = \"x\" }]").unwrap_err();
        assert!(e.contains("unknown field `dir`"), "{e}");
        let e = parse("fail-on = \"error\"").unwrap_err();
        assert!(e.contains("missing field `schema`"), "{e}");
        let e = parse("schema = 2").unwrap_err();
        assert!(e.contains("schema 2"), "{e}");
    }

    #[test]
    fn errors_have_positions() {
        let e = parse("schema = 1\n\n[check]\nquoted-txt = true\n").unwrap_err();
        assert!(e.contains("line 4"), "{e}");
    }

    #[test]
    fn layers_merge_in_order() {
        let user = (
            "/home/me/.config/proserunner",
            "user.toml",
            r#"schema = 1
            fail-on = "error"
            accept = ["Kubernetes"]
            rules = ["default", "mine"]
            [check]
            quoted-text = true
            [rule."default/hedging"]
            level = "off"
            accept = ["I think"]
            "#,
        );
        let project = (
            "/work/proj",
            "project.toml",
            r#"schema = 1
            accept = ["Rust"]
            [rule."default/hedging"]
            accept = ["perhaps"]
            [rule."default/jargon"]
            level = "error"
            "#,
        );
        let c = from_texts(&ctx(), &[user, project]).unwrap();
        assert_eq!(c.files, ["user.toml", "project.toml"]);
        assert_eq!(c.fail_on.value, Level::Error);
        assert_eq!(c.fail_on.origin, "user.toml");
        let accept: Vec<_> = c.accept.iter().map(|a| a.value.as_str()).collect();
        assert_eq!(accept, ["Kubernetes", "Rust"]);
        assert_eq!(
            c.rules.value,
            [
                RuleDir::Builtin,
                RuleDir::Dir {
                    path: "/home/me/.config/proserunner/mine".into(),
                    prefix: "mine".into()
                }
            ]
        );
        assert!(c.quoted_text.value);
        let hedging = &c.rule["default/hedging"];
        assert_eq!(hedging.level.as_ref().unwrap().value, Setting::Off);
        assert_eq!(hedging.accept.len(), 2);
        assert_eq!(
            c.rule["default/jargon"].level.as_ref().unwrap().origin,
            "project.toml"
        );
    }

    #[test]
    fn later_lists_replace_rules() {
        let user = ("/u", "u", "schema = 1\nrules = [\"default\", \"mine\"]");
        let project = (
            "/work/proj",
            "p",
            "schema = 1\nrules = [{ path = \".proserunner/rules\", prefix = \"project\" }]",
        );
        let c = from_texts(&ctx(), &[user, project]).unwrap();
        assert_eq!(
            c.rules.value,
            [RuleDir::Dir {
                path: "/work/proj/.proserunner/rules".into(),
                prefix: "project".into()
            }]
        );
    }

    #[test]
    fn front_matter_keys_replace_lower_layers() {
        let defaults = from_texts(&ctx(), &[]).unwrap();
        assert_eq!(defaults.front_matter.value, scan::FRONT_MATTER);
        let user = (
            "/u",
            "u",
            "schema = 1\n[check]\nfront-matter = [\"title\", \"params.summary\"]",
        );
        let c = from_texts(&ctx(), &[user]).unwrap();
        assert_eq!(c.front_matter.value, ["title", "params.summary"]);
        let project = ("/work/proj", "p", "schema = 1\n[check]\nfront-matter = []");
        let user = ("/u", "u", "schema = 1\n[check]\nfront-matter = [\"title\"]");
        let c = from_texts(&ctx(), &[user, project]).unwrap();
        assert!(c.front_matter.value.is_empty());
        assert_eq!(c.front_matter.origin, "p");
    }

    /// `load`s the config of a project in a new directory, with `files`
    /// under it, each a path and its text.
    fn loaded(files: &[(&str, &str)], explicit: Option<&str>) -> Config {
        let dir = tempfile::tempdir().unwrap();
        for (name, text) in files {
            let path = dir.path().join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let root = dir.path().join("proj");
        let ctx = Ctx::new(root.clone(), None, Some(dir.path().join("config")), true);
        load(&ctx, Some(&root), explicit.map(Path::new)).unwrap()
    }

    fn accepted_by(c: &Config) -> Vec<&str> {
        c.accept.iter().map(|a| a.value.as_str()).collect()
    }

    const USER: (&str, &str) = (
        "config/proserunner/config.toml",
        "schema = 1\naccept = [\"x\"]\nfail-on = \"error\"",
    );
    const PROJECT: &str = "proj/.proserunner/config.toml";

    #[test]
    fn inherit_false_drops_lower_layers_and_their_ignores() {
        let c = loaded(&[USER, (PROJECT, "schema = 1\ninherit = false")], None);
        assert!(c.accept.is_empty());
        assert_eq!(c.fail_on.value, Level::Warning);
        assert_eq!(c.files.len(), 1);
        assert!(!c.inherited.global && c.inherited.project);

        // `--config` is above the project, so it leaves out both.
        let own = ("proj/own.toml", "schema = 1\ninherit = false");
        let project = (PROJECT, "schema = 1\naccept = [\"y\"]");
        let c = loaded(&[USER, project, own], Some("own.toml"));
        assert!(c.accept.is_empty());
        assert!(!c.inherited.global && !c.inherited.project);

        let c = loaded(&[USER, project], None);
        assert_eq!(accepted_by(&c), ["x", "y"]);
        assert_eq!(c.inherited, Inherited::ALL);
    }

    #[test]
    fn inherit_false_keeps_the_configs_it_extends() {
        let project = "schema = 1\ninherit = false\nextends = [\"team.toml\"]";
        let team = ("proj/team.toml", "schema = 1\naccept = [\"y\"]");
        let c = loaded(&[USER, (PROJECT, project), team], None);
        assert_eq!(accepted_by(&c), ["y"]);
        assert_eq!(c.files.len(), 2);
    }

    #[test]
    fn bad_prefixes_and_masks_name_the_file() {
        let bad = |text: &str| {
            from_texts(&ctx(), &[("/u", "u.toml", text)])
                .unwrap_err()
                .to_string()
        };
        assert!(
            bad("schema = 1\nrules = [{ path = \"x\", prefix = \"default\" }]")
                .contains("belongs to the built-in rules")
        );
        assert!(bad("schema = 1\nmask = [\"(\"]").starts_with("u.toml: invalid mask"));
        assert!(
            bad("schema = 1\n[rule.\"default/h*\"]\nlevel = \"off\"")
                .contains("`*` only stands for every rule from a source")
        );
        assert!(bad("schema = 1\naccept = [\" \"]").contains("can't be empty"));
        for key in ["", "params..summary", ".title", "title."] {
            let text = format!("schema = 1\n[check]\nfront-matter = [\"title\", \"{key}\"]");
            assert!(
                bad(text.as_str())
                    .starts_with(&format!("u.toml: invalid front-matter key `{key}`")),
                "{key:?}"
            );
        }
    }

    #[test]
    fn every_mistake_in_every_layer_is_reported() {
        let user = ("/u", "u.toml", "schema = 1\nmask = [\"(\"]");
        let project = (
            "/work/proj",
            "p.toml",
            "schema = 1\naccept = [\" \"]\n[formats]\n\"*.x\" = \"markdwn\"\n[[overrides]]\npaths = []",
        );
        let e = from_texts(&ctx(), &[user, project]).unwrap_err();
        let lines: Vec<String> = e.each().iter().map(Error::to_string).collect();
        assert_eq!(lines.len(), 4, "{lines:?}");
        assert!(lines[0].starts_with("u.toml: invalid mask"), "{lines:?}");
        assert_eq!(lines[1], "p.toml: `accept` entries can't be empty");
        assert!(lines[2].contains("did you mean `markdown`?"), "{lines:?}");
        assert_eq!(lines[3], "p.toml: an [[overrides]] entry needs `paths`");
        assert_eq!(e.to_string(), lines.join("\n"));
    }

    #[test]
    fn source_patterns_set_every_rule_from_a_source() {
        let c = from_texts(
            &ctx(),
            &[(
                "/work/proj",
                "p.toml",
                r#"schema = 1
                [rule."default/*"]
                level = "hint"
                accept = ["a"]
                [rule."default/jargon"]
                level = "error"
                accept = ["b"]
                [[overrides]]
                paths = ["legal/"]
                rule."default/*".level = "off"
                "#,
            )],
        )
        .unwrap();
        let jargon = c.rule_settings("default/jargon");
        assert_eq!(jargon.level.as_ref().unwrap().value, Setting::Error);
        assert_eq!(jargon.level.unwrap().origin, "p.toml");
        let accept: Vec<&str> = jargon.accept.iter().map(|a| a.value.as_str()).collect();
        assert_eq!(accept, ["a", "b"]);
        let hedging = c.rule_settings("default/hedging").level.unwrap();
        assert_eq!(hedging.value, Setting::Hint);
        assert_eq!(hedging.origin, "p.toml, by [rule.\"default/*\"]");
        assert!(c.rule_settings("project/x").level.is_none());
        let off = c.overrides[0]
            .rule_settings("default/jargon")
            .level
            .unwrap();
        assert_eq!(off.value, Setting::Off);
    }

    #[test]
    fn excludes_keep_their_own_base() {
        let user = ("/u", "u", "schema = 1\n[check]\nexclude = [\"notes/a.md\"]");
        let project = (
            "/work/proj",
            "p",
            "schema = 1\n[check]\nexclude = [\"docs/b.md\"]",
        );
        let c = from_texts(&ctx(), &[user, project]).unwrap();
        assert!(c.exclude.is_match(Path::new("/u/notes/a.md")));
        assert!(c.exclude.is_match(Path::new("/work/proj/docs/b.md")));
        assert!(!c.exclude.is_match(Path::new("/work/proj/notes/a.md")));
    }

    #[test]
    fn formats_rows_apply_in_order_over_extensions() {
        let user = (
            "/u",
            "u",
            "schema = 1\n[formats]\n\"*.mdx\" = \"org\"\n\"*.rmd\" = \"markdown\"",
        );
        // `*.md` sorts before `legacy/`, so a sorted table would let
        // `legacy/` win.
        let project = (
            "/work/proj",
            "p",
            "schema = 1\n[formats]\n\"*.mdx\" = \"markdown\"\n\"legacy/\" = \"text\"\n\"*.md\" = \"markdown\"",
        );
        let c = from_texts(&ctx(), &[user, project]).unwrap();
        let of = |p: &str| c.format_of(Path::new(p));
        assert_eq!(of("/work/proj/a.mdx"), Some(Format::Markdown));
        assert_eq!(of("/elsewhere/b.rmd"), Some(Format::Markdown));
        assert_eq!(of("/work/proj/legacy/a.org"), Some(Format::Text));
        assert_eq!(of("/work/proj/legacy/a.md"), Some(Format::Markdown));
        assert_eq!(of("/work/proj/a.txt"), Some(Format::Text));
        assert_eq!(of("/work/proj/a.org"), Some(Format::Org));
        assert_eq!(of("/work/proj/main.tex"), None);
        let rust = Some(Format::Code(Language::Rust));
        assert_eq!(of("/work/proj/main.rs"), rust);
        assert_eq!(of("/work/proj/legacy/main.rs"), Some(Format::Text));
        assert!(!c.maps(Path::new("/work/proj/main.rs")));
        assert!(c.maps(Path::new("/work/proj/legacy/main.rs")));
    }

    #[test]
    fn unknown_format_names_get_a_hint() {
        let bad = |name: &str| {
            let text = format!("schema = 1\n[formats]\n\"*.x\" = \"{name}\"");
            from_texts(&ctx(), &[("/u", "u.toml", text.as_str())])
                .unwrap_err()
                .to_string()
        };
        assert_eq!(
            bad("markdwn"),
            "u.toml: [formats] \"*.x\": no format is named `markdwn` (did you mean `markdown`?)"
        );
        assert!(bad("txt").ends_with("(did you mean `text`?)"));
        assert!(bad("md").ends_with("(did you mean `markdown`?)"));
        assert!(bad("ascidoc").ends_with("(did you mean `asciidoc`?)"));
        assert_eq!(
            bad("restructuredtext"),
            "u.toml: [formats] \"*.x\": no format is named `restructuredtext` (the formats are `markdown`, `mdx`, `org`, `text`, `html`, `asciidoc`, `typst`, `clojure`, `go`, `java`, `javascript`, `python`, `rust`, `tsx` and `typescript`)"
        );
        let e = parse("schema = 1\n[formats]\n\"*.x\" = 1").unwrap_err();
        assert!(e.contains("invalid type"), "{e}");
    }

    #[test]
    fn a_project_write_locks_in_the_project_when_the_user_config_cannot() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("proj");
        fs::create_dir_all(&root).unwrap();
        // A file where the user config directory would be: locking there
        // fails, so a project's write locks in its own directory.
        let xdg = dir.path().join("config");
        fs::create_dir_all(&xdg).unwrap();
        fs::write(xdg.join(ctx::APP), "").unwrap();
        let ctx = Ctx::new(root.clone(), None, Some(xdg), true);
        let project = ListScope::Project(root.clone());
        assert!(edit::write(&ctx, &project, "default/jargon", Setting::Off).unwrap());
        assert!(root.join(PROJECT_DIR).join(".lock").exists());
    }

    #[test]
    fn quoting() {
        assert_eq!(settings::quote(r"\b"), r"'\b'");
        assert_eq!(settings::quote("it's"), "\"it's\"");
        assert_eq!(settings::quote(r"it's \b"), r#""it's \\b""#);
    }
}
