//! The file format: what a config file can say, as written.

#[cfg(test)]
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt::{self, Formatter};

#[cfg(test)]
use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::Deserialize;
use serde::de::value::MapAccessDeserializer;
use serde::de::{self, Deserializer, MapAccess, Visitor};

use super::SCHEMA;
use crate::error::Mistake;
use crate::format::Output;
use crate::rules::{DEFAULT_SOURCE, Level};
#[cfg(test)]
use crate::scan::Format;
use crate::settings;

/// A proserunner config file: the user's
/// (`~/.config/proserunner/config.toml`), a project's
/// (`.proserunner/config.toml`), or one given with `--config`. Each
/// layers over the one before; `proserunner config` shows the result.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[cfg_attr(test, schemars(title = "proserunner config"))]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
#[non_exhaustive]
pub struct ConfigFile {
    /// The format version: 1.
    #[cfg_attr(test, schemars(extend("const" = 1)))]
    pub schema: u32,
    /// `false` leaves out the configs below this one, and their ignore
    /// lists. The configs this one extends stay.
    pub inherit: Option<bool>,
    /// Configs this one builds on, such as a team's shared style. Each is
    /// a layer just below this one, in order, so this file's settings win
    /// over theirs, and their `rules` come before this file's own. Paths
    /// are relative to the project root in a project config, and to this
    /// file's directory in any other.
    #[serde(default)]
    pub extends: Vec<String>,
    /// Where rules come from: `"default"` for the built-in rules, or
    /// directories of rule files. Replaces the list below, except the
    /// lists of configs this one extends, which it adds to.
    pub rules: Option<Vec<SourceSpec>>,
    /// The least serious level that makes a run exit 1.
    pub fail_on: Option<Level>,
    /// Matches no rule reports, compared whole and in any case. Adds to
    /// the list below.
    #[serde(default)]
    pub accept: Vec<String>,
    /// Regular expressions for text no rule should see, such as template
    /// syntax. Adds to the list below.
    #[serde(default)]
    pub mask: Vec<String>,
    /// Defaults for `proserunner check`.
    #[serde(default)]
    pub check: CheckTable,
    /// The format of files a path pattern matches, such as
    /// `"*.qmd" = "markdown"`, for files whose extension says nothing or
    /// the wrong thing. Adds to the rows below; the last row that matches
    /// a file wins.
    #[serde(default, deserialize_with = "rows")]
    #[cfg_attr(test, schemars(schema_with = "formats_schema", extend("default" = {})))]
    pub formats: Vec<FormatPattern>,
    /// Settings for one rule, by id: `[rule."default/hedging"]`.
    #[serde(default)]
    pub rule: BTreeMap<String, RuleTable>,
    /// Settings for the files that match `paths`. They apply in order, so
    /// a later one wins.
    #[serde(default)]
    pub overrides: Vec<OverrideTable>,
}

/// Defaults for `check`'s options.
#[derive(Debug, Default, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
#[non_exhaustive]
pub struct CheckTable {
    /// Files to skip, as gitignore patterns. Adds to the list below.
    #[serde(default)]
    pub exclude: Vec<String>,
    /// Check quoted text too.
    pub quoted_text: Option<bool>,
    /// Check code blocks too.
    pub code_blocks: Option<bool>,
    /// Check the comments in source code found in a directory too. A file
    /// that's named, or that `formats` maps, is checked anyway.
    pub comments: Option<bool>,
    /// The front matter keys whose strings are checked, as dotted paths
    /// from the top level, such as `params.summary`. Replaces the list
    /// below; `[]` checks no front matter. By default: title, subtitle,
    /// description, summary, abstract and excerpt.
    pub front_matter: Option<Vec<String>>,
    /// How issues are printed when `--output` doesn't say.
    pub output: Option<Output>,
}

/// Settings for one rule.
#[derive(Debug, Default, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct RuleTable {
    /// Its level, or `off`.
    pub level: Option<Setting>,
    /// Its matches not to report, compared whole and in any case.
    #[serde(default)]
    pub accept: Vec<String>,
}

/// One `[[overrides]]` entry: settings for some files only.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct OverrideTable {
    /// Gitignore patterns for the files this applies to.
    pub paths: Vec<String>,
    /// Matches no rule reports in these files.
    #[serde(default)]
    pub accept: Vec<String>,
    /// Rule settings for these files.
    #[serde(default)]
    pub rule: BTreeMap<String, RuleTable>,
}

/// A rule's level, or `off`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, clap::ValueEnum)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
#[expect(missing_docs, reason = "variant docs would split the schema's enum")]
pub enum Setting {
    Off,
    Hint,
    Warning,
    Error,
}

impl Setting {
    /// The level it sets, or `None` for `off`.
    pub fn level(self) -> Option<Level> {
        match self {
            Setting::Off => None,
            Setting::Hint => Some(Level::Hint),
            Setting::Warning => Some(Level::Warning),
            Setting::Error => Some(Level::Error),
        }
    }

    /// As written in config.
    pub fn as_str(self) -> &'static str {
        match self {
            Setting::Off => "off",
            Setting::Hint => "hint",
            Setting::Warning => "warning",
            Setting::Error => "error",
        }
    }
}

/// One `rules` entry: `"default"`, a directory, or a table with `path`
/// and `prefix` to choose the id prefix (by default the directory name).
#[derive(Debug, Clone, PartialEq)]
#[expect(clippy::exhaustive_enums, reason = "closed: built-in rules or a path")]
pub enum SourceSpec {
    /// `"default"`: the built-in rules.
    Default,
    /// A directory of rule files.
    Dir {
        /// As written: relative to the layer's base, or `~/…`.
        path: String,
        /// The first part of its rules' ids, if given.
        prefix: Option<String>,
    },
}

/// A rule directory with an id prefix of its own.
#[derive(Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
struct SourceTable {
    /// The directory.
    path: String,
    /// The first part of its rules' ids. By default, the directory's name.
    prefix: Option<String>,
}

#[cfg(test)]
impl JsonSchema for SourceSpec {
    fn schema_name() -> Cow<'static, str> {
        "Source".into()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        schemars::json_schema!({
            "description": "`\"default\"` for the built-in rules, a directory of rule files, or `{ path, prefix }`. A project config's paths are relative to the project root; any other config's, to its directory.",
            "anyOf": [{ "type": "string" }, generator.subschema_for::<SourceTable>()]
        })
    }
}

// Hand-written for the same reason as `rules::Entry`: an untagged
// enum would hide which key was wrong.
impl<'de> Deserialize<'de> for SourceSpec {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct SourceVisitor;

        impl<'de> Visitor<'de> for SourceVisitor {
            type Value = SourceSpec;

            fn expecting(&self, f: &mut Formatter) -> fmt::Result {
                f.write_str("\"default\", a directory, or a table with `path`")
            }

            fn visit_str<E: de::Error>(self, s: &str) -> Result<SourceSpec, E> {
                Ok(if s == DEFAULT_SOURCE {
                    SourceSpec::Default
                } else {
                    SourceSpec::Dir {
                        path: s.to_owned(),
                        prefix: None,
                    }
                })
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<SourceSpec, A::Error> {
                let t = SourceTable::deserialize(MapAccessDeserializer::new(map))?;
                Ok(SourceSpec::Dir {
                    path: t.path,
                    prefix: t.prefix,
                })
            }
        }

        deserializer.deserialize_any(SourceVisitor)
    }
}

/// A `[formats]` row as written.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct FormatPattern {
    /// Which files: a path pattern, such as `"*.mdx"`.
    pub pattern: String,
    /// What they are: a format's name.
    pub format: String,
}

/// A table's keys and values in file order, which `[formats]` needs
/// because a later row wins.
fn rows<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<FormatPattern>, D::Error> {
    struct RowsVisitor;

    impl<'de> Visitor<'de> for RowsVisitor {
        type Value = Vec<FormatPattern>;

        fn expecting(&self, f: &mut Formatter) -> fmt::Result {
            f.write_str("a table of path patterns and format names")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut rows = Vec::new();
            while let Some((pattern, format)) = map.next_entry()? {
                rows.push(FormatPattern { pattern, format });
            }
            Ok(rows)
        }
    }

    deserializer.deserialize_map(RowsVisitor)
}

#[cfg(test)]
fn formats_schema(_: &mut SchemaGenerator) -> Schema {
    let names: Vec<&str> = Format::all().map(Format::name).collect();
    schemars::json_schema!({
        "type": "object",
        "additionalProperties": { "enum": names }
    })
}

/// Parses a config file's text and checks its format version. The error
/// is a message for [`Error::config`](crate::Error::config).
pub fn parse(text: &str) -> Result<ConfigFile, Mistake> {
    let file: ConfigFile = settings::parse(text)?;
    settings::check_schema(file.schema, SCHEMA)?;
    Ok(file)
}

/// An error unless every part of `key`'s dotted path has a name.
pub(super) fn front_matter_key(key: &str) -> Result<(), String> {
    if key.split('.').any(str::is_empty) {
        Err(format!(
            "invalid front-matter key `{key}`: name each key on its path, as in `params.summary`"
        ))
    } else {
        Ok(())
    }
}
