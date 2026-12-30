# Editors

`proserunner lsp` is a language server: it checks a file as you write it.
Your editor starts it and shows each issue where it is.

- **Fixes:** the editor's code actions replace a match with a suggestion.
- **Ignoring:** another action ignores the issue in its file, in the list
  `--ignore-issues` writes to (see [Ignores](config.md#ignores)).
- **Settings:** your config, rules and ignore lists apply as they do in a
  run, and are read again at each check. In an editor that watches files
  for language servers, a change to them shows at once; in others, and for
  a file outside the project that `extends` names, it shows when you next
  edit or save. A file that config or `.proserunnerignore` excludes shows
  nothing. An ignore file above both the project and the folder open in
  the editor doesn't apply.
- **Mistakes:** when a file can't be checked, such as after a typo in
  config, its first line says why.

Hints show as information, since most editors barely show a hint.

The language server doesn't support Windows yet: it can't match a file to
its project there, so the project's settings don't apply.

## Neovim

With Neovim 0.11 or later:

```lua
vim.lsp.config("proserunner", {
  cmd = { "proserunner", "lsp" },
  filetypes = { "markdown", "mdx", "org", "text", "html", "asciidoc", "typst" },
  root_markers = { ".proserunner", ".git" },
})
vim.lsp.enable("proserunner")
```

## Helix

In `languages.toml`, for each language to check. `language-servers`
replaces the language's list, so name the others you use too:

```toml
[language-server.proserunner]
command = "proserunner"
args = ["lsp"]

[[language]]
name = "markdown"
language-servers = ["marksman", "proserunner"]
```

## Emacs

With Eglot:

```elisp
(with-eval-after-load 'eglot
  (add-to-list 'eglot-server-programs
               '((markdown-mode org-mode text-mode) . ("proserunner" "lsp"))))
```

## Other editors

Any editor that can start a language server can use `proserunner lsp`,
over standard input and output. VS Code and Zed start one only from an
extension, and proserunner doesn't have one yet.

Without a language server, `-o plain` prints one issue per line, for
Vim's quickfix and Emacs compile mode, and `--stdin-filename` checks text
that isn't saved.

## Source code

To check comments as you write them, add the language to the list, such
as `"rust"` in Neovim's `filetypes`. An open file counts as one you name,
so it needs no `--comments` (see
[Source code](formats.md#source-code)).
