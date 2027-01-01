# Changelog

Every change to what the built-in rules find is listed under "Behaviour
changes", and appears in the golden snapshots in `tests/snapshots/`.

## 1.0.0 (unreleased)

A rewrite in Rust. See [Upgrading from 0.8](docs/upgrading.md).

### Behaviour changes

- Each format is read with an established parser. Code, HTML, link
  targets, URLs, email addresses and Org drawers aren't checked, and of
  front matter, only keys such as `title` and `description` are.
- Phrases match across line breaks and inline markup.
- `words` are literal, and only `patterns` are regular expressions. 0.8's
  checks convert to the same matches.
- Repeated words are found in any case ("The the"), and case folding
  covers every letter.
- A straight `"` quotes only at word edges, so `5" wide` hides nothing.
- A word doesn't match inside a dotted name such as `github.com`.
- An issue ignored by number is ignored in its file for its rule, on any
  line.
- A directory check includes `.mdx`, `.html`, `.htm`, `.xhtml`, `.adoc`,
  `.asciidoc` and `.typ` files.
- Built-in rules have levels: `repetition`, `annotations` and `non-words`
  are errors, and `overused-adverbs`, `hedging`, `weasel-words` and
  `skunked-terms` are hints, which don't make a run exit 1.
- No two built-in rules match the same words, so "due to the fact that"
  is only `compression`'s, and so on for 20 phrases.
- Messages say what to do ("Redundant: “program” says it."), every
  `redundancies` entry suggests a fix, and `compression` suggests one
  word for each time phrase.
- `regex` is now `heading-periods`, and 0.8 settings that name it
  convert.
- `phrasal-adjectives` matches "health care coverage" (it had a typo).
- `non-words` leaves the real words "squelch" and "pettifogger" alone,
  suggests "craned" for "crained", and finds more forms of "conversate",
  "optimalize" and "unequivocable".
- `not-the-negative` leaves "does not have to" alone, and drops phrases
  whose suggestion changed the meaning, such as "did not consider".
- An apostrophe doesn't end a single-quoted quotation, so all of
  `'it's fine'` is hidden.
- A sentence can end with a hidden quotation, so `"Stop." Then he left.`
  isn't counted as one long sentence.
- A pattern with lookaround doesn't warn that it gave up in a very long
  block that it can't match, or in one outside its rule's scope.
- An image's alt text is a paragraph of its own in every format. In
  Markdown it was part of the sentence around it, so `the ![the logo](a.png)`
  was a repeated word, and other formats didn't check it.
- `link-text` is a new built-in rule, for links that only say "here",
  "this page", "learn more" and the like.
- A file of source code that's named is checked: its comments are prose,
  except instructions to tools, such as `//go:generate`. It was an error.

- A file that can't be checked, such as one with a misspelled directive,
  no longer hides the other files' issues. The run still exits 2, and
  `json`, `sarif`, `github`, `checkstyle` and `verbose` output list it.
- MDX that's read as Markdown, because it isn't valid, gets a warning, in
  an editor too.
- Org and AsciiDoc files that nest more than 256 levels deep aren't
  checked, and MDX files that do are read as Markdown. They could crash
  the run. Nor are AsciiDoc files that nest blocks more than 32 levels
  deep, whose parser leaves out the rest.

### Added

- Rules in TOML: `words`, `patterns`, `terms`, suggestions, messages,
  scopes, `heading-levels`, exceptions and examples, tested with
  `rules test`.
- Checks: `repeat`, `consistent`, `limit`, `capitalization`, `acronyms`,
  `metric` and `link-text`.
- `lsp`, a language server: issues as you write, fixes, and an action to
  ignore one.
- Comments in Clojure, Go, Java, JavaScript, Python, Rust and TypeScript,
  in directories with `--comments` or `check.comments`.
- Config in layers, with `extends`, `[rule."…"]` and `source/*`,
  `[[overrides]]`, `accept`, `mask`, `inherit` and `[formats]`, and
  `proserunner config` to show where each value came from.
- MDX, HTML, AsciiDoc and Typst, and prose in YAML and TOML front
  matter.
- Inline control in every format.
- `explain`, `rules set`, `rules export`, `guide`, `schema`, `--rule`,
  `--show-suppressed`, `--fail-on`, `--force-exclude`,
  `--stdin-format` and `--stdin-filename`.
- `sarif`, `github` and `checkstyle` output, and a pre-commit hook.
- Levels and rule ids in the output, color, and a summary that counts
  files and names the rules that found the most.
- JSON Schemas for config, rule and ignore files.
- A library API: `scan`, `lint`, `policy` and `report` do no I/O, and
  `scan::ViewBuilder` and `Checker::check_scanned` check formats that
  proserunner doesn't read.
- `proserunner migrate` converts 0.8 settings, and `migrate rules`
  converts check files. Until then, each command says the 0.8 settings
  are there and runs without them, and none writes settings beside
  them.

### Removed

- TeX: `.tex` files aren't checked, since no TeX parser gives the exact
  positions an issue needs.
- Downloaded checks: the rules are built in.
- The results cache, `--no-cache`, `--cache-dir` and `-o edn`.
