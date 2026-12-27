//! An open project: its file, sequencer and the local person's grant.
//!
//! This is the app's side of the client protocol. Every change goes through
//! [`Session::submit`], which stamps the ops with the person, grant and base
//! and hands them to the sequencer; nothing writes the store directly. It has
//! no Tauri types, so it is tested with plain `cargo test`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use lv_core::convert::{
    Flavor, ImportError, MaterializeError, enclosing_block, import_document, materialize, plain_text, update_document,
};
use lv_core::ids::{DocumentId, NodeId, OpId, PersonId, ProjectId, Version};
use lv_core::myst::Node;
use lv_core::op::{DocKind, Op, OpBody, Parent, Relation, Sequenced, Timestamp};
use lv_core::principal::{Grant, GrantScope, Principal};
use lv_core::refusal::{Refusal, RefusalCode};
use lv_core::schema::{self, KindEntry, Namespace};
use lv_core::sequencer::{LoadError, Sequencer, SubmitError};
use lv_core::state::ProjectState;
use lv_core::store::{Store, StoreError};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The person using this app, the same across projects.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Identity {
    pub person: PersonId,
    pub name: String,
}

impl Identity {
    pub fn new(name: impl Into<String>) -> Identity {
        Identity { person: PersonId::new(), name: name.into() }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Load(#[from] LoadError),
    #[error(transparent)]
    Import(#[from] ImportError),
    #[error(transparent)]
    Materialize(#[from] MaterializeError),
    /// The editor sent something that is not a MyST tree.
    #[error("not a MyST document: {0}")]
    BadTree(String),
    /// The document changed after the version the editor based its edit on.
    #[error("{doc} changed at {changed}, after base {base}; reload it")]
    StaleBase { doc: DocumentId, base: Version, changed: Version },
    /// Writing an export failed.
    #[error("{0}: {1}")]
    Io(PathBuf, std::io::Error),
    /// The system won't let the app use the project's file or its folder.
    #[error("no access to {}. If macOS asked to let lv-notes use that folder, allow it in System Settings › Privacy & Security › Files & Folders, or choose another folder", .0.display())]
    NoAccess(PathBuf),
    /// Something the app can't do (yet), like exporting to Notion.
    #[error("{0}")]
    Unsupported(&'static str),
}

impl Error {
    /// A stable code for the UI, like refusal codes for agents.
    pub fn code(&self) -> String {
        match self {
            Error::Refused(r) => serde_json::to_value(r.code).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default(),
            Error::Store(_) | Error::Load(_) => "STORE".into(),
            Error::Import(_) | Error::Materialize(_) | Error::BadTree(_) => "INVALID_DOCUMENT".into(),
            Error::StaleBase { .. } => "STALE_BASE".into(),
            Error::Io(..) => "IO".into(),
            Error::NoAccess(_) => "NO_ACCESS".into(),
            Error::Unsupported(_) => "UNSUPPORTED".into(),
        }
    }
}

impl From<SubmitError<StoreError>> for Error {
    fn from(e: SubmitError<StoreError>) -> Error {
        match e {
            SubmitError::Refused(r) => Error::Refused(r),
            SubmitError::Log(e) => Error::Store(e),
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct DocumentSummary {
    pub id: DocumentId,
    pub kind: DocKind,
    pub title: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ProjectInfo {
    pub path: PathBuf,
    pub name: String,
    pub version: Version,
    /// Live documents, oldest first.
    pub documents: Vec<DocumentSummary>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct LoadedDocument {
    pub doc: DocumentId,
    pub title: String,
    pub version: Version,
    /// The document as native MyST (with node IDs).
    pub myst: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Saved {
    pub version: Version,
    pub ops: usize,
    /// `(old, new)` node IDs the editor should rename.
    pub renamed: Vec<(NodeId, NodeId)>,
}

/// A link into an open document, for its backlinks panel.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct BacklinkInfo {
    /// The link node, and the document and title it sits in.
    pub source: NodeId,
    pub source_doc: DocumentId,
    pub source_title: String,
    /// The block it points at, or `None` for a link to the whole document.
    pub target: Option<NodeId>,
    pub relation: Option<Relation>,
    /// The text of the block the link sits in.
    pub context: String,
}

/// A block, with where it lives and its text: a search hit or a link target.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct BlockInfo {
    pub node: NodeId,
    pub doc: DocumentId,
    pub title: String,
    /// The MyST type (`paragraph`, `heading`, ...).
    pub kind: String,
    pub text: String,
}

/// What the search screen shows for a query.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SearchResults {
    /// Notes whose title matches.
    pub documents: Vec<DocumentSummary>,
    /// Matching blocks, best first.
    pub blocks: Vec<BlockInfo>,
    /// Whether more blocks matched than were returned.
    pub more: bool,
}

/// One entry of the project's registry, for UIs.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RegistryEntry {
    pub namespace: Namespace,
    pub name: String,
    #[serde(flatten)]
    pub entry: KindEntry,
}

/// Where a link target (`doc_…` or `node_…`) is now.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Located {
    pub doc: DocumentId,
    pub title: String,
    /// Set when the target is a block.
    pub block: Option<BlockInfo>,
}

/// A folder format for import and export.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FolderFormat {
    /// A Jupyter Book 2 (mystmd) project.
    Book,
    /// An Obsidian vault.
    Obsidian,
    /// A Notion export (Markdown & CSV, unzipped). Import only.
    Notion,
}

/// What a folder import brought in.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Imported {
    pub notes: usize,
    /// The first note, to open.
    pub first: Option<DocumentId>,
    /// Files left out (notebooks and Notion database tables, for now),
    /// relative to the folder.
    pub skipped: Vec<String>,
    /// Links to notes or blocks that aren't in the folder.
    pub unresolved: usize,
}

/// Files an import reads: Markdown, notebooks and CSV (to report them;
/// a Notion database's header also names its pages' properties) and
/// `myst.yml`. Hidden folders (`.obsidian`, `.git`), build output and
/// anything over 5 MB are left out.
fn read_folder(dir: &Path) -> Result<Vec<lv_core::import::SourceFile>> {
    const MAX_BYTES: u64 = 5 * 1024 * 1024;
    let mut files = Vec::new();
    let mut stack = vec![dir.to_owned()];
    while let Some(folder) = stack.pop() {
        let entries = std::fs::read_dir(&folder).map_err(|e| Error::Io(folder.clone(), e))?;
        for entry in entries {
            let entry = entry.map_err(|e| Error::Io(folder.clone(), e))?;
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || matches!(name.as_str(), "_build" | "node_modules") {
                continue;
            }
            let meta = entry.metadata().map_err(|e| Error::Io(path.clone(), e))?;
            if meta.is_dir() {
                stack.push(path);
                continue;
            }
            let wanted = name.ends_with(".md") || name.ends_with(".markdown") || name.ends_with(".ipynb") || name.ends_with(".csv") || (name == "myst.yml" && folder == dir);
            if !wanted || meta.len() > MAX_BYTES {
                continue;
            }
            let relative = path.strip_prefix(dir).expect("inside").to_string_lossy().replace('\\', "/");
            let text = if name.ends_with(".ipynb") { String::new() } else { std::fs::read_to_string(&path).map_err(|e| Error::Io(path.clone(), e))? };
            files.push(lv_core::import::SourceFile { path: relative, text });
        }
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}

/// Where an export went.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Exported {
    /// The folder (whole project) or file (one note) written.
    pub path: PathBuf,
    /// How many notes it holds.
    pub files: usize,
}

/// What a submit changed, for listeners (other editors, later the agent).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Change {
    pub version: Version,
    pub documents: Vec<DocumentId>,
}

/// `e` as [`Error::NoAccess`] if SQLite couldn't open a file for it.
fn no_access(path: &Path, e: Error) -> Error {
    match &e {
        Error::Store(store) if store.is_no_access() => Error::NoAccess(path.to_owned()),
        _ => e,
    }
}

pub struct Session {
    path: PathBuf,
    store: Store,
    seq: Sequencer,
    grant: Grant,
    /// When each document's content last changed in this session. Documents
    /// not listed have not changed since the project was opened.
    content_changed: HashMap<DocumentId, Version>,
}

impl Session {
    /// Creates a project file at `path`, owned by `me`.
    ///
    /// SQLite keeps files next to the project, so this can fail after the
    /// project file is made, e.g. when macOS denies the app the folder. The
    /// unfinished file is then removed, or it would block the next attempt.
    pub fn create(path: &Path, name: &str, me: &Identity) -> Result<Session> {
        let created = Store::create(path, ProjectId::new(), name).map_err(Error::from).and_then(|store| Session::start(path, store, me));
        created.map_err(|e| {
            if matches!(e, Error::Store(StoreError::AlreadyExists(_))) {
                return e;
            }
            let _ = std::fs::remove_file(path);
            no_access(path, e)
        })
    }

    /// Opens a project file, registering `me` as an owner if it does not
    /// know them yet (v1 is single-user; sharing will replace this).
    pub fn open(path: &Path, me: &Identity) -> Result<Session> {
        let opened = Store::open(path).map_err(Error::from).and_then(|store| Session::start(path, store, me));
        // For a file that is gone, SQLite's own message is the right one.
        opened.map_err(|e| if path.exists() { no_access(path, e) } else { e })
    }

    fn start(path: &Path, mut store: Store, me: &Identity) -> Result<Session> {
        let holder = Principal::Person { person: me.person };
        if !store.has_person(me.person)? {
            store.add_person(me.person, &me.name)?;
        }
        let grant = match store.grants_held_by(holder)?.into_iter().find(|g| g.scope == GrantScope::Owner) {
            Some(grant) => grant,
            None => {
                let grant = Grant::new(holder, GrantScope::Owner);
                store.add_grant(&grant)?;
                grant
            }
        };
        let seq = Sequencer::load(&mut store)?;
        let mut session = Session { path: path.to_owned(), store, seq, grant, content_changed: HashMap::new() };
        // New projects, and projects from before the registry, get the
        // built-in vocabulary (and what their content already uses) once.
        let vocabulary = schema::bootstrap(session.state());
        if !vocabulary.is_empty() {
            session.submit(vocabulary)?;
        }
        Ok(session)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn state(&self) -> &ProjectState {
        self.seq.state()
    }

    pub fn info(&self) -> Result<ProjectInfo> {
        let mut documents: Vec<_> = self
            .state()
            .documents()
            .filter(|(_, d)| !d.deleted)
            .map(|(id, d)| (d.created, DocumentSummary { id, kind: d.kind.clone(), title: d.title.clone() }))
            .collect();
        documents.sort_by_key(|(created, _)| *created);
        Ok(ProjectInfo {
            path: self.path.clone(),
            name: self.store.project_name()?,
            version: self.seq.head(),
            documents: documents.into_iter().map(|(_, d)| d).collect(),
        })
    }

    /// Creates a document holding one empty paragraph.
    pub fn create_document(&mut self, title: &str, kind: DocKind) -> Result<(DocumentId, Change)> {
        let doc = DocumentId::new();
        let root: Node = serde_json::from_value(json!({
            "type": "root",
            "children": [{ "type": "paragraph", "children": [] }]
        }))
        .expect("a valid MyST root");
        let change = self.submit(import_document(doc, kind, title, &root)?)?;
        Ok((doc, change))
    }

    /// Imports a MyST AST as a new document.
    pub fn import_document(&mut self, title: &str, kind: DocKind, root: &Node) -> Result<(DocumentId, Change)> {
        let doc = DocumentId::new();
        let ops = import_document(doc, kind, title, root)?;
        // Import is lenient: kinds the project doesn't know yet are declared
        // provisional, for review, rather than refused.
        let mut batch = schema::declare_unknown(self.state(), &ops);
        batch.extend(ops);
        let change = self.submit(batch)?;
        Ok((doc, change))
    }

    pub fn load_document(&self, doc: DocumentId) -> Result<LoadedDocument> {
        let title = self
            .state()
            .document(doc)
            .ok_or_else(|| Refusal::new(RefusalCode::UnknownDocument, format!("{doc} does not exist")))?
            .title
            .clone();
        let root = materialize(self.state(), doc, Flavor::Native)?;
        Ok(LoadedDocument { doc, title, version: self.seq.head(), myst: serde_json::to_value(root).expect("serializes") })
    }

    /// Saves an edited native-MyST tree over `doc`. `base` is the version
    /// the editor loaded or last saved; if the document's content changed
    /// after it, the save is refused rather than undoing that change.
    pub fn save_document(&mut self, doc: DocumentId, base: Version, myst: Value) -> Result<(Saved, Option<Change>)> {
        if let Some(&changed) = self.content_changed.get(&doc)
            && changed > base
        {
            return Err(Error::StaleBase { doc, base, changed });
        }
        let root: Node = serde_json::from_value(myst).map_err(|e| Error::BadTree(e.to_string()))?;
        let update = update_document(self.state(), doc, &root)?;
        let ops = update.ops.len();
        let change = if ops == 0 { None } else { Some(self.submit(update.ops)?) };
        Ok((Saved { version: self.seq.head(), ops, renamed: update.renamed }, change))
    }

    /// Links, references and citations pointing into `doc` (at it, or at
    /// one of its blocks), from any live document including itself.
    pub fn backlinks(&self, doc: DocumentId) -> Result<Vec<BacklinkInfo>> {
        let state = self.state();
        Ok(self
            .store
            .document_backlinks(doc)?
            .into_iter()
            .map(|b| BacklinkInfo {
                source: b.source,
                source_doc: b.source_doc,
                source_title: state.document(b.source_doc).map(|d| d.title.clone()).unwrap_or_default(),
                target: b.target,
                relation: b.relation,
                context: enclosing_block(state, b.source).map(|block| plain_text(state, block)).unwrap_or_default(),
            })
            .collect())
    }

    /// Blocks whose text matches every word of `text` (as prefixes), best
    /// first, at most `limit`.
    pub fn search_blocks(&self, text: &str, limit: usize) -> Result<Vec<BlockInfo>> {
        let blocks = self.store.search_blocks(self.state(), text)?;
        Ok(blocks.into_iter().filter_map(|b| self.block_info(b)).take(limit).collect())
    }

    /// The search screen: notes whose title has every word of `text` (as
    /// prefixes), then matching blocks, at most `limit` of each.
    pub fn search(&self, text: &str, limit: usize) -> Result<SearchResults> {
        let words: Vec<String> = text
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .map(str::to_lowercase)
            .collect();
        let mut documents: Vec<DocumentSummary> = self
            .state()
            .documents()
            .filter(|(_, d)| !d.deleted && !words.is_empty())
            .filter(|(_, d)| {
                let title = d.title.to_lowercase();
                let tokens: Vec<&str> = title.split(|c: char| !c.is_alphanumeric()).collect();
                words.iter().all(|w| tokens.iter().any(|t| t.starts_with(w.as_str())))
            })
            .map(|(id, d)| DocumentSummary { id, kind: d.kind.clone(), title: d.title.clone() })
            .collect();
        documents.sort_by_key(|d| d.title.to_lowercase());
        documents.truncate(limit);
        let all = self.store.search_blocks(self.state(), text)?;
        let blocks: Vec<BlockInfo> = all.iter().filter_map(|&b| self.block_info(b)).take(limit).collect();
        let more = all.len() > blocks.len();
        Ok(SearchResults { documents, blocks, more })
    }

    fn block_info(&self, node: NodeId) -> Option<BlockInfo> {
        let state = self.state();
        let n = state.node(node).filter(|n| !n.deleted)?;
        let doc = state.document(n.document).filter(|d| !d.deleted)?;
        if n.content.node_type == "root" {
            return None;
        }
        Some(BlockInfo {
            node,
            doc: n.document,
            title: doc.title.clone(),
            kind: n.content.node_type.clone(),
            text: plain_text(state, node),
        })
    }

    /// Where the target of a link (`doc_…` or `node_…`) is now; `None` if it
    /// is not an ID, or names something deleted or unknown.
    pub fn locate(&self, target: &str) -> Option<Located> {
        if let Ok(doc) = target.parse::<DocumentId>() {
            let d = self.state().document(doc).filter(|d| !d.deleted)?;
            return Some(Located { doc, title: d.title.clone(), block: None });
        }
        let block = self.block_info(target.parse::<NodeId>().ok()?)?;
        Some(Located { doc: block.doc, title: block.title.clone(), block: Some(block) })
    }

    /// The project's vocabulary, by namespace then name.
    pub fn registry(&self) -> Vec<RegistryEntry> {
        self.state()
            .registry()
            .entries()
            .map(|(namespace, name, entry)| RegistryEntry { namespace, name: name.to_owned(), entry: entry.clone() })
            .collect()
    }

    /// Writes every live document into a new folder inside `dir`, named
    /// after the project (`-2`, `-3`, ... if taken), so an export never
    /// overwrites anything: a Jupyter Book 2 project (MyST Markdown and
    /// `myst.yml`), or an Obsidian vault.
    pub fn export_project(&self, dir: &Path, format: FolderFormat) -> Result<Exported> {
        let name = self.store.project_name()?;
        let (base, files) = match format {
            FolderFormat::Book => (lv_core::export::slug(&name), lv_core::export::jupyter_book(self.state(), &name)),
            FolderFormat::Obsidian => (lv_core::export::obsidian_name(&name), lv_core::export::obsidian_vault(self.state())),
            FolderFormat::Notion => return Err(Error::Unsupported("Notion is an import format only")),
        };
        let mut folder = dir.join(&base);
        let mut n = 2;
        while folder.exists() {
            folder = dir.join(format!("{base}-{n}"));
            n += 1;
        }
        std::fs::create_dir_all(&folder).map_err(|e| Error::Io(folder.clone(), e))?;
        for file in &files {
            let path = folder.join(&file.name);
            std::fs::write(&path, &file.markdown).map_err(|e| Error::Io(path, e))?;
        }
        let notes = files.iter().filter(|f| f.doc.is_some()).count();
        Ok(Exported { path: folder, files: notes })
    }

    /// Imports a Jupyter Book, an Obsidian vault or a Notion export in `dir`
    /// as new notes,
    /// in one batch: all of it or none.
    pub fn import_folder(&mut self, dir: &Path, format: FolderFormat) -> Result<(Imported, Change)> {
        let files = read_folder(dir)?;
        let format = match format {
            FolderFormat::Book => lv_core::import::FolderFormat::Book,
            FolderFormat::Obsidian => lv_core::import::FolderFormat::Obsidian,
            FolderFormat::Notion => lv_core::import::FolderFormat::Notion,
        };
        let import = lv_core::import::import_folder(self.state(), format, &files)?;
        let first = import.notes.first().map(|n| n.doc);
        let notes = import.notes.len();
        let change = self.submit(import.ops)?;
        Ok((Imported { notes, first, skipped: import.skipped, unresolved: import.unresolved }, change))
    }

    /// Writes `doc` as MyST Markdown to `path` (the save dialog has already
    /// asked before replacing a file).
    pub fn export_document(&self, doc: DocumentId, path: &Path) -> Result<Exported> {
        let file = lv_core::export::document_markdown(self.state(), doc)
            .ok_or_else(|| Refusal::new(RefusalCode::UnknownDocument, format!("{doc} does not exist")))?;
        std::fs::write(path, file.markdown).map_err(|e| Error::Io(path.to_owned(), e))?;
        Ok(Exported { path: path.to_owned(), files: 1 })
    }

    pub fn rename_document(&mut self, doc: DocumentId, title: &str) -> Result<Change> {
        self.submit(vec![OpBody::SetDocumentTitle { doc, title: title.to_owned() }])
    }

    pub fn delete_document(&mut self, doc: DocumentId) -> Result<Change> {
        self.submit(vec![OpBody::DeleteDocument { doc }])
    }

    /// Stamps `bodies` as the local person's ops against the head, and
    /// submits them as one batch.
    pub fn submit(&mut self, bodies: Vec<OpBody>) -> Result<Change> {
        let base = self.seq.head();
        let batch = bodies
            .into_iter()
            .map(|body| Op {
                id: OpId::new(),
                project: self.seq.project(),
                principal: self.grant.holder,
                grant: self.grant.id,
                base,
                change_set: None,
                created_at: Timestamp::now(),
                body,
            })
            .collect();
        let before = self.seq.state().clone();
        let accepted = self.seq.submit(&mut self.store, batch)?;
        let version = self.seq.head();
        let documents = touched_documents(&before, self.seq.state(), &accepted);
        for &doc in &documents {
            self.content_changed.insert(doc, version);
        }
        let mut documents: Vec<_> = documents.into_iter().collect();
        documents.sort();
        Ok(Change { version, documents })
    }
}

/// Documents whose content (or existence) `ops` changed, looking at where
/// the nodes they address were before and after.
fn touched_documents(before: &ProjectState, after: &ProjectState, ops: &[Sequenced]) -> HashSet<DocumentId> {
    let mut docs = HashSet::new();
    let node_docs = |id: NodeId| [before.node(id), after.node(id)].into_iter().flatten().map(|n| n.document);
    let mut bodies: Vec<&OpBody> = ops.iter().filter(|s| s.op.change_set.is_none()).map(|s| &s.op.body).collect();
    while let Some(body) = bodies.pop() {
        match body {
            OpBody::CreateDocument { doc, .. } | OpBody::DeleteDocument { doc } => {
                docs.insert(*doc);
            }
            OpBody::SetDocumentTitle { .. }
            | OpBody::OpenChangeSet { .. }
            | OpBody::RejectChangeSet { .. }
            | OpBody::DeclareKind { .. }
            | OpBody::UpdateKind { .. } => {}
            // Renames and merges rewrite `kind` / `relation` on every use.
            OpBody::RenameKind { namespace, from, .. } | OpBody::MergeKind { namespace, from, .. } => {
                let (_, nodes) = before.kind_uses(*namespace, from);
                docs.extend(nodes.into_iter().flat_map(node_docs));
            }
            OpBody::InsertNode { node, parent, .. } | OpBody::MoveNode { node, parent, .. } => {
                match parent {
                    Parent::DocumentRoot(doc) => {
                        docs.insert(*doc);
                    }
                    Parent::Node(p) => docs.extend(node_docs(*p)),
                }
                docs.extend(node_docs(*node));
            }
            OpBody::DeleteNode { node }
            | OpBody::SetAttrs { node, .. }
            | OpBody::EditText { node, .. }
            | OpBody::SetType { node, .. }
            | OpBody::SetRelation { node, .. } => docs.extend(node_docs(*node)),
            OpBody::AcceptChangeSet { change_set } => {
                bodies.extend(before.change_set(*change_set).into_iter().flat_map(|cs| cs.ops.iter().map(|s| &s.op.body)));
            }
        }
    }
    docs
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project() -> (tempfile::TempDir, PathBuf, Identity) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes.lv");
        (dir, path, Identity::new("Ada"))
    }

    #[test]
    fn create_edit_save_and_reopen() {
        let (_dir, path, me) = project();
        let mut s = Session::create(&path, "Thesis", &me).unwrap();
        let (doc, change) = s.create_document("Reading notes", DocKind::note()).unwrap();
        assert_eq!(change.documents, [doc]);

        let mut loaded = s.load_document(doc).unwrap();
        assert_eq!(loaded.myst["type"], "root");
        assert!(loaded.myst["id"].is_string(), "native MyST carries IDs");
        let paragraph = &mut loaded.myst["children"][0];
        assert_eq!(paragraph["type"], "paragraph");
        paragraph["children"] = json!([{ "type": "text", "value": "Slow reading." }]);

        let (saved, change) = s.save_document(doc, loaded.version, loaded.myst.clone()).unwrap();
        assert_eq!((saved.ops, saved.renamed.len()), (1, 0));
        assert_eq!(change.unwrap().documents, [doc]);
        let again = s.save_document(doc, saved.version, loaded.myst.clone()).unwrap();
        assert_eq!((again.0.ops, again.1), (0, None), "saving the same tree is a no-op");
        drop(s);

        let s = Session::open(&path, &me).unwrap();
        assert_eq!(s.load_document(doc).unwrap().myst, loaded.myst);
        let info = s.info().unwrap();
        assert_eq!((info.name.as_str(), info.documents.len()), ("Thesis", 1));
    }

    #[test]
    fn a_failed_create_leaves_nothing_behind() {
        let (_dir, path, me) = project();
        // SQLite can't write its side files, as when macOS denies the folder.
        let blocker = path.with_extension("lv-journal");
        std::fs::create_dir(&blocker).unwrap();
        let err = Session::create(&path, "P", &me).err().unwrap();
        assert_eq!(err.code(), "NO_ACCESS", "{err}");
        assert!(!path.exists());
        std::fs::remove_dir(&blocker).unwrap();
        drop(Session::create(&path, "P", &me).unwrap());

        // But a file that was there before is never touched.
        let before = std::fs::read(&path).unwrap();
        assert_eq!(Session::create(&path, "Q", &me).err().unwrap().code(), "STORE");
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[test]
    fn saves_based_on_an_old_version_of_the_document_are_refused() {
        let (_dir, path, me) = project();
        let mut s = Session::create(&path, "P", &me).unwrap();
        let (doc, _) = s.create_document("A", DocKind::note()).unwrap();
        let (other, _) = s.create_document("B", DocKind::note()).unwrap();
        let mut stale = s.load_document(doc).unwrap();

        // Other documents and titles do not make this one stale.
        let mut b = s.load_document(other).unwrap();
        b.myst["children"][0]["children"] = json!([{ "type": "text", "value": "elsewhere" }]);
        s.save_document(other, b.version, b.myst).unwrap();
        s.rename_document(doc, "A, renamed").unwrap();

        let mut fresh = s.load_document(doc).unwrap();
        fresh.myst["children"][0]["children"] = json!([{ "type": "text", "value": "first" }]);
        s.save_document(doc, stale.version, fresh.myst.clone()).unwrap();

        stale.myst["children"][0]["children"] = json!([{ "type": "text", "value": "second" }]);
        let err = s.save_document(doc, stale.version, stale.myst).unwrap_err();
        assert_eq!(err.code(), "STALE_BASE");
        assert_eq!(s.load_document(doc).unwrap().myst, fresh.myst, "nothing was undone");
    }

    #[test]
    fn reopening_reuses_the_owner_grant() {
        let (_dir, path, me) = project();
        drop(Session::create(&path, "P", &me).unwrap());
        drop(Session::open(&path, &me).unwrap());
        let store = Store::open(&path).unwrap();
        assert_eq!(store.grants_held_by(Principal::Person { person: me.person }).unwrap().len(), 1);

        // Someone else opening the file is registered as a second owner (v1).
        let other = Identity::new("Grace");
        drop(Session::open(&path, &other).unwrap());
        assert_eq!(Store::open(&path).unwrap().grants_held_by(Principal::Person { person: other.person }).unwrap().len(), 1);
    }

    #[test]
    fn refusals_carry_their_code() {
        let (_dir, path, me) = project();
        let mut s = Session::create(&path, "P", &me).unwrap();
        let err = s.rename_document(DocumentId::new(), "x").unwrap_err();
        assert_eq!(err.code(), "UNKNOWN_DOCUMENT");
        let (doc, _) = s.create_document("A", DocKind::note()).unwrap();
        let err = s.save_document(doc, s.seq.head(), json!({ "children": [] })).unwrap_err();
        assert_eq!(err.code(), "INVALID_DOCUMENT");
    }

    #[test]
    fn search_finds_titles_and_blocks_across_runs() {
        let (_dir, path, me) = project();
        let mut s = Session::create(&path, "P", &me).unwrap();
        let (doc, _) = s.create_document("Measure theory", DocKind::note()).unwrap();
        s.create_document("Theory of mind", DocKind::note()).unwrap();
        let mut d = s.load_document(doc).unwrap();
        d.myst["children"] = json!([
            { "type": "paragraph", "id": NodeId::new().to_string(), "children": [
                { "type": "text", "id": NodeId::new().to_string(), "value": "Every measurable set " },
                { "type": "strong", "id": NodeId::new().to_string(), "children": [{ "type": "text", "id": NodeId::new().to_string(), "value": "theorem" }] },
            ] },
            { "type": "paragraph", "id": NodeId::new().to_string(), "children": [{ "type": "text", "id": NodeId::new().to_string(), "value": "A measurable theorem in one run." }] },
            { "type": "paragraph", "id": NodeId::new().to_string(), "children": [{ "type": "text", "id": NodeId::new().to_string(), "value": "Measurable only." }] },
        ]);
        s.save_document(doc, d.version, d.myst).unwrap();
        let d = s.load_document(doc).unwrap();
        let block = |i: usize| -> NodeId { d.myst["children"][i]["id"].as_str().unwrap().parse().unwrap() };

        // Words in different runs of one block still match, after one-run matches.
        let found = s.search("measur theor", 10).unwrap();
        assert_eq!(found.blocks.iter().map(|b| b.node).collect::<Vec<_>>(), [block(1), block(0)]);
        assert!(!found.more);
        assert_eq!(found.documents.iter().map(|d| d.title.as_str()).collect::<Vec<_>>(), ["Measure theory"]);
        assert_eq!(s.search("theory", 10).unwrap().documents.len(), 2);

        let capped = s.search("measurable", 2).unwrap();
        assert_eq!((capped.blocks.len(), capped.more), (2, true));
        let nothing = s.search(" - ", 10).unwrap();
        assert!(nothing.blocks.is_empty() && nothing.documents.is_empty());
    }

    #[test]
    fn links_to_notes_and_blocks_show_as_backlinks() {
        let (_dir, path, me) = project();
        let mut s = Session::create(&path, "P", &me).unwrap();
        let (target, _) = s.create_document("Target", DocKind::note()).unwrap();
        let (source, _) = s.create_document("Source", DocKind::note()).unwrap();
        let mut t = s.load_document(target).unwrap();
        t.myst["children"][0]["children"] = json!([{ "type": "text", "value": "Marginalia are arguments." }]);
        s.save_document(target, t.version, t.myst.clone()).unwrap();
        let block: NodeId = t.myst["children"][0]["id"].as_str().unwrap().parse().unwrap();

        // Find the block by searching, as the link picker does.
        let hits = s.search_blocks("margin argu", 10).unwrap();
        assert_eq!(hits.iter().map(|h| (h.node, h.doc, h.kind.as_str())).collect::<Vec<_>>(), [(block, target, "paragraph")]);
        assert!(s.search_blocks("  ", 10).unwrap().is_empty());
        assert!(s.search_blocks("\"unbalanced", 10).is_ok(), "quotes are escaped");

        let mut src = s.load_document(source).unwrap();
        src.myst["children"][0]["children"] = json!([
            { "type": "text", "value": "See " },
            { "type": "link", "id": NodeId::new().to_string(), "url": target.to_string(), "children": [{ "type": "text", "value": "the note" }] },
            { "type": "text", "value": " and " },
            { "type": "link", "id": NodeId::new().to_string(), "url": block.to_string(), "children": [{ "type": "text", "value": "this claim" }] },
        ]);
        s.save_document(source, src.version, src.myst.clone()).unwrap();
        drop(s);

        let s = Session::open(&path, &me).unwrap();
        let links = s.backlinks(target).unwrap();
        let mut got: Vec<_> = links.iter().map(|b| (b.target, b.source_title.as_str(), b.context.as_str())).collect();
        got.sort();
        assert_eq!(got, [(None, "Source", "See the note and this claim"), (Some(block), "Source", "See the note and this claim")]);
        assert!(s.backlinks(source).unwrap().is_empty());

        assert_eq!(s.locate(&target.to_string()).unwrap().title, "Target");
        let located = s.locate(&block.to_string()).unwrap();
        assert_eq!((located.doc, located.block.unwrap().text.as_str()), (target, "Marginalia are arguments."));
        assert_eq!(s.locate("https://example.org"), None);
        assert_eq!(s.locate(&NodeId::new().to_string()), None);
    }

    #[test]
    fn links_to_a_block_survive_changing_its_type() {
        let (_dir, path, me) = project();
        let mut s = Session::create(&path, "P", &me).unwrap();
        let (doc, _) = s.create_document("A", DocKind::note()).unwrap();
        let mut a = s.load_document(doc).unwrap();
        let block: NodeId = a.myst["children"][0]["id"].as_str().unwrap().parse().unwrap();
        a.myst["children"].as_array_mut().unwrap().push(json!({
            "type": "paragraph", "id": NodeId::new(),
            "children": [{ "type": "link", "id": NodeId::new(), "url": block.to_string(), "children": [] }]
        }));
        let (saved, _) = s.save_document(doc, a.version, a.myst.clone()).unwrap();

        // Paragraph → heading, as the editor's block menu sends it.
        a.myst["children"][0]["type"] = json!("heading");
        a.myst["children"][0]["depth"] = json!(1);
        let (saved, _) = s.save_document(doc, saved.version, a.myst.clone()).unwrap();
        assert_eq!((saved.ops, saved.renamed.len()), (1, 0));
        assert_eq!(s.backlinks(doc).unwrap()[0].target, Some(block));
        assert_eq!(s.locate(&block.to_string()).unwrap().block.unwrap().kind, "heading");
    }

    #[test]
    fn exports_never_overwrite_a_folder() {
        let (dir, path, me) = project();
        let mut s = Session::create(&path, "My Thesis", &me).unwrap();
        let (doc, _) = s.create_document("Reading notes", DocKind::note()).unwrap();
        s.create_document("Reading notes", DocKind::note()).unwrap();

        let first = s.export_project(dir.path(), FolderFormat::Book).unwrap();
        assert_eq!((first.path.file_name().unwrap().to_str(), first.files), (Some("my-thesis"), 2));
        let second = s.export_project(dir.path(), FolderFormat::Book).unwrap();
        assert_eq!(second.path.file_name().unwrap().to_str(), Some("my-thesis-2"));
        let mut names: Vec<_> = std::fs::read_dir(&first.path).unwrap().map(|e| e.unwrap().file_name()).collect();
        names.sort();
        assert_eq!(names, ["myst.yml", "reading-notes-2.md", "reading-notes.md"]);

        let one = dir.path().join("one.md");
        s.export_document(doc, &one).unwrap();
        assert!(std::fs::read_to_string(&one).unwrap().starts_with("---\ntitle: Reading notes\n---"));
        assert_eq!(s.export_document(DocumentId::new(), &one).unwrap_err().code(), "UNKNOWN_DOCUMENT");
        assert_eq!(s.export_document(doc, &dir.path().join("missing/x.md")).unwrap_err().code(), "IO");
    }

    #[test]
    fn projects_get_the_builtin_vocabulary_once() {
        let (_dir, path, me) = project();
        let s = Session::create(&path, "P", &me).unwrap();
        let relations: Vec<_> = s.registry().into_iter().filter(|e| e.namespace == Namespace::Relation).map(|e| e.name).collect();
        assert!(relations.contains(&"supports".to_owned()));
        let head = s.seq.head();
        drop(s);
        let s = Session::open(&path, &me).unwrap();
        assert_eq!(s.seq.head(), head, "nothing new on reopening");
    }

    #[test]
    fn relations_must_be_declared() {
        let (_dir, path, me) = project();
        let mut s = Session::create(&path, "P", &me).unwrap();
        let (doc, _) = s.create_document("A", DocKind::note()).unwrap();
        let mut a = s.load_document(doc).unwrap();
        a.myst["children"][0]["children"] = json!([
            { "type": "link", "id": NodeId::new(), "url": "https://example.org", "relation": "supports", "children": [] }
        ]);
        let (saved, _) = s.save_document(doc, a.version, a.myst.clone()).unwrap();
        a.myst["children"][0]["children"][0]["relation"] = json!("vibes-with");
        let err = s.save_document(doc, saved.version, a.myst.clone()).unwrap_err();
        assert_eq!(err.code(), "UNDECLARED_KIND");

        // Imports declare what they bring, provisionally.
        let root: Node = serde_json::from_value(json!({ "type": "root", "children": [{ "type": "paragraph", "children": [
            { "type": "link", "url": "https://example.org", "relation": "vibes-with", "children": [] }
        ]}]}))
        .unwrap();
        s.import_document("Imported", DocKind::note(), &root).unwrap();
        let entry = s.registry().into_iter().find(|e| e.name == "vibes-with").unwrap();
        assert_eq!(entry.entry.status, schema::KindStatus::Provisional);
    }

    #[test]
    fn folders_round_trip_through_obsidian_and_jupyter_book() {
        let (dir, path, me) = project();
        let mut s = Session::create(&path, "Thesis", &me).unwrap();
        let (a, _) = s.create_document("Claim", DocKind::note()).unwrap();
        let (b, _) = s.create_document("Index", DocKind::note()).unwrap();
        let mut claim = s.load_document(a).unwrap();
        claim.myst["children"][0]["children"] = json!([{ "type": "text", "value": "Slow is smooth." }]);
        let block: NodeId = claim.myst["children"][0]["id"].as_str().unwrap().parse().unwrap();
        s.save_document(a, claim.version, claim.myst).unwrap();
        let mut index = s.load_document(b).unwrap();
        index.myst["children"][0]["children"] = json!([
            { "type": "link", "id": NodeId::new(), "url": block.to_string(), "children": [{ "type": "text", "value": "the claim" }] }
        ]);
        s.save_document(b, index.version, index.myst).unwrap();

        for format in [FolderFormat::Obsidian, FolderFormat::Book] {
            let out = s.export_project(dir.path(), format).unwrap();
            assert_eq!(out.files, 2);
            std::fs::write(out.path.join("notebook.ipynb"), "{}").unwrap();
            std::fs::create_dir_all(out.path.join(".obsidian")).unwrap();
            std::fs::write(out.path.join(".obsidian/hidden.md"), "no").unwrap();

            let other = dir.path().join(format!("copy-{format:?}.lv"));
            let mut t = Session::create(&other, "Copy", &me).unwrap();
            let (imported, change) = t.import_folder(&out.path, format).unwrap();
            assert_eq!((imported.notes, imported.unresolved), (2, 0));
            assert_eq!(imported.skipped, ["notebook.ipynb"]);
            assert_eq!(change.documents.len(), 2);
            // The claim kept its ID, so the copy shows the same backlink.
            let doc = t.locate(&block.to_string()).unwrap().doc;
            assert_eq!(t.backlinks(doc).unwrap()[0].target, Some(block));
        }
    }

    #[test]
    fn imports_a_notion_export() {
        let (dir, path, me) = project();
        let export = dir.path().join("Export");
        let id = "0a1b2c3d4e5f60718293a4b5c6d7e8f9";
        std::fs::create_dir_all(export.join(format!("Books {id}"))).unwrap();
        std::fs::write(export.join(format!("Home {id}.md")), format!("# Home\n\nSee [Books](Books%20{id}.csv) and [Euler](Books%20{id}/Euler%20{id}.md).\n")).unwrap();
        std::fs::write(export.join(format!("Books {id}.csv")), "Name,Year\nEuler,1748\n").unwrap();
        std::fs::write(export.join(format!("Books {id}/Euler {id}.md")), "# Euler\n\nYear: 1748\n\n$e^{i\\pi} = -1$\n").unwrap();

        let mut s = Session::create(&path, "P", &me).unwrap();
        let (imported, _) = s.import_folder(&export, FolderFormat::Notion).unwrap();
        assert_eq!((imported.notes, imported.unresolved), (2, 0));
        assert_eq!(imported.skipped, [format!("Books {id}.csv")]);
        let titles: Vec<String> = s.info().unwrap().documents.into_iter().map(|d| d.title).collect();
        assert!(titles.contains(&"Euler".to_owned()) && titles.contains(&"Home".to_owned()), "{titles:?}");
        assert_eq!(s.export_project(dir.path(), FolderFormat::Notion).unwrap_err().code(), "UNSUPPORTED");
    }

    #[test]
    fn moves_touch_both_documents() {
        let (_dir, path, me) = project();
        let mut s = Session::create(&path, "P", &me).unwrap();
        let (a, _) = s.create_document("A", DocKind::note()).unwrap();
        let (b, _) = s.create_document("B", DocKind::note()).unwrap();
        let mut from = s.load_document(a).unwrap();
        let mut to = s.load_document(b).unwrap();
        let paragraph = from.myst["children"].as_array_mut().unwrap().remove(0);
        to.myst["children"].as_array_mut().unwrap().push(paragraph);

        let (_, change) = s.save_document(b, to.version, to.myst).unwrap();
        let mut expected = vec![a, b];
        expected.sort();
        assert_eq!(change.unwrap().documents, expected);
        // The source changed under its editor, which must reload it.
        assert_eq!(s.save_document(a, from.version, from.myst).unwrap_err().code(), "STALE_BASE");
        assert_eq!(s.load_document(a).unwrap().myst["children"], json!([]));
    }
}
