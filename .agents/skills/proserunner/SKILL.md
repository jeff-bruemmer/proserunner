---
name: proserunner
description: Check prose with the proserunner CLI and handle its issues. Use when linting Markdown, MDX, Org, HTML, AsciiDoc, Typst or text, or when a user mentions proserunner, prose linting, clichés, or house style.
---

# Proserunner

Proserunner is a prose linter. It reads prose, not code, from the
supported formats, and the comments in source code. It numbers each
issue and exits with a status.

## First move

Run the check on the files the user named:

```console
$ proserunner PATH...
```

Use `-o plain` when you need one issue per line:

```text
docs/a.md:12:8: [1] "utilize" -> Jargon: use "use". (default/jargon)
```

Use `-o json` when a script must read the result. Use `-o sarif`,
`-o github` or `-o checkstyle` for CI.

Exit status:

| Status | Meaning |
| --- | --- |
| 0 | No issues at `--fail-on` or above |
| 1 | Issues at `--fail-on` or above |
| 2 | Tool, flag, file or config error |

An exit status of 2 is not a prose issue. Read stderr and fix the cause.
Issues on stdout are still good, but files that stderr names were not
checked. `-o json` lists them under `unchecked`.

## Work loop

1. Check the smallest set of files that can show the problem.
2. Fix the source text. If a phrase must stay, use inline control or a
   config setting only when the user wants that.
3. Run the same command again. Stop when the target issues are gone and
   no new issue appeared.

Use `proserunner explain RULE` to see what a rule matches and how to
change it. Use `proserunner rules` to list rule ids and levels.

## Ignore and config rules

- Ignoring changes state. Do it only when the user asks.
- `--ignore-issues 1,3` uses the numbers from the last run of those
  paths. Run the check first.
- `--ignore-all` ignores every issue from the current run.
- `proserunner ignore add WORD` ignores a word everywhere, not in one
  file.
- Project config is `.proserunner/config.toml`. `proserunner init`
  creates it.
- `proserunner config` shows the merged config and the file that set
  each value.
- Use `--no-ignores` to see what ignores hide. Use `--show-suppressed`
  to see why an issue is hidden.

## Useful options

- `--rule RULE`: report only one rule, a name, or `source/*`.
- `--fail-on error`: let warnings pass. Use it only when the user asks.
- `--stdin-filename PATH`: check unsaved text as `PATH`.
- `--exclude PATTERN`: skip paths for this run.
- `--comments`: check the comments in source code in a directory. A
  source file you name is checked without it.
- `--quoted-text` and `--code-blocks`: check text that proserunner hides
  by default.
- `proserunner guide` prints the full docs. `proserunner guide rules`
  explains rule files.
