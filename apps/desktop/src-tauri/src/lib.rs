//! The lv-notes desktop shell: Tauri commands over a [`Session`].
//!
//! The web UI talks to the core only through these commands, which is the
//! in-process form of the client protocol: the editor sends whole native
//! MyST trees with the version they were based on, and the core turns them
//! into ops. After every accepted change the app emits `project-changed`
//! with the new version and the documents it touched.

mod session;

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use lv_core::ids::{DocumentId, Version};
use lv_core::op::DocKind;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::{AppHandle, Emitter, Manager, Runtime, State};

pub use session::{
    BacklinkInfo, BlockInfo, Change, DocumentSummary, Error, Exported, FolderFormat, Identity, Imported, LoadedDocument, Located, RegistryEntry, ProjectInfo, Saved, SearchResults, Session,
};

/// Per-user settings, kept as JSON in the app's config directory.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Settings {
    identity: Identity,
    /// The project to reopen at launch; none once it is closed.
    #[serde(default)]
    last_project: Option<PathBuf>,
    /// Projects opened before, latest first.
    #[serde(default)]
    recent_projects: Vec<RecentProject>,
}

/// A project opened before, for the project menu and the welcome screen.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct RecentProject {
    path: PathBuf,
    name: String,
}

const MAX_RECENT: usize = 10;

impl Settings {
    fn load(path: &Path) -> Settings {
        std::fs::read_to_string(path).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_else(|| {
            let name = std::env::var("USER").unwrap_or_else(|_| "Me".into());
            Settings { identity: Identity::new(name), last_project: None, recent_projects: Vec::new() }
        })
    }

    fn save(&self, path: &Path) {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(path, serde_json::to_string_pretty(self).expect("serializes"));
    }
}

struct App {
    session: Mutex<Option<Session>>,
    settings: Mutex<Settings>,
    settings_path: PathBuf,
}

impl App {
    fn remember(&self, info: &ProjectInfo) {
        let mut settings = self.settings.lock().expect("settings lock");
        settings.last_project = Some(info.path.clone());
        settings.recent_projects.retain(|r| r.path != info.path);
        settings.recent_projects.insert(0, RecentProject { path: info.path.clone(), name: info.name.clone() });
        settings.recent_projects.truncate(MAX_RECENT);
        settings.save(&self.settings_path);
    }

    fn identity(&self) -> Identity {
        self.settings.lock().expect("settings lock").identity.clone()
    }

    /// Runs `f` on the open session.
    fn with<T>(&self, f: impl FnOnce(&mut Session) -> session::Result<T>) -> Result<T, CommandError> {
        let mut guard = self.session.lock().expect("session lock");
        let session = guard.as_mut().ok_or_else(|| CommandError::new("NO_PROJECT", "no project is open"))?;
        f(session).map_err(CommandError::from)
    }
}

/// What the UI receives when a command fails.
#[derive(Debug, Serialize)]
struct CommandError {
    code: String,
    message: String,
}

impl CommandError {
    fn new(code: &str, message: impl Into<String>) -> CommandError {
        CommandError { code: code.into(), message: message.into() }
    }
}

impl From<Error> for CommandError {
    fn from(e: Error) -> CommandError {
        CommandError { code: e.code(), message: e.to_string() }
    }
}

type Reply<T> = Result<T, CommandError>;

fn changed<R: Runtime>(app: &AppHandle<R>, change: &Change) {
    let _ = app.emit("project-changed", change);
}

fn start(state: &App, session: Session) -> Reply<ProjectInfo> {
    let info = session.info().map_err(CommandError::from)?;
    state.remember(&info);
    *state.session.lock().expect("session lock") = Some(session);
    Ok(info)
}

// Opening a project runs off the main thread (`async`): the first time one is
// in Documents or Desktop, macOS asks for access and blocks until the answer,
// which would freeze the window.
#[tauri::command(async)]
fn create_project(state: State<App>, path: PathBuf, name: String) -> Reply<ProjectInfo> {
    let session = Session::create(&path, &name, &state.identity())?;
    start(&state, session)
}

#[tauri::command(async)]
fn open_project(state: State<App>, path: PathBuf) -> Reply<ProjectInfo> {
    let session = Session::open(&path, &state.identity())?;
    start(&state, session)
}

/// Reopens the project that was open when the app last quit, if any.
#[tauri::command(async)]
fn open_last_project(state: State<App>) -> Reply<Option<ProjectInfo>> {
    let last = state.settings.lock().expect("settings lock").last_project.clone();
    let Some(path) = last else { return Ok(None) };
    let session = Session::open(&path, &state.identity())?;
    start(&state, session).map(Some)
}

/// Closes the open project, so the next launch starts without one.
#[tauri::command]
fn close_project(state: State<App>) {
    *state.session.lock().expect("session lock") = None;
    let mut settings = state.settings.lock().expect("settings lock");
    settings.last_project = None;
    settings.save(&state.settings_path);
}

/// Projects opened before whose files are still there, latest first.
#[tauri::command]
fn recent_projects(state: State<App>) -> Vec<RecentProject> {
    let recent = state.settings.lock().expect("settings lock").recent_projects.clone();
    recent.into_iter().filter(|r| r.path.exists()).collect()
}

#[tauri::command]
fn project_info(state: State<App>) -> Reply<ProjectInfo> {
    state.with(|s| s.info())
}

#[derive(Serialize)]
struct Created {
    doc: DocumentId,
    info: ProjectInfo,
}

#[tauri::command]
fn create_document<R: Runtime>(app: AppHandle<R>, state: State<App>, title: String) -> Reply<Created> {
    state.with(|s| {
        let (doc, change) = s.create_document(&title, DocKind::note())?;
        changed(&app, &change);
        Ok(Created { doc, info: s.info()? })
    })
}

#[tauri::command]
fn load_document(state: State<App>, doc: DocumentId) -> Reply<LoadedDocument> {
    state.with(|s| s.load_document(doc))
}

#[tauri::command]
fn save_document<R: Runtime>(app: AppHandle<R>, state: State<App>, doc: DocumentId, base: Version, myst: Value) -> Reply<Saved> {
    state.with(|s| {
        let (saved, change) = s.save_document(doc, base, myst)?;
        if let Some(change) = change {
            changed(&app, &change);
        }
        Ok(saved)
    })
}

#[tauri::command]
fn rename_document<R: Runtime>(app: AppHandle<R>, state: State<App>, doc: DocumentId, title: String) -> Reply<ProjectInfo> {
    state.with(|s| {
        changed(&app, &s.rename_document(doc, &title)?);
        s.info()
    })
}

#[tauri::command]
fn delete_document<R: Runtime>(app: AppHandle<R>, state: State<App>, doc: DocumentId) -> Reply<ProjectInfo> {
    state.with(|s| {
        changed(&app, &s.delete_document(doc)?);
        s.info()
    })
}

/// Links pointing into `doc`, for its backlinks panel.
#[tauri::command]
fn backlinks(state: State<App>, doc: DocumentId) -> Reply<Vec<BacklinkInfo>> {
    state.with(|s| s.backlinks(doc))
}

/// Blocks matching `text`, for the link picker.
#[tauri::command]
fn search_blocks(state: State<App>, text: String, limit: Option<usize>) -> Reply<Vec<BlockInfo>> {
    state.with(|s| s.search_blocks(&text, limit.unwrap_or(20)))
}

/// The search screen's results for `text`.
#[tauri::command]
fn search(state: State<App>, text: String, limit: Option<usize>) -> Reply<SearchResults> {
    state.with(|s| s.search(&text, limit.unwrap_or(200)))
}

/// Where a link target (`doc_…`, `node_…`) is now, or null.
#[tauri::command]
fn locate(state: State<App>, target: String) -> Reply<Option<Located>> {
    state.with(|s| Ok(s.locate(&target)))
}

/// Writes every note as Markdown into a new folder inside `dir`.
#[tauri::command]
fn export_project(state: State<App>, dir: PathBuf, format: FolderFormat) -> Reply<Exported> {
    state.with(|s| s.export_project(&dir, format))
}

/// Imports a Jupyter Book, Obsidian vault or Notion export in `dir` as new notes.
#[tauri::command]
fn import_folder<R: Runtime>(app: AppHandle<R>, state: State<App>, dir: PathBuf, format: FolderFormat) -> Reply<ImportedFolder> {
    state.with(|s| {
        let (imported, change) = s.import_folder(&dir, format)?;
        changed(&app, &change);
        Ok(ImportedFolder { imported, info: s.info()? })
    })
}

#[derive(Serialize)]
struct ImportedFolder {
    #[serde(flatten)]
    imported: Imported,
    info: ProjectInfo,
}

/// Writes one note as Markdown to `path`.
#[tauri::command]
fn export_document(state: State<App>, doc: DocumentId, path: PathBuf) -> Reply<Exported> {
    state.with(|s| s.export_document(doc, &path))
}

/// The project's vocabulary: document kinds, block kinds, relations.
#[tauri::command]
fn registry(state: State<App>) -> Reply<Vec<RegistryEntry>> {
    state.with(|s| Ok(s.registry()))
}

impl App {
    fn new(config_dir: &Path) -> App {
        let settings_path = config_dir.join("settings.json");
        let settings = Settings::load(&settings_path);
        settings.save(&settings_path);
        App { session: Mutex::new(None), settings: Mutex::new(settings), settings_path }
    }
}

fn commands<R: Runtime>(builder: tauri::Builder<R>) -> tauri::Builder<R> {
    builder.plugin(tauri_plugin_dialog::init()).plugin(tauri_plugin_opener::init()).invoke_handler(tauri::generate_handler![
        create_project,
        open_project,
        open_last_project,
        close_project,
        recent_projects,
        project_info,
        create_document,
        load_document,
        save_document,
        rename_document,
        delete_document,
        backlinks,
        search_blocks,
        search,
        locate,
        export_project,
        export_document,
        import_folder,
        registry,
    ])
}

/// The app with its settings in the platform's config directory.
pub fn app<R: Runtime>(builder: tauri::Builder<R>) -> tauri::Builder<R> {
    commands(builder).setup(|app| {
        let dir = app.path().app_config_dir()?;
        app.manage(App::new(&dir));
        Ok(())
    })
}

/// The app with its settings in `config_dir`, for tests.
pub fn app_in<R: Runtime>(builder: tauri::Builder<R>, config_dir: &Path) -> tauri::Builder<R> {
    commands(builder).manage(App::new(config_dir))
}

/// The platform's default menu with the project commands at the top of File.
/// Choosing one emits `menu` with its ID; the UI does the work, because it
/// has to save the open note first.
fn menu<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<Menu<R>> {
    let menu = Menu::default(app)?;
    let new = MenuItem::with_id(app, "new-project", "New Project…", true, Some("CmdOrCtrl+Shift+N"))?;
    let open = MenuItem::with_id(app, "open-project", "Open Project…", true, Some("CmdOrCtrl+O"))?;
    let close = MenuItem::with_id(app, "close-project", "Close Project", true, Some("CmdOrCtrl+Shift+W"))?;
    let separator = PredefinedMenuItem::separator(app)?;
    for item in menu.items()? {
        if let Some(file) = item.as_submenu().filter(|s| s.text().is_ok_and(|t| t == "File")) {
            file.insert_items(&[&new, &open, &close, &separator], 0)?;
        }
    }
    Ok(menu)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // The updater reads `plugins.updater` from the bundled config, so it is
    // registered here rather than in `commands`, which tests build without it.
    let builder = tauri::Builder::default().plugin(tauri_plugin_updater::Builder::new().build()).plugin(tauri_plugin_process::init());
    let builder = builder.menu(menu).on_menu_event(|app, event| {
        let _ = app.emit("menu", event.id().as_ref());
    });
    app(builder)
        .run(tauri::generate_context!())
        .expect("error while running lv-notes");
}
