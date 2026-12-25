//! Writing a setting to a config file, and keeping the rest of its text.

use std::fs;
use std::io::ErrorKind;

use toml_edit::{DocumentMut, Item, Table, Value};

use crate::config::{self, FILE, Setting};
use crate::ctx::{Ctx, ListScope};
use crate::error::{Error, Result};
use crate::migrate;
use crate::settings;
use crate::store;

/// What a config file that [`write`] makes starts with.
const NEW_FILE: &str = "\
# proserunner config. 'proserunner config' shows the merged config, and
# 'proserunner guide config' every setting.
schema = 1
";

/// Sets `[rule."ID"] level` in `text`, a config file's contents, and
/// returns the file to write, or `None` when it already has the level.
/// `id` is a rule's id or a `source/*` pattern. A file that doesn't parse,
/// before or after, is an error and gets no text back.
///
/// The error is a message for [`Error::config`].
pub fn set_rule_level(text: &str, id: &str, level: Setting) -> Result<Option<String>, String> {
    let written = config::parse(text)?;
    if written.rule.get(id).and_then(|t| t.level) == Some(level) {
        return Ok(None);
    }
    let mut doc = text
        .parse::<DocumentMut>()
        .map_err(|e| e.to_string().trim_end().to_owned())?;
    // A new table goes at the very end. Comments there, such as the
    // examples `init` writes, would otherwise follow it, and a key
    // uncommented there would land in it.
    let trailing = doc.trailing().as_str().unwrap_or("").trim_end().to_owned();
    let not_a_table = |key: &str| format!("`{key}` isn't a table");
    let rules = doc
        .entry("rule")
        .or_insert_with(|| {
            // `[rule."…"]` headers, with no `[rule]` of its own.
            let mut t = Table::new();
            t.set_implicit(true);
            Item::Table(t)
        })
        .as_table_like_mut()
        .ok_or_else(|| not_a_table("rule"))?;
    let moved = rules.get(id).is_none() && !trailing.is_empty();
    let item = rules.entry(id).or_insert_with(|| {
        let mut table = Table::new();
        if moved {
            table.decor_mut().set_prefix(format!("{trailing}\n\n"));
        }
        Item::Table(table)
    });
    // An inline table is laid out afresh, or its new key comes out as
    // `["x"] , level = …`.
    let inline = item.is_inline_table();
    let table = item
        .as_table_like_mut()
        .ok_or_else(|| not_a_table(&format!("rule.{}", settings::quote(id))))?;
    match table.get_mut("level") {
        // In place, so the key's spacing and a comment after the value
        // stay.
        Some(Item::Value(old)) => {
            let decor = old.decor().clone();
            *old = Value::from(level.as_str());
            *old.decor_mut() = decor;
        }
        _ => {
            table.insert("level", toml_edit::value(level.as_str()));
        }
    }
    if inline {
        table.fmt();
    }
    if moved {
        doc.set_trailing("");
    }
    let edited = doc.to_string();
    config::parse(&edited)?;
    Ok(Some(edited))
}

/// Sets `[rule."ID"] level` in `scope`'s config file: the user config, or
/// a project's. A file that doesn't exist yet is made; one that does keeps
/// its comments and layout, and is never written if it doesn't parse,
/// before or after. Fails while the scope has 0.8 settings to convert.
/// Returns whether the file changed.
pub(crate) fn write(ctx: &Ctx, scope: &ListScope, id: &str, level: Setting) -> Result<bool> {
    let dir = scope.dir(ctx)?;
    let path = dir.join(FILE);
    let origin = ctx.display(&path);
    migrate::config::require_converted(ctx, scope)?;
    let _lock = store::lock(ctx, scope)?;
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => NEW_FILE.to_owned(),
        Err(e) => return Err(Error::io(&path, e)),
    };
    let edited = set_rule_level(&text, id, level).map_err(|m| Error::config(&origin, m))?;
    let Some(edited) = edited else {
        return Ok(false);
    };
    fs::create_dir_all(&dir).map_err(|e| Error::io(&dir, e))?;
    store::write(&path, &edited)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The `[rule."ID"]` level in a config's text, as a test reads it.
    fn level_of(text: &str, id: &str) -> Option<Setting> {
        config::parse(text)
            .unwrap()
            .rule
            .get(id)
            .and_then(|t| t.level)
    }

    #[test]
    fn new_file_gets_a_rule_table() {
        let edited = set_rule_level(NEW_FILE, "default/jargon", Setting::Off)
            .unwrap()
            .unwrap();
        assert!(edited.contains("[rule.\"default/jargon\"]"), "{edited}");
        assert_eq!(level_of(&edited, "default/jargon"), Some(Setting::Off));
        assert!(edited.starts_with(NEW_FILE), "{edited}");
    }

    #[test]
    fn existing_table_keeps_its_layout() {
        let text =
            "schema = 1\n# about jargon\n[rule.\"default/jargon\"]\nlevel = \"off\"  # quiet\n";
        let edited = set_rule_level(text, "default/jargon", Setting::Error)
            .unwrap()
            .unwrap();
        assert_eq!(level_of(&edited, "default/jargon"), Some(Setting::Error));
        assert!(edited.contains("# about jargon"), "{edited}");
        assert!(edited.contains("# quiet"), "{edited}");
    }

    #[test]
    fn inline_table_gets_a_level() {
        let text = "schema = 1\n[rule]\n\"default/jargon\" = { level = \"off\" }\n";
        let edited = set_rule_level(text, "default/jargon", Setting::Warning)
            .unwrap()
            .unwrap();
        assert_eq!(level_of(&edited, "default/jargon"), Some(Setting::Warning));
        assert!(edited.contains("level = \"warning\""), "{edited}");
    }

    #[test]
    fn a_file_at_the_level_is_left_alone() {
        let text = "schema = 1\n[rule.\"default/jargon\"]\nlevel = \"off\"\n";
        assert_eq!(
            set_rule_level(text, "default/jargon", Setting::Off).unwrap(),
            None
        );
    }

    #[test]
    fn a_config_that_doesnt_parse_is_an_error() {
        let e = set_rule_level(
            "schema = 1\n[rule.\"default/jargon\"]\nlevel = \"loud\"\n",
            "default/jargon",
            Setting::Off,
        )
        .unwrap_err();
        assert!(e.contains("loud"), "{e}");
    }
}
