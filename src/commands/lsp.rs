//! `lsp`: a language server on standard input and output. An editor starts
//! it, sends each document as it changes, and shows the issues it gets
//! back, with fixes for those that have suggestions and an action that
//! ignores one.
//!
//! The server keeps the open documents' text, and the actions for the issues
//! it last showed in each, and nothing else. Each round of checks loads
//! config, rules and ignore lists as a run does, which takes a few
//! milliseconds, so what it shows is what `proserunner check` would. It
//! asks the editor to say when a settings file changes, and then checks
//! again. While changes keep coming, it reads them before it checks, so
//! typing fast doesn't queue up checks.
//!
//! [`check`] and the functions below it don't know about the connection.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::error;
use std::iter;
use std::mem;
use std::path::{Path, PathBuf};
use std::slice;
use std::time::Duration;

use lsp_server::{Connection, ErrorCode, Message, Notification, Request, RequestId, Response};
use lsp_types::notification::{self as note, Notification as _};
use lsp_types::request::{self, Request as _};
use lsp_types::{
    CodeAction, CodeActionKind, CodeActionOptions, CodeActionOrCommand, CodeActionParams,
    CodeActionProviderCapability, Command, Diagnostic, DiagnosticSeverity,
    DidChangeWatchedFilesRegistrationOptions, ExecuteCommandOptions, ExecuteCommandParams,
    FileSystemWatcher, GlobPattern, InitializeParams, LogMessageParams, MessageType,
    NumberOrString, OneOf, Position, PublishDiagnosticsParams, Range, Registration,
    RegistrationParams, RelativePattern, SaveOptions, ServerCapabilities, ShowMessageParams,
    TextDocumentItem, TextDocumentSyncCapability, TextDocumentSyncKind, TextDocumentSyncOptions,
    TextDocumentSyncSaveOptions, TextEdit, Uri, WorkspaceEdit, WorkspaceFolder,
    WorkspaceFoldersServerCapabilities, WorkspaceServerCapabilities,
};
use proserunner::check::{Checked, RunSettings};
use proserunner::ctx::{self, Ctx};
use proserunner::fsutil;
use proserunner::ignores::{self, Entry};
use proserunner::report::{self, Reported};
use proserunner::rules::Level;
use proserunner::scan::Format;
use proserunner::source::Source;
use proserunner::walk;
use proserunner::workspace::{ScopeChoice, Settings, UseIgnores, Warning, Workspace, Writer};
use proserunner::{Error, Result};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::check::{gave_up, read_as};
use super::{EXIT_OK, setup};

/// What a diagnostic says found it.
const SOURCE: &str = "proserunner";

/// The command that ignores an issue in its file.
const IGNORE: &str = "proserunner.ignore";

/// The most characters of a match that an action's title shows. A match can
/// be a whole paragraph, and a menu has room for a few words.
const MAX_EXCERPT: usize = 40;

/// How long no message comes before a check. The connection holds one
/// message at a time, so the next can be on its way when none waits.
const SETTLE: Duration = Duration::from_millis(10);

/// Serves the editor on standard input and output until it says to exit.
pub(crate) fn lsp(ctx: &Ctx, config_file: Option<&Path>) -> Result<u8> {
    setup::hint_at_08_settings(ctx, ctx.project().as_deref());
    let (connection, threads) = Connection::stdio();
    serve(ctx, config_file, &connection)?;
    // Its writer thread ends when the connection's gone.
    drop(connection);
    threads.join().map_err(|e| Error::io("<stdio>", e))?;
    Ok(EXIT_OK)
}

/// What went wrong with the connection, as an error.
fn broken(e: impl error::Error) -> Error {
    Error::Usage(format!("lsp: {e}"))
}

fn serve(ctx: &Ctx, config_file: Option<&Path>, connection: &Connection) -> Result<()> {
    let capabilities = serde_json::to_value(capabilities()).map_err(broken)?;
    let params = connection.initialize(capabilities).map_err(broken)?;
    let params: InitializeParams = read(params).unwrap_or_default();
    let folders = folders(&params);
    let watching = params
        .capabilities
        .workspace
        .and_then(|w| w.did_change_watched_files)
        .unwrap_or_default();
    let mut server = Server {
        ctx,
        config_file,
        connection,
        folders,
        open: BTreeMap::new(),
        unchecked: BTreeSet::new(),
        told: HashMap::new(),
    };
    if watching.dynamic_registration == Some(true) {
        let relative = watching.relative_pattern_support == Some(true);
        server.watch(watchers(ctx, config_file, relative))?;
    }
    while let Ok(first) = connection.receiver.recv() {
        let more = iter::from_fn(|| connection.receiver.recv_timeout(SETTLE).ok());
        for message in iter::once(first).chain(more) {
            if !server.handle(message)? {
                return Ok(());
            }
        }
        server.check_changed()?;
    }
    Ok(())
}

/// The directories open in an editor that starts with `params`. One that
/// doesn't know of workspace folders has a root instead.
fn folders(params: &InitializeParams) -> Vec<PathBuf> {
    #[expect(deprecated, reason = "all that some editors send")]
    let root = params.root_uri.as_ref();
    match params.workspace_folders.as_deref() {
        Some(folders) if !folders.is_empty() => paths_of(folders).collect(),
        _ => root.and_then(path_of).into_iter().collect(),
    }
}

fn paths_of(folders: &[WorkspaceFolder]) -> impl Iterator<Item = PathBuf> {
    folders.iter().filter_map(|f| path_of(&f.uri))
}

fn capabilities() -> ServerCapabilities {
    ServerCapabilities {
        text_document_sync: Some(TextDocumentSyncCapability::Options(
            TextDocumentSyncOptions {
                open_close: Some(true),
                change: Some(TextDocumentSyncKind::FULL),
                save: Some(TextDocumentSyncSaveOptions::SaveOptions(
                    SaveOptions::default(),
                )),
                ..TextDocumentSyncOptions::default()
            },
        )),
        code_action_provider: Some(CodeActionProviderCapability::Options(CodeActionOptions {
            code_action_kinds: Some(vec![CodeActionKind::QUICKFIX]),
            ..CodeActionOptions::default()
        })),
        execute_command_provider: Some(ExecuteCommandOptions {
            commands: vec![IGNORE.into()],
            ..ExecuteCommandOptions::default()
        }),
        workspace: Some(WorkspaceServerCapabilities {
            workspace_folders: Some(WorkspaceFoldersServerCapabilities {
                supported: Some(true),
                change_notifications: Some(OneOf::Left(true)),
            }),
            ..WorkspaceServerCapabilities::default()
        }),
        ..ServerCapabilities::default()
    }
}

/// What to watch for a change of settings: a project's, and, in an editor
/// that can watch `relative` to a directory outside the project, the user's
/// and `config_file`.
fn watchers(ctx: &Ctx, config_file: Option<&Path>, relative: bool) -> Vec<FileSystemWatcher> {
    let project = [
        format!("**/{}/**", ctx::PROJECT_DIR),
        format!("**/{}", walk::IGNORE_FILE),
    ]
    .map(GlobPattern::String);
    // Some editors can't watch a directory that isn't there.
    let user = ctx
        .config_dir
        .as_deref()
        .filter(|dir| dir.is_dir())
        .and_then(|dir| below(dir, "**".into()));
    let named = config_file.and_then(|file| {
        let file = ctx.absolute(file);
        below(file.parent()?, file.file_name()?.to_str()?.into())
    });
    let outside = user.into_iter().chain(named).filter(|_| relative);
    project
        .into_iter()
        .chain(outside)
        .map(|glob_pattern| FileSystemWatcher {
            glob_pattern,
            kind: None,
        })
        .collect()
}

/// What matches `pattern` in `dir`.
fn below(dir: &Path, pattern: String) -> Option<GlobPattern> {
    let base_uri = OneOf::Right(uri_of(dir)?);
    Some(GlobPattern::Relative(RelativePattern { base_uri, pattern }))
}

/// A document open in the editor.
struct Open {
    document: TextDocumentItem,
    /// Its URI as the editor writes it, which may not be a valid one. The
    /// editor may know the document by no other spelling.
    spelled: String,
    /// What can be done about each issue its last check showed. A request
    /// for actions comes with each move of the cursor, and the answer
    /// changes only when a check does.
    offered: Vec<Offered>,
}

/// Where an issue is, and what can be done about it.
type Offered = (Range, Vec<CodeActionOrCommand>);

/// What a project's documents are checked with.
struct Project {
    workspace: Workspace,
    /// The workspace's config as a run reads documents with it.
    settings: RunSettings,
}

impl Project {
    fn load(ctx: &Ctx, root: Option<PathBuf>, config_file: Option<&Path>) -> Result<Project> {
        let workspace = Workspace::load(ctx, root, config_file, UseIgnores::Yes)?;
        let settings = RunSettings::try_new(&workspace.settings.config)?;
        Ok(Project {
            workspace,
            settings,
        })
    }
}

/// Each project, or why it didn't load. It lasts for one round of checks,
/// so a change of settings shows in the next.
type Loaded = HashMap<Option<PathBuf>, Result<Project, String>>;

struct Server<'run> {
    ctx: &'run Ctx,
    config_file: Option<&'run Path>,
    connection: &'run Connection,
    /// The directories open in the editor.
    folders: Vec<PathBuf>,
    /// Those open in the editor, by URI.
    open: BTreeMap<String, Open>,
    /// Those to check once no message waits, by URI.
    unchecked: BTreeSet<String>,
    /// The warnings of each project's last check, such as a rule file that
    /// doesn't load, which have been shown.
    told: HashMap<Option<PathBuf>, Vec<Warning>>,
}

impl Server<'_> {
    /// Handles one message. `false` once the editor says to exit.
    fn handle(&mut self, message: Message) -> Result<bool> {
        match message {
            Message::Request(request) => {
                if self.connection.handle_shutdown(&request).map_err(broken)? {
                    return Ok(false);
                }
                let response = self.answer(request);
                self.send(Message::Response(response))?;
            }
            Message::Notification(notification) => self.hear(notification)?,
            Message::Response(_) => {}
        }
        Ok(true)
    }

    /// Asks the editor to say when a file that `watchers` match changes. Its
    /// response changes nothing.
    fn watch(&self, watchers: Vec<FileSystemWatcher>) -> Result<()> {
        let method = note::DidChangeWatchedFiles::METHOD;
        let options = DidChangeWatchedFilesRegistrationOptions { watchers };
        let registration = Registration {
            id: method.into(),
            method: method.into(),
            register_options: Some(serde_json::to_value(options).map_err(broken)?),
        };
        self.send(Message::Request(Request::new(
            RequestId::from(method.to_owned()),
            request::RegisterCapability::METHOD.into(),
            RegistrationParams {
                registrations: vec![registration],
            },
        )))
    }

    fn answer(&mut self, request: Request) -> Response {
        let Request { id, method, params } = request;
        match method.as_str() {
            request::CodeActionRequest::METHOD => {
                let spelled = spelled(&params);
                respond(id, params, |p: CodeActionParams| {
                    let actions = self.actions(&p).map_err(|e| e.to_string())?;
                    let uri = p.text_document.uri.as_str();
                    serde_json::to_value(actions)
                        .map(|actions| respelled(actions, uri, &spelled))
                        .map_err(|e| e.to_string())
                })
            }
            request::ExecuteCommand::METHOD => {
                respond(id, params, |p: ExecuteCommandParams| self.execute(p))
            }
            _ => Response::new_err(
                id,
                ErrorCode::MethodNotFound as i32,
                format!("proserunner doesn't answer {method}"),
            ),
        }
    }

    fn hear(&mut self, notification: Notification) -> Result<()> {
        let Notification { method, params } = notification;
        let spelled = spelled(&params);
        match method.as_str() {
            note::DidOpenTextDocument::METHOD => {
                if let Some(p) = self.understand::<note::DidOpenTextDocument>(params)? {
                    let document = p.text_document;
                    let key = document.uri.to_string();
                    let open = Open {
                        document,
                        spelled,
                        offered: Vec::new(),
                    };
                    self.open.insert(key.clone(), open);
                    self.unchecked.insert(key);
                }
            }
            note::DidChangeTextDocument::METHOD => {
                if let Some(p) = self.understand::<note::DidChangeTextDocument>(params)? {
                    let key = p.text_document.uri.to_string();
                    // Each change is the whole text, so the last is all.
                    if let Some(open) = self.open.get_mut(&key)
                        && let Some(change) = p.content_changes.into_iter().next_back()
                    {
                        open.document.text = change.text;
                        open.document.version = p.text_document.version;
                        self.unchecked.insert(key);
                    }
                }
            }
            note::DidCloseTextDocument::METHOD => {
                if let Some(p) = self.understand::<note::DidCloseTextDocument>(params)?
                    && let Some(open) = self.open.remove(p.text_document.uri.as_str())
                {
                    self.publish(&open, Vec::new(), None)?;
                }
            }
            note::DidChangeWorkspaceFolders::METHOD => {
                if let Some(p) = self.understand::<note::DidChangeWorkspaceFolders>(params)? {
                    let removed: Vec<PathBuf> = paths_of(&p.event.removed).collect();
                    self.folders.retain(|folder| !removed.contains(folder));
                    self.folders.extend(paths_of(&p.event.added));
                    self.recheck_all();
                }
            }
            // What was saved can be config, a rule or an ignore list.
            note::DidSaveTextDocument::METHOD | note::DidChangeWatchedFiles::METHOD => {
                self.recheck_all();
            }
            _ => {}
        }
        Ok(())
    }

    /// The `params` of the notification `N`. Those that can't be read are
    /// logged, since a notification has no response to say so.
    fn understand<N: note::Notification>(
        &self,
        params: serde_json::Value,
    ) -> Result<Option<N::Params>> {
        match read(params) {
            Ok(params) => Ok(Some(params)),
            Err(e) => {
                self.notify::<note::LogMessage>(LogMessageParams {
                    typ: MessageType::ERROR,
                    message: format!("{SOURCE}: can't read {}: {e}", N::METHOD),
                })?;
                Ok(None)
            }
        }
    }

    fn recheck_all(&mut self) {
        self.unchecked.extend(self.open.keys().cloned());
    }

    /// Checks each document that changed, and shows what's in it.
    fn check_changed(&mut self) -> Result<()> {
        let mut loaded = Loaded::new();
        for key in mem::take(&mut self.unchecked) {
            self.check_one(&mut loaded, &key)?;
        }
        Ok(())
    }

    /// Checks the open document at `key`, shows what's in it, and keeps
    /// what can be done about it.
    fn check_one(&mut self, loaded: &mut Loaded, key: &str) -> Result<()> {
        // It can have closed since it changed.
        let Some(open) = self.open.get(key) else {
            return Ok(());
        };
        let result = self.check(loaded, &open.document);
        let (diagnostics, offered) = shown(&open.document.uri, &result);
        self.publish(open, diagnostics, Some(open.document.version))?;
        if let Some(open) = self.open.get_mut(key) {
            open.offered = offered;
        }
        if let Ok(Some((workspace, _))) = result {
            self.tell(workspace)?;
        }
        Ok(())
    }

    /// Checks `document` in its project's workspace, which is loaded if it
    /// isn't in `loaded` yet. An error is why it wasn't checked.
    fn check<'w>(
        &self,
        loaded: &'w mut Loaded,
        document: &TextDocumentItem,
    ) -> Result<Option<(&'w Workspace, Checked)>, String> {
        let project = self
            .ctx
            .project_for(path_of(&document.uri).as_deref())
            .map_err(|e| e.to_string())?;
        let project = loaded
            .entry(project)
            .or_insert_with_key(|root| {
                Project::load(self.ctx, root.clone(), self.config_file).map_err(|e| e.to_string())
            })
            .as_ref()
            .map_err(Clone::clone)?;
        let checked =
            check(self.ctx, project, &self.folders, document).map_err(|e| e.to_string())?;
        Ok(checked.map(|checked| (&project.workspace, checked)))
    }

    /// The actions for the issues in a range: each suggestion, then
    /// ignoring the issue. They're those of the document's last check,
    /// which runs first if the document has changed since, or settings
    /// may have.
    fn actions(&mut self, params: &CodeActionParams) -> Result<Vec<CodeActionOrCommand>> {
        let wants_fixes = params.context.only.as_ref().is_none_or(|kinds| {
            kinds
                .iter()
                .any(|k| *k == CodeActionKind::QUICKFIX || *k == CodeActionKind::EMPTY)
        });
        let key = params.text_document.uri.as_str();
        if !wants_fixes {
            return Ok(Vec::new());
        }
        if self.unchecked.remove(key) {
            self.check_one(&mut Loaded::new(), key)?;
        }
        let offered = self.open.get(key).map_or(&[][..], |open| &open.offered);
        Ok(offered
            .iter()
            .filter(|(range, _)| overlaps(*range, params.range))
            .flat_map(|(_, actions)| actions.iter().cloned())
            .collect())
    }

    fn execute(&mut self, params: ExecuteCommandParams) -> Result<(), String> {
        if params.command != IGNORE {
            return Err(format!("proserunner has no command {}", params.command));
        }
        let argument = params.arguments.into_iter().next().unwrap_or_default();
        let ignore: Ignore = read(argument).map_err(|e| e.to_string())?;
        ignore
            .write(self.ctx, self.config_file)
            .map_err(|e| e.to_string())?;
        self.recheck_all();
        Ok(())
    }

    /// Shows `diagnostics` in the document `open`.
    fn publish(
        &self,
        open: &Open,
        diagnostics: Vec<Diagnostic>,
        version: Option<i32>,
    ) -> Result<()> {
        let uri = &open.document.uri;
        let params = serde_json::to_value(PublishDiagnosticsParams {
            uri: uri.clone(),
            diagnostics,
            version,
        })
        .map_err(broken)?;
        self.send(Message::Notification(Notification {
            method: note::PublishDiagnostics::METHOD.into(),
            params: respelled(params, uri.as_str(), &open.spelled),
        }))
    }

    /// Shows those of `workspace`'s warnings that its project's last check
    /// didn't have.
    fn tell(&mut self, workspace: &Workspace) -> Result<()> {
        let project = &workspace.settings.project;
        let warnings = &workspace.warnings;
        let told = self.told.get(project).map_or(&[][..], Vec::as_slice);
        for warning in warnings.iter().filter(|w| !told.contains(w)) {
            self.notify::<note::ShowMessage>(ShowMessageParams {
                typ: MessageType::WARNING,
                message: format!("{SOURCE}: {warning}"),
            })?;
        }
        self.told.insert(project.clone(), warnings.clone());
        Ok(())
    }

    fn notify<N: note::Notification>(&self, params: N::Params) -> Result<()> {
        self.send(Message::Notification(Notification::new(
            N::METHOD.into(),
            params,
        )))
    }

    fn send(&self, message: Message) -> Result<()> {
        self.connection.sender.send(message).map_err(broken)
    }
}

/// Reads a message's `params`. Some editors leave characters such as `[` in
/// a URI, which isn't valid, so they're encoded first.
fn read<T: DeserializeOwned>(params: serde_json::Value) -> serde_json::Result<T> {
    serde_json::from_value(with_valid_uris(params))
}

/// The members of a message that hold a URI.
const URI_KEYS: &[&str] = &["uri", "rootUri"];

fn with_valid_uris(value: serde_json::Value) -> serde_json::Value {
    use serde_json::Value;

    match value {
        Value::Object(members) => members
            .into_iter()
            .map(|(key, value)| {
                let value = match value {
                    Value::String(uri) if URI_KEYS.contains(&key.as_str()) => {
                        Value::String(valid_uri(uri))
                    }
                    value => with_valid_uris(value),
                };
                (key, value)
            })
            .collect(),
        Value::Array(items) => items.into_iter().map(with_valid_uris).collect(),
        value => value,
    }
}

/// `uri` with what can't be in one percent-encoded, if it isn't valid.
fn valid_uri(uri: String) -> String {
    if uri.parse::<Uri>().is_ok() {
        return uri;
    }
    uri.char_indices()
        .map(|(i, c)| {
            if c.is_ascii_alphanumeric()
                || "-._~:/?#@!$&'()*+,;=".contains(c)
                || is_escape(&uri[i..])
            {
                c.to_string()
            } else {
                fsutil::encode_path(c.encode_utf8(&mut [0; 4]), /*keep_colon=*/ true)
            }
        })
        .collect()
}

/// Whether `text` starts with a percent-encoded byte, such as `%20`.
fn is_escape(text: &str) -> bool {
    text.strip_prefix('%')
        .and_then(|rest| rest.as_bytes().get(..2))
        .is_some_and(|digits| digits.iter().all(u8::is_ascii_hexdigit))
}

/// The URI of the document that `params` are about, as the editor wrote it.
fn spelled(params: &serde_json::Value) -> String {
    params["textDocument"]["uri"]
        .as_str()
        .unwrap_or_default()
        .into()
}

/// `value` with the URI `valid` as the editor spells it, both where it's
/// a `uri` and where it's the key of an edit's `changes`.
fn respelled(value: serde_json::Value, valid: &str, spelled: &str) -> serde_json::Value {
    use serde_json::Value;

    if valid == spelled {
        return value;
    }
    match value {
        Value::Object(members) => members
            .into_iter()
            .map(|(key, value)| match value {
                Value::String(uri) if key == "uri" && uri == valid => (key, spelled.into()),
                value if key == valid => (spelled.into(), value),
                value => (key, respelled(value, valid, spelled)),
            })
            .collect(),
        Value::Array(items) => items
            .into_iter()
            .map(|item| respelled(item, valid, spelled))
            .collect(),
        value => value,
    }
}

/// The response to request `id`: what `answer` makes of its `params`.
fn respond<P: DeserializeOwned, R: Serialize>(
    id: RequestId,
    params: serde_json::Value,
    answer: impl FnOnce(P) -> Result<R, String>,
) -> Response {
    match read(params) {
        Err(e) => Response::new_err(id, ErrorCode::InvalidParams as i32, e.to_string()),
        Ok(params) => match answer(params) {
            Ok(result) => Response::new_ok(id, result),
            Err(message) => Response::new_err(id, ErrorCode::RequestFailed as i32, message),
        },
    }
}

/// Checks `open`, in its `project`, as `proserunner check --force-exclude`
/// checks its file. `None` for one that's excluded, or that proserunner
/// doesn't read. `folders` are those open in the editor.
fn check(
    ctx: &Ctx,
    project: &Project,
    folders: &[PathBuf],
    open: &TextDocumentItem,
) -> Result<Option<Checked>> {
    let workspace = &project.workspace;
    let path = path_of(&open.uri);
    let config = &workspace.settings.config;
    let format = path
        .as_deref()
        .and_then(|p| config.format_of(p))
        .or_else(|| format_named(&open.language_id));
    let Some(format) = format else {
        return Ok(None);
    };
    let root = workspace.settings.project.as_deref();
    if let Some(path) = &path
        && walk::is_excluded(
            path,
            &config.exclude,
            outermost(path, root, folders, &ctx.cwd),
        )
    {
        return Ok(None);
    }

    let checker = workspace.checker(&project.settings);
    let display = path
        .as_deref()
        .map_or_else(|| open.uri.to_string(), |p| ctx.display(p));
    let source = Source::new(display, path, format, open.text.as_str());
    checker.check(source).map(Some)
}

/// The diagnostics that `result`, from [`Server::check`], shows in the
/// document at `uri`, and what can be done about each issue.
fn shown(
    uri: &Uri,
    result: &Result<Option<(&Workspace, Checked)>, String>,
) -> (Vec<Diagnostic>, Vec<Offered>) {
    match result {
        Ok(Some((workspace, checked))) => {
            let report = report::build(&workspace.rules, slice::from_ref(&checked.document));
            let (issues, offered): (Vec<Diagnostic>, Vec<Offered>) = report
                .issues
                .iter()
                .map(|issue| {
                    let diagnostic = diagnostic(issue);
                    let actions = actions(uri, issue, &diagnostic);
                    let range = diagnostic.range;
                    (diagnostic, (range, actions))
                })
                .unzip();
            let diagnostics = caveats(checked).into_iter().chain(issues).collect();
            (diagnostics, offered)
        }
        Ok(None) => (Vec::new(), Vec::new()),
        Err(why) => (vec![failure(why)], Vec::new()),
    }
}

/// Where a walk that reaches `path` starts: the outermost of its `project`
/// and the editor's `folders` that it's in, so that no directory an ignore
/// file covers is passed over. It's `cwd` only for a path in none, since an
/// editor can start the server anywhere, such as in the home directory,
/// whose ignore file could cover the whole project.
fn outermost<'a>(
    path: &Path,
    project: Option<&'a Path>,
    folders: &'a [PathBuf],
    cwd: &'a Path,
) -> &'a Path {
    project
        .into_iter()
        .chain(folders.iter().map(PathBuf::as_path))
        .filter(|root| path.starts_with(root))
        .min_by_key(|root| root.components().count())
        .unwrap_or(cwd)
}

/// An issue as the editor shows it.
fn diagnostic(issue: &Reported<'_>) -> Diagnostic {
    Diagnostic {
        range: range(issue),
        severity: Some(severity(issue.level)),
        code: Some(NumberOrString::String(issue.rule.id.clone())),
        source: Some(SOURCE.into()),
        message: issue.message.to_string(),
        ..Diagnostic::default()
    }
}

/// A hint is information: editors barely show what the protocol calls a
/// hint.
fn severity(level: Level) -> DiagnosticSeverity {
    match level {
        Level::Error => DiagnosticSeverity::ERROR,
        Level::Warning => DiagnosticSeverity::WARNING,
        _ => DiagnosticSeverity::INFORMATION,
    }
}

/// Why a document wasn't checked, such as a mistake in config, where a
/// writer sees it: on its first line.
fn failure(why: &str) -> Diagnostic {
    remark(1, DiagnosticSeverity::ERROR, format!("Not checked: {why}"))
}

/// What a run warns about in a document it checked: that it was read as
/// another format, and each pattern that gave up. They're diagnostics, not
/// messages, so they go away once they're no longer so.
fn caveats(checked: &Checked) -> Vec<Diagnostic> {
    let read_as = checked.problem.as_ref().and_then(read_as);
    let read_as = read_as.map(|why| (1, format!("This is {why}")));
    let gave_up = checked
        .warnings
        .iter()
        .map(|w| (w.position.line, gave_up(w)));
    read_as
        .into_iter()
        .chain(gave_up)
        .map(|(line, message)| remark(line, DiagnosticSeverity::WARNING, message))
        .collect()
}

/// A diagnostic about the document and not an issue in it, at the start of
/// `line`, which counts from 1.
fn remark(line: usize, severity: DiagnosticSeverity, message: String) -> Diagnostic {
    let start = Position::new(number(line - 1), 0);
    Diagnostic {
        range: Range::new(start, start),
        severity: Some(severity),
        source: Some(SOURCE.into()),
        message,
        ..Diagnostic::default()
    }
}

/// What can be done about `issue`, in the document at `uri`: a replacement
/// for each suggestion, best first, then ignoring it, unless the document
/// has no file, which no ignore can name.
fn actions(uri: &Uri, issue: &Reported<'_>, diagnostic: &Diagnostic) -> Vec<CodeActionOrCommand> {
    let action = |title: String| CodeAction {
        title,
        kind: Some(CodeActionKind::QUICKFIX),
        diagnostics: Some(vec![diagnostic.clone()]),
        ..CodeAction::default()
    };
    let replace = |(i, text): (usize, String)| {
        let title = format!("Replace with “{text}”");
        let edit = TextEdit::new(diagnostic.range, text);
        CodeAction {
            is_preferred: Some(i == 0),
            edit: Some(WorkspaceEdit::new([(uri.clone(), vec![edit])].into())),
            ..action(title)
        }
    };
    let ignore = |path: &Path| {
        let ignore = Ignore {
            path: path.to_path_buf(),
            rule: issue.rule.id.clone(),
            matched: issue.shown().into_owned(),
        };
        let title = format!(
            "Ignore “{}” in this file ({})",
            excerpt(&ignore.matched),
            ignore.rule
        );
        let argument = serde_json::to_value(&ignore).unwrap_or_default();
        CodeAction {
            command: Some(Command::new(
                title.clone(),
                IGNORE.into(),
                Some(vec![argument]),
            )),
            ..action(title)
        }
    };
    issue
        .replacements()
        .into_iter()
        .enumerate()
        .map(replace)
        .chain(issue.path.map(ignore))
        .map(CodeActionOrCommand::CodeAction)
        .collect()
}

/// `text`, cut short with "…" past [`MAX_EXCERPT`] characters.
fn excerpt(text: &str) -> Cow<'_, str> {
    match text.char_indices().nth(MAX_EXCERPT) {
        None => Cow::Borrowed(text),
        Some(_) => {
            let kept: String = text.chars().take(MAX_EXCERPT - 1).collect();
            Cow::Owned(format!("{}…", kept.trim_end()))
        }
    }
}

/// [`IGNORE`]'s argument: the issue to ignore, wherever its match is in its
/// file.
#[derive(Debug, Serialize, Deserialize)]
struct Ignore {
    path: PathBuf,
    rule: String,
    matched: String,
}

impl Ignore {
    /// Writes it where `--ignore-issues` would.
    fn write(self, ctx: &Ctx, config_file: Option<&Path>) -> Result<()> {
        let project = ctx.project_for([self.path.as_path()])?;
        let settings = Settings::load(ctx, project, config_file)?;
        let scope = settings.target(ScopeChoice::Default, Writer::Issues)?;
        let file = ignores::file_for(ctx, &scope, &self.path);
        let entry = Entry::new(file, Some(self.rule), self.matched);
        ignores::edit(ctx, &scope, |store| store.add_issues([entry]))?;
        Ok(())
    }
}

/// The file at `uri`, or `None` for a document that isn't one, such as one
/// not saved yet.
fn path_of(uri: &Uri) -> Option<PathBuf> {
    let is_file = uri.scheme().is_some_and(|s| s.as_str() == "file");
    if !is_file {
        return None;
    }
    let path = uri.path().as_estr().decode().into_string().ok()?;
    Some(PathBuf::from(path.into_owned()))
}

/// The URI of the file at `path`, or `None` when it isn't UTF-8.
fn uri_of(path: &Path) -> Option<Uri> {
    path.to_str()?;
    fsutil::file_uri(path).parse().ok()
}

/// The format for what an editor calls a language, for a document whose
/// name doesn't say.
fn format_named(language: &str) -> Option<Format> {
    let name = match language {
        "plaintext" => "text",
        "javascriptreact" => "javascript",
        "typescriptreact" => "tsx",
        name => name,
    };
    Format::named(name)
}

/// Where `issue` is, as the protocol counts: from 0, and in UTF-16 code
/// units.
fn range(issue: &Reported<'_>) -> Range {
    let position = |line: usize, at: usize| {
        let column = report::utf16_column(issue.source, at);
        Position::new(number(line - 1), number(column - 1))
    };
    Range::new(
        position(issue.line, issue.span.start),
        position(issue.end_line, issue.span.end),
    )
}

/// `n` as the protocol has numbers.
fn number(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// Whether two ranges share a position. A cursor is an empty range, which
/// touches a word at either end.
fn overlaps(a: Range, b: Range) -> bool {
    a.start <= b.end && b.start <= a.end
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::thread;

    use serde_json::{Value, json};

    use super::*;

    /// An editor's end of a server for the project at `root`.
    struct Editor {
        connection: Connection,
        next: i32,
    }

    impl Editor {
        /// Runs `session` against a server in a project with `config`.
        fn with(config: &str, session: impl FnOnce(&mut Editor, &Path)) {
            Editor::that_can(json!({}), config, session);
        }

        /// The same, in an editor with `capabilities`.
        fn that_can(capabilities: Value, config: &str, session: impl FnOnce(&mut Editor, &Path)) {
            let start = |_: &Path| json!({"capabilities": capabilities});
            Editor::started_in("", start, config, session);
        }

        /// The same, for a server started in `cwd`, a directory of the
        /// project, with the `initialize` params that `start` gives for
        /// the project's root.
        fn started_in(
            cwd: &str,
            start: impl FnOnce(&Path) -> Value,
            config: &str,
            session: impl FnOnce(&mut Editor, &Path),
        ) {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("a project");
            fs::create_dir_all(root.join(".proserunner")).unwrap();
            fs::write(root.join(".proserunner/config.toml"), config).unwrap();
            fs::create_dir_all(dir.path().join("home/.config/proserunner")).unwrap();
            let home = dir.path().join("home");
            let ctx = Ctx::new(root.join(cwd), Some(home), None, true);
            let (server, client) = Connection::memory();
            thread::scope(|s| {
                let serving = s.spawn(|| serve(&ctx, None, &server));
                let mut editor = Editor {
                    connection: client,
                    next: 0,
                };
                editor.request("initialize", start(&root));
                editor.notify("initialized", json!({}));
                session(&mut editor, &root);
                editor.request("shutdown", Value::Null);
                editor.notify("exit", Value::Null);
                serving.join().unwrap().unwrap();
            });
        }

        /// The next message, which has to come soon.
        fn receive(&self) -> Message {
            self.connection
                .receiver
                .recv_timeout(Duration::from_secs(10))
                .unwrap()
        }

        fn notify(&self, method: &str, params: Value) {
            let message = Message::Notification(Notification::new(method.into(), params));
            self.connection.sender.send(message).unwrap();
        }

        fn request(&mut self, method: &str, params: Value) -> Response {
            self.next += 1;
            let id = RequestId::from(self.next);
            let request = Request::new(id.clone(), method.into(), params);
            self.connection.sender.send(request.into()).unwrap();
            loop {
                if let Message::Response(response) = self.receive() {
                    assert_eq!(response.id, id);
                    return response;
                }
            }
        }

        fn open(&self, uri: &str, language: &str, text: &str) {
            let document = json!({"uri": uri, "languageId": language, "version": 1, "text": text});
            self.notify("textDocument/didOpen", json!({"textDocument": document}));
        }

        /// The params of the next notification for `method`.
        fn hear(&self, method: &str) -> Value {
            loop {
                match self.receive() {
                    Message::Notification(n) if n.method == method => return n.params,
                    _ => {}
                }
            }
        }

        /// The next diagnostics, as "line:start-end code".
        fn diagnostics(&self) -> Vec<String> {
            let params = self.hear("textDocument/publishDiagnostics");
            let list: Vec<Diagnostic> = read(params["diagnostics"].clone()).unwrap();
            list.iter()
                .map(|d| {
                    let code = match &d.code {
                        Some(NumberOrString::String(code)) => code,
                        _ => &d.message,
                    };
                    let (start, end) = (d.range.start, d.range.end);
                    format!(
                        "{}:{}-{} {code}",
                        start.line, start.character, end.character
                    )
                })
                .collect()
        }
    }

    /// The URI of `name` in `root`, whose path has a space.
    fn uri(root: &Path, name: &str) -> String {
        fsutil::file_uri(&root.join(name))
    }

    /// The `initialize` params of an editor with `folder` open.
    fn opened(folder: &Path) -> Value {
        let folder = json!({"uri": uri(folder, ""), "name": "a folder"});
        json!({"capabilities": {}, "workspaceFolders": [folder]})
    }

    #[test]
    fn issues_follow_the_text() {
        Editor::with("schema = 1\n", |editor, root| {
            let uri = uri(root, "a.md");
            editor.open(&uri, "markdown", "Ok.\n\n\u{1F600} We utilize it.\n");
            assert_eq!(editor.diagnostics(), ["2:6-13 default/needless-variants"]);
            editor.notify(
                "textDocument/didChange",
                json!({
                    "textDocument": {"uri": uri, "version": 2},
                    "contentChanges": [{"text": "We use it.\n"}],
                }),
            );
            assert!(editor.diagnostics().is_empty());
            editor.notify(
                "textDocument/didClose",
                json!({"textDocument": {"uri": uri}}),
            );
            assert!(editor.diagnostics().is_empty());
        });
    }

    #[test]
    fn actions_follow_a_change_not_yet_checked() {
        Editor::with("schema = 1\n", |editor, root| {
            let uri = uri(root, "a.md");
            editor.open(&uri, "markdown", "We use it.\n");
            assert!(editor.diagnostics().is_empty());
            editor.notify(
                "textDocument/didChange",
                json!({
                    "textDocument": {"uri": uri, "version": 2},
                    "contentChanges": [{"text": "We utilize it.\n"}],
                }),
            );
            let cursor = json!({"line": 0, "character": 5});
            let response = editor.request(
                "textDocument/codeAction",
                json!({
                    "textDocument": {"uri": uri},
                    "range": {"start": cursor, "end": cursor},
                    "context": {"diagnostics": []},
                }),
            );
            let actions = response.response_result.unwrap();
            assert_eq!(actions[0]["edit"]["changes"][&uri][0]["newText"], "use");
        });
    }

    #[test]
    fn fixes_and_ignores() {
        Editor::with("schema = 1\n", |editor, root| {
            let uri = uri(root, "a.md");
            editor.open(&uri, "markdown", "Utilize it, then utilize that.\n");
            assert_eq!(editor.diagnostics().len(), 2);
            let cursor = json!({"line": 0, "character": 3});
            let response = editor.request(
                "textDocument/codeAction",
                json!({
                    "textDocument": {"uri": uri},
                    "range": {"start": cursor, "end": cursor},
                    "context": {"diagnostics": []},
                }),
            );
            let actions = response.response_result.unwrap();
            let titles: Vec<&str> = actions
                .as_array()
                .unwrap()
                .iter()
                .map(|a| a["title"].as_str().unwrap())
                .collect();
            assert_eq!(
                titles,
                [
                    "Replace with “Use”",
                    "Ignore “Utilize” in this file (default/needless-variants)"
                ]
            );
            assert_eq!(actions[0]["edit"]["changes"][&uri][0]["newText"], "Use");

            let command = &actions[1]["command"];
            let response = editor.request("workspace/executeCommand", command.clone());
            assert_eq!(response.response_result.unwrap(), Value::Null);
            assert!(editor.diagnostics().is_empty());
            let written = fs::read_to_string(root.join(".proserunner/ignores.toml")).unwrap();
            assert!(written.contains("file = \"a.md\""), "{written}");
        });
    }

    #[test]
    fn an_ignore_action_shows_and_writes_what_a_report_shows() {
        let config = "schema = 1\nrules = [{ path = \".proserunner/rules\", prefix = \"mine\" }]\n";
        Editor::with(config, |editor, root| {
            let rules = root.join(".proserunner/rules");
            fs::create_dir_all(&rules).unwrap();
            let long = "schema = 1\nlimit = { max = 5, unit = \"words\", per = \"sentence\" }\n";
            fs::write(rules.join("long.toml"), long).unwrap();
            let uri = uri(root, "a.md");
            let text = "Run `foo` to start the server, then wait until it says it is ready.\n";
            editor.open(&uri, "markdown", text);
            assert_eq!(editor.diagnostics().len(), 1);
            let cursor = json!({"line": 0, "character": 0});
            let response = editor.request(
                "textDocument/codeAction",
                json!({
                    "textDocument": {"uri": uri},
                    "range": {"start": cursor, "end": cursor},
                    "context": {"diagnostics": []},
                }),
            );
            let action = response.response_result.unwrap()[0].clone();
            assert_eq!(
                action["title"],
                "Ignore “Run … to start the server, then wait un…” in this file (mine/long)"
            );
            editor.request("workspace/executeCommand", action["command"].clone());
            assert!(editor.diagnostics().is_empty());
            let written = fs::read_to_string(root.join(".proserunner/ignores.toml")).unwrap();
            let whole = "Run … to start the server, then wait until it says it is ready.";
            assert!(written.contains(whole), "{written}");
        });
    }

    #[test]
    fn config_applies_and_is_never_out_of_date() {
        let config = "schema = 1\n[check]\nexclude = [\"drafts/\"]\n";
        Editor::with(config, |editor, root| {
            editor.open(&uri(root, "drafts/a.md"), "markdown", "We utilize it.\n");
            assert!(editor.diagnostics().is_empty());
            editor.open(&uri(root, "a.rs"), "rust", "// We utilize it.\n");
            assert_eq!(editor.diagnostics(), ["0:6-13 default/needless-variants"]);
            editor.open(&uri(root, "a.toml"), "toml", "# We utilize it.\n");
            assert!(editor.diagnostics().is_empty());

            fs::write(root.join(".proserunner/config.toml"), "schema = 2\n").unwrap();
            editor.notify("workspace/didChangeWatchedFiles", json!({"changes": []}));
            let shown = editor.diagnostics();
            assert!(shown[0].contains("Not checked: "), "{shown:?}");
        });
    }

    #[test]
    fn an_ignore_file_applies_wherever_the_server_starts() {
        let excludes = |editor: &mut Editor, root: &Path| {
            fs::write(root.join(walk::IGNORE_FILE), "drafts/\n").unwrap();
            editor.open(&uri(root, "drafts/a.md"), "markdown", "We utilize it.\n");
            assert!(editor.diagnostics().is_empty());
            editor.open(&uri(root, "a.md"), "markdown", "We utilize it.\n");
            assert_eq!(editor.diagnostics().len(), 1);
        };
        let nothing = |_: &Path| json!({"capabilities": {}});
        Editor::started_in("drafts", nothing, "schema = 1\n", excludes);

        // With no project, the editor's folder says where it starts.
        let folder = |root: &Path| {
            fs::remove_dir_all(root.join(ctx::PROJECT_DIR)).unwrap();
            opened(root)
        };
        Editor::started_in("drafts", folder, "schema = 1\n", excludes);

        // A project of its own in there doesn't bring it back.
        Editor::started_in("", opened, "schema = 1\n", |editor, root| {
            fs::create_dir_all(root.join("drafts").join(ctx::PROJECT_DIR)).unwrap();
            excludes(editor, root);
        });
    }

    #[test]
    fn an_ignore_file_above_the_project_and_folders_doesnt_apply() {
        let above = |root: &Path| {
            fs::create_dir_all(root.join("work").join(ctx::PROJECT_DIR)).unwrap();
            fs::write(root.join(walk::IGNORE_FILE), "work/\n").unwrap();
        };
        let checks = |editor: &mut Editor, root: &Path| {
            editor.open(&uri(root, "work/a.md"), "markdown", "We utilize it.\n");
            assert_eq!(editor.diagnostics().len(), 1);
        };
        let project = |root: &Path| {
            above(root);
            json!({"capabilities": {}})
        };
        Editor::started_in("", project, "schema = 1\n", checks);
        let folder = |root: &Path| {
            above(root);
            fs::remove_dir_all(root.join("work").join(ctx::PROJECT_DIR)).unwrap();
            fs::remove_dir_all(root.join(ctx::PROJECT_DIR)).unwrap();
            opened(&root.join("work"))
        };
        Editor::started_in("", folder, "schema = 1\n", checks);
    }

    #[test]
    fn asks_an_editor_that_can_to_watch_settings() {
        let can = |relative: bool| {
            json!({"workspace": {"didChangeWatchedFiles": {
                "dynamicRegistration": true,
                "relativePatternSupport": relative,
            }}})
        };
        let watched = |editor: &Editor| {
            let Message::Request(request) = editor.receive() else {
                panic!("no request");
            };
            assert_eq!(request.method, "client/registerCapability");
            let registration = &request.params["registrations"][0];
            assert_eq!(registration["method"], "workspace/didChangeWatchedFiles");
            let response = Response::new_ok(request.id, Value::Null);
            editor.connection.sender.send(response.into()).unwrap();
            registration["registerOptions"]["watchers"].clone()
        };
        let project = [
            json!({"globPattern": "**/.proserunner/**"}),
            json!({"globPattern": "**/.proserunnerignore"}),
        ];
        Editor::that_can(can(false), "schema = 1\n", |editor, _| {
            assert_eq!(watched(editor), json!(project));
        });
        Editor::that_can(can(true), "schema = 1\n", |editor, root| {
            let user = root.with_file_name("home").join(".config/proserunner");
            let base = uri(&user, "");
            let user = json!({"globPattern": {
                "baseUri": base.trim_end_matches('/'),
                "pattern": "**",
            }});
            let [settings, ignores] = project.clone();
            assert_eq!(watched(editor), json!([settings, ignores, user]));
        });
    }

    #[test]
    fn what_a_run_warns_about_is_shown_until_its_fixed() {
        Editor::with("schema = 1\n", |editor, root| {
            let uri = uri(root, "a.mdx");
            editor.open(&uri, "mdx", "We utilize <b>it.\n");
            let shown = editor.diagnostics();
            assert_eq!(shown.len(), 2, "{shown:?}");
            assert!(
                shown[0].starts_with("0:0-0 This is read as markdown, because it isn't valid MDX"),
                "{shown:?}"
            );
            assert_eq!(shown[1], "0:3-10 default/needless-variants");
            editor.notify(
                "textDocument/didChange",
                json!({
                    "textDocument": {"uri": uri, "version": 2},
                    "contentChanges": [{"text": "We use it.\n"}],
                }),
            );
            assert!(editor.diagnostics().is_empty());
        });
    }

    #[test]
    fn a_pattern_that_gives_up_is_shown_where_it_did() {
        let config = "schema = 1\nrules = [\"default\", { path = \".proserunner/rules\", prefix = \"mine\" }]\n";
        Editor::with(config, |editor, root| {
            let rules = root.join(".proserunner/rules");
            fs::create_dir_all(&rules).unwrap();
            let slow = "schema = 1\nmessage = \"Slow.\"\npatterns = ['(a|aa)+\\1b']\n";
            fs::write(rules.join("slow.toml"), slow).unwrap();
            let text = format!("Ok.\n\n{}\n", "a".repeat(40));
            editor.open(&uri(root, "a.md"), "markdown", &text);
            let shown = editor.diagnostics();
            assert_eq!(shown.len(), 1, "{shown:?}");
            assert!(
                shown[0].starts_with("2:0-0 `mine/slow` gave up on the pattern"),
                "{shown:?}"
            );
        });
    }

    #[test]
    fn a_document_with_no_file() {
        Editor::with("schema = 1\n", |editor, _| {
            editor.open("untitled:Untitled-1", "plaintext", "We utilize it.\n");
            assert_eq!(editor.diagnostics(), ["0:3-10 default/needless-variants"]);
        });
    }

    #[test]
    fn what_it_doesnt_know_is_an_error_response() {
        Editor::with("schema = 1\n", |editor, _| {
            let response = editor.request("textDocument/hover", json!({}));
            assert_eq!(
                response.response_result.unwrap_err().code,
                ErrorCode::MethodNotFound as i32
            );
            let response = editor.request(
                "workspace/executeCommand",
                json!({"command": "other", "arguments": []}),
            );
            assert!(
                response
                    .response_result
                    .unwrap_err()
                    .message
                    .contains("other")
            );
        });
    }

    #[test]
    fn a_percent_sign_that_isnt_an_escape_is_encoded() {
        for (written, valid) in [
            ("file:///50% off [x].md", "file:///50%25%20off%20%5Bx%5D.md"),
            ("file:///a%20b [x].md", "file:///a%20b%20%5Bx%5D.md"),
            ("file:///100%", "file:///100%25"),
            ("file:///%2", "file:///%252"),
            ("file:///%\u{e9}", "file:///%25%C3%A9"),
            ("file:///a%20b.md", "file:///a%20b.md"),
        ] {
            assert_eq!(valid_uri(written.into()), valid);
            assert!(valid.parse::<Uri>().is_ok(), "{valid}");
        }
    }

    #[test]
    fn a_uri_that_isnt_valid_is_read_and_sent_back_as_written() {
        Editor::with("schema = 1\n", |editor, root| {
            let valid = uri(root, "pages/[slug]|{a}.md");
            let raw = ["[", "]", "|", "{", "}"].iter().fold(valid, |uri, c| {
                uri.replace(&fsutil::encode_path(c, false), c)
            });
            let document = json!({"uri": raw});
            editor.open(&raw, "markdown", "We utilize it.\n");
            let shown = editor.hear("textDocument/publishDiagnostics");
            assert_eq!(shown["uri"], raw);
            assert_eq!(shown["diagnostics"].as_array().unwrap().len(), 1);

            let cursor = json!({"line": 0, "character": 4});
            let response = editor.request(
                "textDocument/codeAction",
                json!({
                    "textDocument": document,
                    "range": {"start": cursor, "end": cursor},
                    "context": {"diagnostics": []},
                }),
            );
            let actions = response.response_result.unwrap();
            assert_eq!(actions[0]["edit"]["changes"][&raw][0]["newText"], "use");
            editor.request("workspace/executeCommand", actions[1]["command"].clone());
            assert!(editor.diagnostics().is_empty());
            let written = fs::read_to_string(root.join(".proserunner/ignores.toml")).unwrap();
            assert!(written.contains("pages/[slug]|{a}.md"), "{written}");

            editor.notify("textDocument/didClose", json!({"textDocument": document}));
            let shown = editor.hear("textDocument/publishDiagnostics");
            assert_eq!(shown["uri"], raw);
        });
    }

    #[test]
    fn a_notification_it_cant_read_is_logged() {
        Editor::with("schema = 1\n", |editor, _| {
            editor.notify("textDocument/didOpen", json!({}));
            let logged = editor.hear("window/logMessage");
            let message = logged["message"].as_str().unwrap();
            assert!(message.contains("textDocument/didOpen"), "{message}");
        });
    }

    #[test]
    fn folders_can_come_as_a_root_or_later() {
        let bare = |root: &Path| {
            fs::remove_dir_all(root.join(ctx::PROJECT_DIR)).unwrap();
            fs::write(root.join(walk::IGNORE_FILE), "drafts/\n").unwrap();
        };
        let start = |root: &Path| {
            bare(root);
            json!({"capabilities": {}, "rootUri": uri(root, "")})
        };
        Editor::started_in("drafts", start, "schema = 1\n", |editor, root| {
            editor.open(&uri(root, "drafts/a.md"), "markdown", "We utilize it.\n");
            assert!(editor.diagnostics().is_empty());
        });

        let start = |root: &Path| {
            bare(root);
            json!({"capabilities": {}})
        };
        Editor::started_in("drafts", start, "schema = 1\n", |editor, root| {
            editor.open(&uri(root, "drafts/a.md"), "markdown", "We utilize it.\n");
            assert_eq!(editor.diagnostics().len(), 1);
            let folder = json!([{"uri": uri(root, ""), "name": "a folder"}]);
            let changed = |added: &Value, removed: &Value| {
                let event = json!({"added": added, "removed": removed});
                editor.notify(
                    "workspace/didChangeWorkspaceFolders",
                    json!({"event": event}),
                );
                editor.diagnostics().len()
            };
            assert_eq!(changed(&folder, &json!([])), 0);
            assert_eq!(changed(&json!([]), &folder), 1);
        });
    }

    #[test]
    fn a_warning_that_comes_back_is_shown_again() {
        let config = "schema = 1\nrules = [\"default\", { path = \".proserunner/rules\", prefix = \"mine\" }]\n";
        Editor::with(config, |editor, root| {
            let rules = root.join(".proserunner/rules");
            fs::create_dir_all(&rules).unwrap();
            let write = |rule: &str| fs::write(rules.join("x.toml"), rule).unwrap();
            // The warnings in what comes until the response to a request.
            let warnings = |editor: &mut Editor| {
                editor.notify("workspace/didChangeWatchedFiles", json!({"changes": []}));
                editor.diagnostics();
                editor.next += 1;
                let id = RequestId::from(editor.next);
                let request = Request::new(id, "none".into(), Value::Null);
                editor.connection.sender.send(request.into()).unwrap();
                iter::from_fn(|| match editor.receive() {
                    Message::Response(_) => None,
                    message => Some(message),
                })
                .filter(
                    |m| matches!(m, Message::Notification(n) if n.method == "window/showMessage"),
                )
                .count()
            };
            let (good, bad) = (
                "schema = 1\nmessage = \"No.\"\nwords = [\"foo\"]\n",
                "schema = 1\nwords = 1\n",
            );
            write(good);
            editor.open(&uri(root, "a.md"), "markdown", "Ok.\n");
            editor.diagnostics();
            write(bad);
            assert_eq!(warnings(editor), 1);
            assert_eq!(warnings(editor), 0);
            write(good);
            assert_eq!(warnings(editor), 0);
            write(bad);
            assert_eq!(warnings(editor), 1);
        });
    }
}
