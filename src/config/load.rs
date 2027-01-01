//! Reads the config layers that apply, and merges them, lowest first.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use regex::Regex;

use super::file::{
    self, CheckTable, ConfigFile, FormatPattern, OverrideTable, RuleTable, SourceSpec,
};
use super::merged::{self, Config, FormatRow, Inherited, Override, RuleDir, RuleSettings, Sourced};
use super::{FILE, Paths};
use crate::ctx::{Ctx, PROJECT_DIR};
use crate::english;
use crate::error::{Error, Result};
use crate::prose;
use crate::rules::DEFAULT_SOURCE;
use crate::scan::Format;
use crate::settings::{self, Problems};
use crate::typo;

/// One config file, read.
#[derive(Debug)]
struct Layer {
    /// Whether another config names it in `extends`.
    extended: bool,
    /// Relative paths in the file resolve against this.
    base: PathBuf,
    /// How its path is shown.
    origin: String,
    /// Which config named on its own (the user's, the project's or
    /// `--config`) this one is, or extends, counting from 0. `rules` add
    /// up within a group, and a later group's replace an earlier one's.
    group: usize,
    /// What it says.
    file: ConfigFile,
}

/// Reads and merges every layer that applies: the user config, the
/// project config when `project` is a project root, and `explicit`
/// (`--config`), which must exist. Each layer's path patterns without a
/// `/` match below `project`, or the working directory when it's `None`.
pub fn load(ctx: &Ctx, project: Option<&Path>, explicit: Option<&Path>) -> Result<Config> {
    // Highest first, so a layer with `inherit = false` keeps the ones below
    // it from being read: a broken or newer user config can't stop a
    // project that left it out.
    let mut read = Reading {
        ctx,
        layers: Vec::new(),
        chain: Vec::new(),
    };
    let mut inherited = Inherited::ALL;
    if let Some(given) = explicit {
        let path = ctx.absolute(given);
        if !path.is_file() {
            return Err(Error::NotFound(given.to_path_buf()));
        }
        let base = path.parent().unwrap_or(Path::new("/")).to_path_buf();
        let inherits = read.named(&path, &base)?;
        inherited = Inherited {
            global: inherits,
            project: inherits,
        };
    }
    if let Some(root) = project.filter(|_| inherited.project) {
        let path = root.join(PROJECT_DIR).join(FILE);
        if path.is_file() {
            inherited.global = read.named(&path, root)?;
        }
    }
    if let Some(dir) = ctx.config_dir.as_deref().filter(|_| inherited.global) {
        let path = dir.join(FILE);
        if path.is_file() {
            read.named(&path, dir)?;
        }
    }
    let mut config = merge(ctx, project.unwrap_or(&ctx.cwd), read.lowest_first())?;
    config.inherited = inherited;
    Ok(config)
}

/// The layers `load` has read, highest first, each with its file's
/// canonical path.
struct Reading<'a> {
    ctx: &'a Ctx,
    layers: Vec<(Layer, PathBuf)>,
    /// The configs whose `extends` are being read, to catch a cycle.
    chain: Vec<PathBuf>,
}

impl Reading<'_> {
    /// Reads a config named on its own, and what it extends; returns
    /// whether the layers below it apply (no `inherit = false`).
    fn named(&mut self, path: &Path, base: &Path) -> Result<bool> {
        let first = self.layers.len();
        self.layer(/*extended=*/ false, path, base)?;
        Ok(self.layers[first].0.file.inherit != Some(false))
    }

    /// Reads the config at `path`, then the configs it extends, the last
    /// first, so each lands below the one before it.
    fn layer(&mut self, extended: bool, path: &Path, base: &Path) -> Result<()> {
        let ctx = self.ctx;
        let origin = ctx.display(path);
        let text = fs::read_to_string(path).map_err(|e| Error::io(path, e))?;
        let file = file::parse(&text).map_err(|m| Error::config(&origin, m))?;
        if extended && file.inherit.is_some() {
            return Err(Error::config(
                &origin,
                "`inherit` can't be in a config another extends: it decides which layers apply, so it goes in the config that names this one",
            ));
        }
        let extends: Vec<PathBuf> = file.extends.iter().map(|p| ctx.resolve(base, p)).collect();
        // An extended config is in the group of the config named on its
        // own that it's below.
        let group = if extended {
            self.layers.last().map_or(0, |(l, _)| l.group)
        } else {
            self.layers.iter().filter(|(l, _)| !l.extended).count()
        };
        let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        self.layers.push((
            Layer {
                extended,
                base: base.to_path_buf(),
                origin: origin.clone(),
                group,
                file,
            },
            canonical.clone(),
        ));
        self.chain.push(canonical);
        for target in extends.iter().rev() {
            if !target.is_file() {
                return Err(Error::config(
                    &origin,
                    format!("extends {}, which doesn't exist", ctx.display(target)),
                ));
            }
            let canonical = fs::canonicalize(target).unwrap_or_else(|_| target.clone());
            if self.chain.contains(&canonical) {
                return Err(Error::config(
                    &origin,
                    format!(
                        "extends {}, which extends this one, so neither can be below the other",
                        ctx.display(target)
                    ),
                ));
            }
            let dir = target.parent().unwrap_or(Path::new("/")).to_path_buf();
            self.layer(/*extended=*/ true, target, &dir)?;
        }
        self.chain.pop();
        Ok(())
    }

    /// The layers, lowest first. A config extended more than once in a
    /// group stays only at its lowest place there, below everything that
    /// extends it. Groups don't share one: when the user config and a
    /// project both extend it, it's in each, so each keeps its `rules`.
    fn lowest_first(self) -> Vec<Layer> {
        let mut seen: Vec<(usize, PathBuf)> = Vec::new();
        let mut out = Vec::new();
        for (layer, canonical) in self.layers.into_iter().rev() {
            if layer.extended {
                let place = (layer.group, canonical);
                if seen.contains(&place) {
                    continue;
                }
                seen.push(place);
            }
            out.push(layer);
        }
        out
    }
}

/// Merges layers, lowest first, over the built-in defaults. Path patterns
/// that match at any depth do so below `within`. The error names every
/// mistake in every layer.
fn merge(ctx: &Ctx, within: &Path, layers: Vec<Layer>) -> Result<Config> {
    let mut config = Config::default();
    let mut errors = Vec::new();
    // The group of the layer that last set `rules`.
    let mut rules_group = None;
    for layer in layers {
        let origin = layer.origin.clone();
        for problem in apply(ctx, within, &mut config, &mut rules_group, layer) {
            errors.push(Error::config(&origin, problem));
        }
    }
    Error::all(errors)?;
    Ok(config)
}

/// Config from `texts`, each a base directory, how its file is shown and
/// what it says, lowest first, as `load` reads them in a project at the
/// working directory.
#[cfg(test)]
pub(crate) fn from_texts(ctx: &Ctx, texts: &[(&str, &str, &str)]) -> Result<Config> {
    let layers = texts
        .iter()
        .enumerate()
        .map(|(group, &(base, origin, text))| {
            Ok(Layer {
                extended: false,
                base: base.into(),
                origin: origin.into(),
                group,
                file: file::parse(text).map_err(|m| Error::config(origin, m))?,
            })
        })
        .collect::<Result<_>>()?;
    merge(ctx, &ctx.cwd, layers)
}

/// Applies `layer` over `config`, leaving out each value with a mistake,
/// and returns the mistakes. `rules_group` is the group of the layer that
/// last set `rules`: within a group, `rules` add up. A config that two
/// groups extend is applied in each; the second time, what it adds to a
/// list that only collects is there already, and isn't added again.
fn apply(
    ctx: &Ctx,
    within: &Path,
    config: &mut Config,
    rules_group: &mut Option<usize>,
    layer: Layer,
) -> Vec<String> {
    // Named in full, here and in the tables below, so a key added to the
    // file's types doesn't compile until it's merged.
    let Layer {
        extended: _,
        base,
        origin,
        group,
        file,
    } = layer;
    let ConfigFile {
        schema: _,
        // `load` decides which layers there are.
        inherit: _,
        extends: _,
        rules,
        fail_on,
        accept,
        mask,
        check,
        formats,
        rule,
        overrides,
    } = file;
    let CheckTable {
        exclude,
        quoted_text,
        code_blocks,
        comments,
        front_matter,
        output,
    } = check;
    let origin = origin.as_str();
    let mut problems = Problems::default();
    if !config.files.iter().any(|file| file == origin) {
        config.files.push(origin.to_owned());
    }

    if let Some(specs) = rules {
        let dirs: Result<Vec<RuleDir>, String> =
            specs.iter().map(|s| rule_dir(ctx, &base, s)).collect();
        if let Some(dirs) = problems.keep(dirs) {
            config.rules = if *rules_group == Some(group) {
                let mut added = config.rules.value.clone();
                added.extend(dirs.into_iter().filter(|d| !config.rules.value.contains(d)));
                Sourced::new(added, &format!("{}, {origin}", config.rules.origin))
            } else {
                Sourced::new(dirs, origin)
            };
            *rules_group = Some(group);
        }
    }
    if let Some(level) = fail_on {
        config.fail_on = Sourced::new(level, origin);
    }
    if let Some(accept) = problems.keep(accepted(&accept)) {
        for a in accept {
            add_new(&mut config.accept, a, origin);
        }
    }
    for m in mask {
        let valid = Regex::new(&m).map_err(|e| format!("invalid mask `{m}`: {e}"));
        if problems.keep(valid).is_some() {
            add_new(&mut config.mask, m, origin);
        }
    }
    let exclude: Vec<Sourced<String>> = exclude
        .into_iter()
        .filter(|p| !has(config.exclude.written(), p, origin))
        .map(|p| Sourced::new(p, origin))
        .collect();
    if let Some(exclude) = problems.keep(Paths::try_new(ctx, &base, within, exclude)) {
        problems.keep(config.exclude.extend(exclude));
    }
    if let Some(v) = quoted_text {
        config.quoted_text = Sourced::new(v, origin);
    }
    if let Some(v) = code_blocks {
        config.code_blocks = Sourced::new(v, origin);
    }
    if let Some(v) = comments {
        config.comments = Sourced::new(v, origin);
    }
    if let Some(keys) = front_matter {
        let mistakes: Vec<String> = keys
            .iter()
            .filter_map(|k| file::front_matter_key(k).err())
            .collect();
        if mistakes.is_empty() {
            let keys = keys.into_iter().map(Cow::Owned).collect();
            config.front_matter = Sourced::new(keys, origin);
        }
        for m in mistakes {
            problems.add(m);
        }
    }
    if let Some(v) = output {
        config.output = Sourced::new(v, origin);
    }
    // Rows and overrides apply in order, the last that matches winning, so
    // a config applied again adds them again, above what's between.
    for FormatPattern {
        pattern,
        format: name,
    } in formats
    {
        let format = Format::named(&name).ok_or_else(|| unknown_format(&pattern, &name));
        let written = vec![Sourced::new(pattern, origin)];
        let paths = Paths::try_new(ctx, &base, within, written);
        if let (Some(format), Some(paths)) = (problems.keep(format), problems.keep(paths)) {
            config.formats.push(FormatRow { paths, format });
        }
    }
    merge_rules(&mut config.rule, rule, origin, &mut problems);

    for o in overrides {
        let OverrideTable {
            paths,
            accept,
            rule: tables,
        } = o;
        if paths.is_empty() {
            problems.add("an [[overrides]] entry needs `paths`".into());
            continue;
        }
        let written: Vec<Sourced<String>> =
            paths.into_iter().map(|p| Sourced::new(p, origin)).collect();
        let mut rule = BTreeMap::new();
        merge_rules(&mut rule, tables, origin, &mut problems);
        let paths = problems.keep(Paths::try_new(ctx, &base, within, written));
        let accept = problems.keep(accepted(&accept));
        if let (Some(paths), Some(accept)) = (paths, accept) {
            config.overrides.push(Override {
                origin: origin.to_owned(),
                paths,
                accept: accept.collect(),
                rule,
            });
        }
    }
    problems.into_vec()
}

/// Merges `[rule."…"]` tables into `into`, adding their mistakes to
/// `problems`. Ids are checked against the rules once they're loaded (see
/// `Policy::try_new`); only a pattern's form is checked here.
fn merge_rules(
    into: &mut BTreeMap<String, RuleSettings>,
    tables: BTreeMap<String, RuleTable>,
    origin: &str,
    problems: &mut Problems,
) {
    for (id, table) in tables {
        if id.contains('*') && merged::pattern_source(&id).is_none() {
            problems.add(format!(
                "[rule.\"{id}\"]: `*` only stands for every rule from a source, as in `default/*`"
            ));
            continue;
        }
        let RuleTable { level, accept } = table;
        let Some(accept) = problems.keep(accepted(&accept)) else {
            continue;
        };
        let settings = into.entry(id).or_default();
        if let Some(level) = level {
            settings.level = Some(Sourced::new(level, origin));
        }
        for a in accept {
            add_new(&mut settings.accept, a, origin);
        }
    }
}

/// Whether `list` has `value` from `origin`.
fn has(list: &[Sourced<String>], value: &str, origin: &str) -> bool {
    list.iter().any(|s| s.value == value && s.origin == origin)
}

/// Adds `value` from `origin` to `list`, unless that file added it
/// already.
fn add_new(list: &mut Vec<Sourced<String>>, value: String, origin: &str) {
    if !has(list, &value, origin) {
        list.push(Sourced::new(value, origin));
    }
}

/// Why a `[formats]` row can't use `name`, with the format it most likely
/// means: the one with that extension, or the closest name. Otherwise,
/// every name.
fn unknown_format(pattern: &str, name: &str) -> String {
    let names: Vec<&str> = Format::all().map(Format::name).collect();
    let by_extension = Format::of(Path::new(&format!("x.{name}"))).map(Format::name);
    let hint = match by_extension.or_else(|| typo::closest(name, names.iter().copied())) {
        Some(c) => format!("did you mean `{c}`?"),
        None => {
            let quoted: Vec<String> = names.iter().map(|n| format!("`{n}`")).collect();
            format!("the formats are {}", english::and_list(&quoted))
        }
    };
    format!(
        "[formats] {}: no format is named `{name}` ({hint})",
        settings::quote(pattern)
    )
}

/// `accept` entries, normalized like matches. Empty ones are an error.
fn accepted(list: &[String]) -> Result<impl Iterator<Item = String>, String> {
    let normalized: Vec<String> = list.iter().map(|a| prose::normalize(a)).collect();
    if normalized.iter().any(String::is_empty) {
        return Err("`accept` entries can't be empty".into());
    }
    Ok(normalized.into_iter())
}

fn rule_dir(ctx: &Ctx, base: &Path, spec: &SourceSpec) -> Result<RuleDir, String> {
    let (path, prefix) = match spec {
        SourceSpec::Default => return Ok(RuleDir::Builtin),
        SourceSpec::Dir { path, prefix } => (path, prefix),
    };
    let resolved = ctx.resolve(base, path);
    let prefix = match prefix {
        Some(p) => p.clone(),
        None => resolved
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
    };
    if prefix.is_empty() || prefix.contains('/') {
        return Err(format!(
            "`{path}`: a rule prefix can't be empty or contain `/`; set one with {{ path = \"{path}\", prefix = \"…\" }}"
        ));
    }
    if prefix == DEFAULT_SOURCE {
        return Err(format!(
            "`{path}`: the prefix `{DEFAULT_SOURCE}` belongs to the built-in rules; set another with {{ path = \"{path}\", prefix = \"…\" }}"
        ));
    }
    Ok(RuleDir::Dir {
        path: resolved,
        prefix,
    })
}
