// How the UI reaches the core. In the app this is Tauri commands (the
// in-process client protocol); in a plain browser it is an in-memory stand-in
// so the UI can be previewed and developed without the shell.

import { newNodeId } from "./editor/ids";
import type { Myst } from "./editor/myst";

export interface DocumentSummary {
  id: string;
  kind: "note" | "draft";
  title: string;
}

export interface ProjectInfo {
  path: string;
  name: string;
  version: number;
  documents: DocumentSummary[];
}

/** A project opened before. */
export interface RecentProject {
  path: string;
  name: string;
}

/** The project commands in the app's menu bar. */
export type MenuCommand = "new-project" | "open-project" | "close-project";

export interface LoadedDocument {
  doc: string;
  title: string;
  version: number;
  myst: Myst;
}

export interface Saved {
  version: number;
  ops: number;
  renamed: [string, string][];
}

export interface Change {
  version: number;
  documents: string[];
}

/** A link into an open document (`target` null: to the document itself). */
export interface Backlink {
  source: string;
  source_doc: string;
  source_title: string;
  target: string | null;
  relation: string | null;
  /** The text of the block the link sits in. */
  context: string;
}

/** A block, where it lives, and its text. */
export interface BlockInfo {
  node: string;
  doc: string;
  title: string;
  /** MyST type: `paragraph`, `heading`, ... */
  kind: string;
  text: string;
}

/** The search screen's results. */
export interface SearchResults {
  /** Notes whose title matches. */
  documents: DocumentSummary[];
  /** Matching blocks, best first. */
  blocks: BlockInfo[];
  /** Whether more blocks matched than were returned. */
  more: boolean;
}

/** Where a link target is now; `block` is set for a block target. */
export interface Located {
  doc: string;
  title: string;
  block: BlockInfo | null;
}

/** Where an export went: a folder (whole project) or one file. */
export interface Exported {
  path: string;
  files: number;
}

/** An entry of the project's registry (its vocabulary). */
export interface RegistryEntry {
  namespace: "document" | "block" | "relation";
  name: string;
  label: string;
  status: "declared" | "provisional" | "retired";
  description?: string;
  layout?: "flow" | "canvas";
  counter?: string;
  inverse_label?: string;
}

/** A folder format for import and export. */
export type FolderFormat = "book" | "obsidian" | "notion";

/** Folder formats the app can also write. */
export type ExportFormat = Exclude<FolderFormat, "notion">;

/** What a folder import brought in. */
export interface ImportedFolder {
  notes: number;
  /** The first note, to open. */
  first: string | null;
  /** Files left out (notebooks and Notion database tables, for now). */
  skipped: string[];
  /** Links to notes or blocks that weren't in the folder. */
  unresolved: number;
  info: ProjectInfo;
}

/** A failed command: a stable code (refusal codes, `STALE_BASE`, ...) and a message. */
export class BackendError extends Error {
  constructor(readonly code: string, message: string) {
    super(message);
  }
}

export interface Backend {
  /** Asks where to create a project; null if cancelled. */
  createProject(): Promise<ProjectInfo | null>;
  /** Asks which project to open; null if cancelled. */
  openProject(): Promise<ProjectInfo | null>;
  /** Reopens the project that was open at the last quit; null if none was. */
  openLastProject(): Promise<ProjectInfo | null>;
  /** Opens the project at `path`, e.g. a recent one. */
  openProjectAt(path: string): Promise<ProjectInfo>;
  closeProject(): Promise<void>;
  /** Projects opened before that still exist, latest first. */
  recentProjects(): Promise<RecentProject[]>;
  /** Asks a yes/no question. */
  confirm(question: string): Promise<boolean>;
  createDocument(title: string): Promise<{ doc: string; info: ProjectInfo }>;
  loadDocument(doc: string): Promise<LoadedDocument>;
  saveDocument(doc: string, base: number, myst: Myst): Promise<Saved>;
  renameDocument(doc: string, title: string): Promise<ProjectInfo>;
  deleteDocument(doc: string): Promise<ProjectInfo>;
  /** Links pointing into `doc`. */
  backlinks(doc: string): Promise<Backlink[]>;
  /** Blocks matching every word of `text`, as prefixes. */
  searchBlocks(text: string): Promise<BlockInfo[]>;
  /** Notes by title and blocks by text, each matching every word of `text` as prefixes. */
  search(text: string): Promise<SearchResults>;
  /** Where a `doc_…` / `node_…` link target is; null if missing. */
  locate(target: string): Promise<Located | null>;
  /**
   * Asks for a folder and writes every note into a new folder there, as a
   * Jupyter Book or an Obsidian vault; null if cancelled.
   */
  exportProject(format: ExportFormat): Promise<Exported | null>;
  /** Asks for a Jupyter Book, Obsidian vault or Notion export folder and imports its notes; null if cancelled. */
  importFolder(format: FolderFormat): Promise<ImportedFolder | null>;
  /** Asks where to save `doc` as Markdown; null if cancelled. */
  exportDocument(doc: string, title: string): Promise<Exported | null>;
  /** The project's vocabulary: document kinds, block kinds, relations. */
  registry(): Promise<RegistryEntry[]>;
  /** Opens a web address in the system browser. */
  openUrl(url: string): Promise<void>;
  onChange(listener: (change: Change) => void): void;
  /** Calls `listener` when a project command is chosen in the menu bar. */
  onMenu?(listener: (command: MenuCommand) => void): void;
  /** Runs `task` (e.g. a final save) before the window closes. */
  beforeClose?(task: () => Promise<void>): void;
  /** A newer published release, or null if this is the latest. Absent where there is no updater. */
  checkForUpdate?(): Promise<Update | null>;
}

/** A newer release the app can install. */
export interface Update {
  version: string;
  /** The release notes, as Markdown. */
  notes: string;
  /** Downloads and installs it, then restarts the app. */
  install(): Promise<void>;
}

/** The name a project at `path` gets: its file name without the extension. */
export const projectName = (path: string): string => path.split(/[\\/]/).pop()!.replace(/\.lv$/i, "");

const FILTERS = [{ name: "lv-notes project", extensions: ["lv"] }];

async function tauriBackend(): Promise<Backend> {
  const { invoke } = await import("@tauri-apps/api/core");
  const { listen } = await import("@tauri-apps/api/event");
  const dialog = await import("@tauri-apps/plugin-dialog");
  const { getCurrentWindow } = await import("@tauri-apps/api/window");
  const opener = await import("@tauri-apps/plugin-opener");
  const call = async <T>(command: string, args?: Record<string, unknown>): Promise<T> => {
    try {
      return await invoke<T>(command, args);
    } catch (e: any) {
      throw new BackendError(e?.code ?? "UNKNOWN", e?.message ?? String(e));
    }
  };
  return {
    async createProject() {
      const path = await dialog.save({ title: "New project", defaultPath: "Untitled.lv", filters: FILTERS });
      if (!path) return null;
      const name = projectName(path);
      return call("create_project", { path, name });
    },
    async openProject() {
      const path = await dialog.open({ title: "Open project", multiple: false, directory: false, filters: FILTERS });
      return path ? call("open_project", { path }) : null;
    },
    openLastProject: () => call("open_last_project"),
    openProjectAt: (path) => call("open_project", { path }),
    closeProject: () => call("close_project"),
    recentProjects: () => call("recent_projects"),
    confirm: (question) => dialog.confirm(question),
    createDocument: (title) => call("create_document", { title }),
    loadDocument: (doc) => call("load_document", { doc }),
    saveDocument: (doc, base, myst) => call("save_document", { doc, base, myst }),
    renameDocument: (doc, title) => call("rename_document", { doc, title }),
    deleteDocument: (doc) => call("delete_document", { doc }),
    backlinks: (doc) => call("backlinks", { doc }),
    searchBlocks: (text) => call("search_blocks", { text }),
    search: (text) => call("search", { text }),
    locate: (target) => call("locate", { target }),
    async exportProject(format) {
      const title = format === "book" ? "Export as a Jupyter Book into…" : "Export as an Obsidian vault into…";
      const dir = await dialog.open({ title, directory: true, multiple: false });
      return dir ? call("export_project", { dir, format }) : null;
    },
    async importFolder(format) {
      const titles: Record<FolderFormat, string> = {
        book: "Import a Jupyter Book folder",
        obsidian: "Import an Obsidian vault",
        notion: "Import a Notion export (unzipped)",
      };
      const title = titles[format];
      const dir = await dialog.open({ title, directory: true, multiple: false });
      return dir ? call("import_folder", { dir, format }) : null;
    },
    async exportDocument(doc, title) {
      const name = (title || "Untitled").replace(/[\\/:*?"<>|]+/g, "-");
      const path = await dialog.save({ title: "Export note as Markdown", defaultPath: `${name}.md`, filters: [{ name: "Markdown", extensions: ["md"] }] });
      return path ? call("export_document", { doc, path }) : null;
    },
    openUrl: (url) => opener.openUrl(url),
    registry: () => call("registry"),
    onChange(listener) {
      void listen<Change>("project-changed", (event) => listener(event.payload));
    },
    onMenu(listener) {
      void listen<MenuCommand>("menu", (event) => listener(event.payload));
    },
    beforeClose(task) {
      // The window closes once the handler's promise settles.
      void getCurrentWindow().onCloseRequested(() => task().catch(console.error));
    },
    async checkForUpdate() {
      // The updater fetches latest.json from GitHub Releases and checks the
      // download against the public key in tauri.conf.json.
      const { check } = await import("@tauri-apps/plugin-updater");
      const update = await check();
      if (!update) return null;
      return {
        version: update.version,
        notes: update.body ?? "",
        async install() {
          await update.downloadAndInstall();
          const { relaunch } = await import("@tauri-apps/plugin-process");
          await relaunch();
        },
      };
    },
  };
}

const PHRASING = new Set(["text", "emphasis", "strong", "underline", "delete", "subscript", "superscript", "inlineCode", "inlineMath", "break", "abbreviation", "link", "crossReference", "cite", "citeGroup", "footnoteReference", "mystRole"]);
const textOf = (n: Myst): string =>
  typeof n.value === "string" ? n.value : Array.isArray(n.children) ? n.children.map(textOf).join("") : "";

/** The lowercase words of `text`, split as the search index splits them. */
export const wordsOf = (text: string): string[] => text.toLowerCase().split(/[^\p{L}\p{N}]+/u).filter(Boolean);

/** Every node in `myst` with its nearest enclosing block (itself for blocks). */
function* walk(myst: Myst, block: Myst | null = null): Generator<[Myst, Myst | null]> {
  const own = PHRASING.has(myst.type) || myst.type === "root" ? block : myst;
  yield [myst, own];
  for (const child of myst.children ?? []) yield* walk(child, own);
}

/** Keeps documents as MyST in memory. No ops, no reconcile: UI preview only. */
export function memoryBackend(seed: { title: string; myst: Myst }[] = []): Backend {
  type Project = RecentProject & { version: number; docs: Map<string, { title: string; myst: Myst }> };
  let version = 0;
  let docs: Project["docs"] = new Map();
  const first: Project = { path: "memory", name: "Preview project", version, docs };
  /** Every project, latest first, and the open one. */
  let projects = [first];
  let current: Project | null = first;
  let created = 0;
  const leave = () => {
    if (current) current.version = version;
    current = null;
    docs = new Map();
  };
  const enter = (project: Project): ProjectInfo => {
    leave();
    current = project;
    ({ version, docs } = project);
    projects = [project, ...projects.filter((p) => p !== project)];
    return info();
  };
  const listeners: ((c: Change) => void)[] = [];
  const id = () => `doc_${crypto.randomUUID()}`;
  for (const d of seed) {
    const copy = structuredClone(d);
    // As the editor would on first save: every node gets an ID.
    for (const [n] of walk(copy.myst)) if (n.type !== "root") n.id ??= newNodeId();
    docs.set(id(), copy);
  }
  const info = (): ProjectInfo => ({
    path: current?.path ?? "",
    name: current?.name ?? "",
    version,
    documents: [...docs].map(([id, d]) => ({ id, kind: "note", title: d.title })),
  });
  const get = (doc: string) => {
    const d = docs.get(doc);
    if (!d) throw new BackendError("UNKNOWN_DOCUMENT", `${doc} does not exist`);
    return d;
  };
  const matchingBlocks = (text: string): BlockInfo[] => {
    const words = wordsOf(text);
    if (!words.length) return [];
    const hits: BlockInfo[] = [];
    for (const [doc, d] of docs) {
      for (const [n, block] of walk(d.myst)) {
        if (n !== block || !n.id || n.children?.some((c: Myst) => !PHRASING.has(c.type))) continue;
        const t = textOf(n);
        const tokens = wordsOf(t);
        if (words.every((w) => tokens.some((tok) => tok.startsWith(w)))) hits.push({ node: n.id, doc, title: d.title, kind: n.type, text: t });
      }
    }
    return hits;
  };
  // Events arrive asynchronously, as Tauri's do.
  const changed = (documents: string[]) => {
    const change = { version, documents };
    setTimeout(() => listeners.forEach((l) => l(change)));
  };
  return {
    async createProject() {
      const name = `Untitled ${++created}`;
      return enter({ path: `memory/${name}.lv`, name, version: 0, docs: new Map() });
    },
    // There is no file dialog here: "open" goes to the most recent other project.
    async openProject() {
      const other = projects.find((p) => p !== current);
      return other ? enter(other) : null;
    },
    openLastProject: async () => (current ? info() : null),
    async openProjectAt(path) {
      const found = projects.find((p) => p.path === path);
      if (!found) throw new BackendError("STORE", `${path} does not exist`);
      return enter(found);
    },
    closeProject: async () => leave(),
    recentProjects: async () => projects.map(({ path, name }) => ({ path, name })),
    confirm: async (question) => window.confirm(question),
    async createDocument(title) {
      const doc = id();
      docs.set(doc, { title, myst: { type: "root", children: [{ type: "paragraph", children: [] }] } });
      version++;
      changed([doc]);
      return { doc, info: info() };
    },
    async loadDocument(doc) {
      const d = get(doc);
      return { doc, title: d.title, version, myst: structuredClone(d.myst) };
    },
    async saveDocument(doc, _base, myst) {
      get(doc).myst = structuredClone(myst);
      version++;
      changed([doc]);
      return { version, ops: 1, renamed: [] };
    },
    async renameDocument(doc, title) {
      get(doc).title = title;
      version++;
      return info();
    },
    async deleteDocument(doc) {
      docs.delete(doc);
      version++;
      changed([doc]);
      return info();
    },
    // The same answers as the core's queries, worked out from the trees.
    async backlinks(doc) {
      const target = get(doc);
      const inTarget = new Set([...walk(target.myst)].map(([n]) => n.id).filter(Boolean));
      const links: Backlink[] = [];
      for (const [source, d] of docs) {
        for (const [n, block] of walk(d.myst)) {
          if (n.type !== "link" || !(n.url === doc || inTarget.has(n.url))) continue;
          links.push({ source: n.id, source_doc: source, source_title: d.title, target: n.url === doc ? null : n.url, relation: n.relation ?? null, context: block ? textOf(block) : "" });
        }
      }
      return links;
    },
    async searchBlocks(text) {
      return matchingBlocks(text).slice(0, 20);
    },
    async search(text) {
      const words = wordsOf(text);
      const documents = words.length
        ? [...docs]
            .filter(([, d]) => words.every((w) => wordsOf(d.title).some((t) => t.startsWith(w))))
            .map(([id, d]): DocumentSummary => ({ id, kind: "note", title: d.title }))
            .sort((a, b) => a.title.toLowerCase().localeCompare(b.title.toLowerCase()))
        : [];
      const blocks = matchingBlocks(text);
      return { documents, blocks: blocks.slice(0, 200), more: blocks.length > 200 };
    },
    async locate(target) {
      const d = docs.get(target);
      if (d) return { doc: target, title: d.title, block: null };
      for (const [doc, d] of docs) {
        for (const [n] of walk(d.myst)) {
          if (n.id === target && n.type !== "root") return { doc, title: d.title, block: { node: target, doc, title: d.title, kind: n.type, text: textOf(n) } };
        }
      }
      return null;
    },
    async exportProject() {
      throw new BackendError("UNSUPPORTED", "Export needs the desktop app");
    },
    async importFolder() {
      throw new BackendError("UNSUPPORTED", "Import needs the desktop app");
    },
    async exportDocument() {
      throw new BackendError("UNSUPPORTED", "Export needs the desktop app");
    },
    async openUrl(url) {
      window.open(url, "_blank", "noopener");
    },
    // The built-in relations, as a new project declares them.
    async registry() {
      const relations: [string, string, string][] = [
        ["supports", "Supports", "Supported by"],
        ["contradicts", "Contradicts", "Contradicted by"],
        ["extends", "Extends", "Extended by"],
        ["uses", "Uses", "Used by"],
        ["proves", "Proves", "Proved by"],
        ["cites", "Cites", "Cited by"],
        ["defines", "Defines", "Defined by"],
        ["example-of", "Example of", "Has example"],
      ];
      return relations.map(([name, label, inverse_label]) => ({ namespace: "relation", name, label, status: "declared", inverse_label }));
    },
    onChange: (l) => void listeners.push(l),
  };
}

export async function connect(seed: () => Promise<{ title: string; myst: Myst }[]>): Promise<Backend> {
  return "__TAURI_INTERNALS__" in window ? tauriBackend() : memoryBackend(await seed());
}
