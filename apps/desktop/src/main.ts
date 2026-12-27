// The app: a project sidebar, and one document open in the MyST editor.
//
// Saving: edits are debounced and the whole document goes to the core as
// native MyST with the version it was based on. The core works out the ops,
// so this file never builds ops itself. One save is in flight at a time.

import { type Backend, BackendError, type Backlink, type FolderFormat, type Located, type ProjectInfo, type RecentProject, type RegistryEntry, connect } from "./backend";
import { MystEditor } from "./editor/editor";
import { isInternalTarget } from "./editor/links";
import type { Myst } from "./editor/myst";
import { commands } from "./editor/plugins";
import { schema } from "./editor/schema";
import { LinkBubble, LinkPicker, renderBacklinks, shorten } from "./linking";
import { SearchScreen } from "./search";
import "./styles.css";

const SAVE_DELAY_MS = 400;

const $ = <T extends HTMLElement>(selector: string) => document.querySelector(selector) as T;

const ui = {
  welcome: $("#welcome"),
  welcomeError: $("#welcome-error"),
  recent: $("#recent"),
  recentProjects: $<HTMLUListElement>("#recent-projects"),
  projectMenu: $<HTMLButtonElement>("#project-menu"),
  workspace: $("#workspace"),
  projectName: $("#project-name"),
  documents: $<HTMLUListElement>("#documents"),
  title: $<HTMLInputElement>("#title"),
  status: $("#status"),
  blockType: $<HTMLSelectElement>("#block-type"),
  toolbar: $("#toolbar"),
  empty: $("#no-document"),
  editorPane: $("#editor-pane"),
  backlinks: $("#backlinks"),
  linkButton: $<HTMLButtonElement>("#link-button"),
  importMenu: $<HTMLButtonElement>("#import-menu"),
  exportMenu: $<HTMLButtonElement>("#export-menu"),
  search: $<HTMLInputElement>("#search"),
  searchPane: $("#search-pane"),
};

interface Open {
  doc: string;
  /** The version the editor's content is based on. */
  version: number;
  dirty: boolean;
  saving: Promise<void> | null;
  timer: number | undefined;
}

let backend: Backend;
let project: ProjectInfo | null = null;
let open: Open | null = null;

const editor = new MystEditor($("#editor"), {
  onEdit: edited,
  onUpdate: refreshToolbar,
  onLinkRequest: () => openPicker(),
  onFollowLink: (url) => void follow(url),
});
// For poking at the editor from devtools during development.
if (import.meta.env.DEV) Object.assign(window, { lvEditor: editor });

function setStatus(text: string, kind: "ok" | "busy" | "error" = "ok") {
  ui.status.textContent = text;
  ui.status.dataset.kind = kind;
}

/** Shows search results, the open note, or the empty state. */
function showPane() {
  ui.searchPane.hidden = !searching;
  ui.editorPane.hidden = searching || !open;
  ui.empty.hidden = searching || !!open;
  ui.toolbar.hidden = searching;
}

// ---- Project and document list -------------------------------------------------

function showProject(info: ProjectInfo | null) {
  project = info;
  ui.welcome.hidden = !!info;
  ui.workspace.hidden = !info;
  if (!info) return;
  ui.projectName.textContent = info.name;
  ui.projectMenu.title = info.path;
  renderDocuments();
  void refreshVocabulary();
}

const messageOf = (e: unknown) => (e instanceof Error ? e.message : String(e));

/** Shows a project-level failure on whichever screen is up. */
function projectError(text: string) {
  ui.welcomeError.textContent = text;
  ui.welcomeError.hidden = !text;
  if (text) setStatus(text, "error");
}

/** Saves the title and text of the open note. False if that failed. */
async function settle(): Promise<boolean> {
  try {
    await renameOpen();
  } catch (e) {
    setStatus(`Not saved: ${messageOf(e)}`, "error");
    return false;
  }
  await flush();
  return !open?.dirty;
}

/** Forgets everything on screen that belonged to the previous project. */
function clearProject() {
  clearTimeout(open?.timer);
  clearTimeout(searchTimer);
  searchRequest++;
  open = null;
  searching = false;
  ui.search.value = "";
  locations.clear();
  bubble.hide();
  picker.close();
  showPane();
  setStatus("");
}

/** Shows a project that was just opened, with its first note. */
async function enterProject(info: ProjectInfo) {
  clearProject();
  projectError("");
  showProject(info);
  if (info.documents.length) await openDocument(info.documents[0].id);
}

let changingProject = false;
/**
 * Creates, opens or closes a project. The open one stays as it is when its
 * unsaved edits can't be saved, when `task` fails, or when it is cancelled.
 */
async function changeProject(failed: string, task: () => Promise<void>) {
  if (changingProject) return;
  changingProject = true;
  projectError("");
  try {
    // Leaving would lose the edits; settle() has said why they didn't save.
    if (await settle()) await task();
  } catch (e) {
    projectError(`${failed}: ${messageOf(e)}`);
  } finally {
    changingProject = false;
  }
}

/** Opens what `choose` returns; null means it was cancelled. */
const switchTo = (failed: string, choose: () => Promise<ProjectInfo | null>) =>
  changeProject(failed, async () => {
    // Anything typed while the next project loads would be lost.
    ui.workspace.inert = true;
    const info = await choose().finally(() => (ui.workspace.inert = false));
    if (info) await enterProject(info);
  });

const createProject = () => switchTo("Project not created", () => backend.createProject());
const openProject = () => switchTo("Project not opened", () => backend.openProject());
const openRecent = (path: string) => switchTo("Project not opened", () => backend.openProjectAt(path));

async function closeProject() {
  if (!project) return;
  await changeProject("Project not closed", async () => {
    await backend.closeProject();
    clearProject();
    showProject(null);
    await renderRecent();
  });
}

const recentProjects = () => backend.recentProjects().catch((e) => (console.error(e), [] as RecentProject[]));

/** Lists recent projects on the welcome screen. */
async function renderRecent() {
  const recent = await recentProjects();
  ui.recent.hidden = !recent.length;
  ui.recentProjects.replaceChildren(
    ...recent.map((r) => {
      const li = document.createElement("li");
      const button = document.createElement("button");
      const name = document.createElement("span");
      name.className = "name";
      name.textContent = r.name;
      const path = document.createElement("span");
      path.className = "path";
      path.textContent = path.title = r.path;
      button.append(name, path);
      button.onclick = () => void openRecent(r.path);
      li.append(button);
      return li;
    }),
  );
}

/** The menu under the project's name: other projects, new, open, close. */
async function showProjectMenu() {
  const recent = (await recentProjects()).filter((r) => r.path !== project?.path);
  showMenu(
    ui.projectMenu,
    [
      ...(recent.length ? ["Switch to", ...recent.map((r): MenuItem => [r.name, () => void openRecent(r.path), r.path]), null] : []),
      ["New project…", () => void createProject()],
      ["Open project…", () => void openProject()],
      null,
      ["Close project", () => void closeProject()],
    ],
    "below",
  );
}

async function exportWith(task: () => Promise<{ path: string; files: number } | null>) {
  await flush();
  try {
    const done = await task();
    if (done) setStatus(`Exported ${done.files} ${done.files === 1 ? "note" : "notes"} to ${done.path}`);
  } catch (e) {
    setStatus(`Not exported: ${e instanceof Error ? e.message : String(e)}`, "error");
  }
}

/** A label, what it does (null: disabled), and a tooltip. */
type MenuItem = [label: string, action: (() => void) | null, title?: string];

let closeMenu = () => {};
/** A small menu at `anchor`. A plain string is a heading, null a separator. */
function showMenu(anchor: HTMLElement, items: (MenuItem | string | null)[], side: "above" | "below" = "above") {
  closeMenu();
  const menu = document.createElement("div");
  menu.className = "menu";
  for (const entry of items) {
    if (entry === null) {
      menu.append(document.createElement("hr"));
      continue;
    }
    if (typeof entry === "string") {
      const heading = document.createElement("div");
      heading.className = "menu-heading";
      heading.textContent = entry;
      menu.append(heading);
      continue;
    }
    const [label, action, title] = entry;
    const item = document.createElement("button");
    item.textContent = label;
    if (title) item.title = title;
    item.disabled = !action;
    item.onclick = () => {
      closeMenu();
      action?.();
    };
    menu.append(item);
  }
  document.body.append(menu);
  const at = anchor.getBoundingClientRect();
  menu.style.left = `${at.left}px`;
  if (side === "above") menu.style.bottom = `${window.innerHeight - at.top + 6}px`;
  else menu.style.top = `${at.bottom + 4}px`;
  const outside = (e: MouseEvent) => {
    if (!menu.contains(e.target as Node)) closeMenu();
  };
  const escape = (e: KeyboardEvent) => {
    if (e.key === "Escape") closeMenu();
  };
  closeMenu = () => {
    menu.remove();
    document.removeEventListener("mousedown", outside, true);
    document.removeEventListener("keydown", escape, true);
    closeMenu = () => {};
  };
  document.addEventListener("mousedown", outside, true);
  document.addEventListener("keydown", escape, true);
}

async function importFolder(format: FolderFormat) {
  await flush();
  try {
    const done = await backend.importFolder(format);
    if (!done) return;
    showProject(done.info);
    const notes = `Imported ${done.notes} ${done.notes === 1 ? "note" : "notes"}`;
    const why = format === "notion" ? "database tables aren't imported, only their pages" : "notebooks aren't imported yet";
    const skipped = done.skipped.length ? `; skipped ${done.skipped.length} (${why})` : "";
    const unresolved = done.unresolved ? `; ${done.unresolved} links point outside the folder` : "";
    if (done.first) await openDocument(done.first);
    setStatus(notes + skipped + unresolved);
  } catch (e) {
    setStatus(`Not imported: ${e instanceof Error ? e.message : String(e)}`, "error");
  }
}

function renderDocuments() {
  ui.documents.replaceChildren(
    ...(project?.documents ?? []).map((d) => {
      const li = document.createElement("li");
      li.className = d.id === open?.doc ? "active" : "";
      const button = document.createElement("button");
      button.className = "doc";
      button.textContent = d.title || "Untitled";
      button.onclick = () => void openDocument(d.id);
      const remove = document.createElement("button");
      remove.className = "remove";
      remove.title = "Delete";
      remove.textContent = "×";
      remove.onclick = () => void deleteDocument(d.id, d.title);
      li.append(button, remove);
      return li;
    }),
  );
}

/** Opens `doc`, or stays on it if open; then shows the node `reveal`, if given. */
async function openDocument(doc: string, reveal?: string) {
  if (open?.doc !== doc) {
    await flush();
    const loaded = await backend.loadDocument(doc);
    open = { doc, version: loaded.version, dirty: false, saving: null, timer: undefined };
    ui.title.value = loaded.title;
    editor.load(loaded.myst);
    renderDocuments();
    setStatus("Saved");
    void refreshBacklinks();
    void checkLinks();
  }
  searching = false;
  showPane();
  editor.focus();
  if (reveal) editor.reveal(reveal);
}

async function newDocument() {
  const { doc, info } = await backend.createDocument("Untitled");
  showProject(info);
  await openDocument(doc);
  ui.title.select();
}

async function deleteDocument(doc: string, title: string) {
  if (!(await backend.confirm(`Delete “${title || "Untitled"}”?`))) return;
  if (open?.doc === doc) {
    await flush();
    open = null;
    showPane();
  }
  showProject(await backend.deleteDocument(doc));
  if (searching) void runSearch();
  void refreshBacklinks();
}

// ---- Saving ------------------------------------------------------------------

function edited() {
  if (!open) return;
  open.dirty = true;
  setStatus("Edited", "busy");
  clearTimeout(open.timer);
  open.timer = window.setTimeout(() => void save(), SAVE_DELAY_MS);
}

async function save(): Promise<void> {
  const o = open;
  if (!o) return;
  if (o.saving) {
    // Save again once the one in flight is done, with whatever is new.
    await o.saving;
    return o.dirty ? save() : undefined;
  }
  clearTimeout(o.timer);
  if (!o.dirty) return;
  o.dirty = false;
  const myst: Myst = editor.myst();
  setStatus("Saving…", "busy");
  // Mark the save in flight before calling the backend, so a change event
  // for our own save is never taken for someone else's.
  let settle!: () => void;
  o.saving = new Promise((resolve) => (settle = resolve));
  await (async () => {
    try {
      const saved = await backend.saveDocument(o.doc, o.version, myst);
      o.version = saved.version;
      if (open === o) {
        editor.rename(saved.renamed);
        if (!o.dirty) setStatus(`Saved · v${saved.version}`);
      }
    } catch (e) {
      if (e instanceof BackendError && e.code === "STALE_BASE" && open === o) {
        // Changed elsewhere since our base: take the stored version.
        const loaded = await backend.loadDocument(o.doc);
        o.version = loaded.version;
        o.dirty = false;
        editor.load(loaded.myst, true);
        setStatus("Changed elsewhere; reloaded", "error");
      } else {
        o.dirty = true;
        setStatus(`Not saved: ${e instanceof Error ? e.message : String(e)}`, "error");
        console.error(e);
      }
    } finally {
      o.saving = null;
      settle();
    }
  })();
}

/** Saves anything pending, e.g. before switching documents. */
async function flush() {
  if (open?.saving) await open.saving;
  if (open?.dirty) await save();
}

async function renameOpen() {
  if (!open || !project) return;
  const title = ui.title.value.trim();
  const current = project.documents.find((d) => d.id === open!.doc);
  if (current && current.title !== title) showProject(await backend.renameDocument(open.doc, title));
}

// ---- Links and backlinks ------------------------------------------------------

const picker = new LinkPicker({
  documents: () => project?.documents ?? [],
  searchBlocks: (text) => backend.searchBlocks(text),
});

/** Opens the link picker for the selection, or for the link at the cursor. */
function openPicker() {
  if (!open || picker.isOpen) return;
  const { view } = editor;
  const coords = view.coordsAtPos(view.state.selection.from);
  const link = editor.link();
  const query = editor.selectedText() || (link ? view.state.doc.textBetween(link.from, link.to) : "");
  bubble.hide();
  picker.open(
    coords,
    query.length <= 80 ? query : "",
    (choice) => {
      editor.setLink(choice.url, choice.text);
      locations.delete(choice.url);
    },
    () => editor.focus(),
  );
}

/** Where internal link targets are, cached until the project changes. */
const locations = new Map<string, Promise<Located | null>>();
const locate = (url: string) => {
  if (!locations.has(url)) locations.set(url, backend.locate(url).catch(() => null));
  return locations.get(url)!;
};

const bubble = new LinkBubble({
  open: (url) => void follow(url),
  edit: () => openPicker(),
  remove: () => {
    editor.removeLink();
    editor.focus();
  },
  relate: (relation) => {
    editor.setLinkRelation(relation);
    editor.focus();
  },
  blur: () => setTimeout(refreshBubble, 0),
});

/** The project's vocabulary, for the relation menu and backlink labels. */
let vocabulary: RegistryEntry[] = [];
async function refreshVocabulary() {
  vocabulary = await backend.registry().catch((e) => (console.error(e), [] as RegistryEntry[]));
  bubble.setRelations(vocabulary);
}
const relationLabel = (name: string) =>
  vocabulary.find((e) => e.namespace === "relation" && e.name === name)?.label.toLowerCase() ?? name;

function refreshBubble() {
  if (bubble.hasFocus()) return;
  const link = editor.view.hasFocus() && !picker.isOpen ? editor.link() : null;
  if (!link) return bubble.hide();
  const url: string = link.mark.attrs.url;
  const relation: string | null = link.mark.attrs.extra?.relation ?? null;
  const at = editor.view.coordsAtPos(link.from);
  const internal = isInternalTarget(url);
  bubble.show(url, at, internal, undefined, relation);
  if (internal) {
    void locate(url).then((located) => {
      const now = editor.link();
      if (now?.mark.attrs.url === url) bubble.show(url, editor.view.coordsAtPos(now.from), true, located, relation);
    });
  }
}

/** Opens what a link points at: a note, or a block in its note. */
async function follow(url: string) {
  if (!isInternalTarget(url)) {
    // Only web and mail addresses: never files or app schemes from a document.
    if (/^(https?|mailto):/i.test(url)) await backend.openUrl(url).catch((e) => setStatus(`Couldn't open ${shorten(url, 60)}: ${e}`, "error"));
    else setStatus(`Only web and mail links open from here: ${shorten(url, 60)}`);
    return;
  }
  const located = await locate(url);
  if (!located) {
    setStatus("That link's target was deleted", "error");
    return;
  }
  bubble.hide();
  await openDocument(located.doc, located.block?.node);
}

/** Marks the open note's links whose targets are gone. */
let linkCheck = 0;
async function checkLinks() {
  const o = open;
  const check = ++linkCheck;
  if (!o) return;
  const urls = editor.linkTargets();
  const found = await Promise.all(urls.map(locate));
  if (check !== linkCheck || open !== o) return;
  editor.markBroken(urls.filter((_, i) => !found[i]));
}

let backlinksRequest = 0;
async function refreshBacklinks() {
  const o = open;
  const request = ++backlinksRequest;
  if (!o) return;
  const links = await backend.backlinks(o.doc).catch((e) => (console.error(e), [] as Backlink[]));
  if (request !== backlinksRequest || open !== o) return;
  renderBacklinks(ui.backlinks, links, (link) => void openDocument(link.source_doc, link.source), relationLabel);
}

ui.linkButton.addEventListener("mousedown", (e) => {
  e.preventDefault();
  openPicker();
});
editor.view.dom.addEventListener("blur", () => setTimeout(refreshBubble, 0));
ui.editorPane.addEventListener("scroll", () => bubble.hide());

// ---- Search --------------------------------------------------------------------

let searching = false;
const results = new SearchScreen($("#search-results"), (doc, node) => void openDocument(doc, node));

let searchRequest = 0;
let searchTimer: number | undefined;
/** Shows results for the search field, or the note again when it is empty. */
async function runSearch() {
  const query = ui.search.value.trim();
  const request = ++searchRequest;
  if (!query) {
    searching = false;
    showPane();
    return;
  }
  await flush();
  const found = await backend.search(query).catch((e) => {
    setStatus(`Search failed: ${e instanceof Error ? e.message : String(e)}`, "error");
    return null;
  });
  if (request !== searchRequest || !found) return;
  searching = true;
  bubble.hide();
  showPane();
  results.show(query, found);
}

ui.search.oninput = () => {
  clearTimeout(searchTimer);
  searchTimer = window.setTimeout(() => void runSearch(), 120);
};
ui.search.onfocus = () => {
  if (ui.search.value.trim() && !searching) void runSearch();
};
ui.search.onkeydown = (e) => {
  if (e.key === "ArrowDown" || e.key === "ArrowUp") {
    e.preventDefault();
    results.move(e.key === "ArrowDown" ? 1 : -1);
  } else if (e.key === "Enter") {
    e.preventDefault();
    if (searching) results.activate();
    else void runSearch();
  } else if (e.key === "Escape") {
    e.preventDefault();
    ui.search.value = "";
    searchRequest++;
    searching = false;
    showPane();
    if (open) editor.focus();
    else ui.search.blur();
  }
};

document.addEventListener("keydown", (e) => {
  if (!(e.metaKey || e.ctrlKey) || e.altKey || !project) return;
  const key = e.key.toLowerCase();
  if (key === "f" && e.shiftKey) {
    e.preventDefault();
    ui.search.focus();
    ui.search.select();
  } else if (key === "n" && !e.shiftKey) {
    e.preventDefault();
    void newDocument();
  }
});

// ---- Toolbar -------------------------------------------------------------------

function refreshToolbar() {
  // The toolbar acts on the document, so it has nothing to show while the title is being edited.
  const inTitle = document.activeElement === ui.title;
  const { $from } = editor.view.state.selection;
  const parent = $from.parent;
  ui.blockType.disabled = inTitle;
  ui.blockType.value = inTitle
    ? ""
    : parent.type === schema.nodes.heading
      ? `h${parent.attrs.depth}`
      : parent.type === schema.nodes.code ? "code" : parent.type === schema.nodes.math ? "math" : "p";
  for (const button of ui.toolbar.querySelectorAll<HTMLButtonElement>("button[data-command]")) {
    const command = (commands as any)[button.dataset.command!];
    button.disabled = inTitle || !command(editor.view.state);
  }
  ui.linkButton.disabled = inTitle || !open || !!parent.type.spec.code || !parent.inlineContent;
  refreshBubble();
}

function run(command: (state: any, dispatch?: any) => boolean) {
  command(editor.view.state, editor.view.dispatch);
  editor.focus();
}

ui.blockType.onchange = () => {
  const value = ui.blockType.value;
  run(
    value === "p" ? commands.paragraph
    : value === "code" ? commands.code
    : value === "math" ? commands.math
    : commands.heading(Number(value.slice(1))),
  );
};
ui.toolbar.addEventListener("mousedown", (e) => {
  const button = (e.target as HTMLElement).closest<HTMLButtonElement>("button[data-command]");
  if (!button) return;
  e.preventDefault();
  run((commands as any)[button.dataset.command!]);
});

// ---- Start -----------------------------------------------------------------------

async function start() {
  backend = await connect(async () => {
    // The browser preview opens the core's MyST fixtures; never in builds.
    if (!import.meta.env.DEV) return [];
    const fixtures = import.meta.glob<{ default: Myst }>("../../../crates/lv-core/tests/fixtures/myst/*.json");
    const docs = await Promise.all(
      Object.entries(fixtures).map(async ([path, load]) => ({
        title: path.split("/").pop()!.replace(".json", ""),
        myst: (await load()).default,
      })),
    );
    return docs;
  });
  let backlinksTimer: number | undefined;
  backend.onChange((change) => {
    // Any change can add or remove links to the open note, or move targets.
    locations.clear();
    void refreshVocabulary();
    clearTimeout(backlinksTimer);
    backlinksTimer = window.setTimeout(() => {
      void refreshBacklinks();
      void checkLinks();
      if (searching) void runSearch();
    }, 150);
    // Someone else (another window, later the agent) changed the open document.
    const o = open;
    if (!o || !change.documents.includes(o.doc) || change.version <= o.version || o.dirty || o.saving) return;
    void backend.loadDocument(o.doc).then((loaded) => {
      if (open !== o || o.dirty || o.saving) return;
      o.version = loaded.version;
      editor.load(loaded.myst, true);
      setStatus(`Updated · v${loaded.version}`);
    });
  });
  backend.beforeClose?.(flush);

  $("#new-project").onclick = () => void createProject();
  $("#open-project").onclick = () => void openProject();
  ui.projectMenu.onclick = () => void showProjectMenu();
  backend.onMenu?.((command) => {
    if (command === "new-project") void createProject();
    else if (command === "open-project") void openProject();
    else if (command === "close-project") void closeProject();
  });
  $("#new-document").onclick = () => void newDocument();
  ui.importMenu.onclick = () =>
    showMenu(ui.importMenu, [
      ["Jupyter Book folder…", () => void importFolder("book")],
      ["Obsidian vault…", () => void importFolder("obsidian")],
      ["Notion export folder…", () => void importFolder("notion")],
    ]);
  ui.exportMenu.onclick = () => {
    const o = open;
    showMenu(ui.exportMenu, [
      ["This note as Markdown…", o ? () => void exportWith(() => backend.exportDocument(o.doc, ui.title.value.trim())) : null],
      ["All notes as a Jupyter Book…", () => void exportWith(() => backend.exportProject("book"))],
      ["All notes as an Obsidian vault…", () => void exportWith(() => backend.exportProject("obsidian"))],
    ]);
  };
  $("#new-document-empty").onclick = () => void newDocument();
  ui.title.onchange = () => void renameOpen();
  ui.title.onfocus = ui.title.onblur = () => refreshToolbar();
  ui.title.onkeydown = (e) => {
    if (e.key === "Enter") {
      e.preventDefault();
      editor.focus();
    }
  };

  await switchTo("Couldn't reopen the last project", () => backend.openLastProject());
  if (!project) {
    showProject(null);
    await renderRecent();
  }

  // Dev builds would offer the published release over the code being worked on.
  if (backend.checkForUpdate && !import.meta.env.DEV) {
    void checkForUpdate();
    window.setInterval(() => void checkForUpdate(), 6 * 60 * 60 * 1000);
  }
}

// ---- Updates ---------------------------------------------------------------------

let installing = false;

/** Offers a newer release in the sidebar; a failed check stays quiet (offline is normal). */
async function checkForUpdate() {
  if (installing) return;
  const update = await backend.checkForUpdate!().catch((e) => (console.warn("update check failed", e), null));
  const button = $<HTMLButtonElement>("#update");
  if (!update) return;
  button.textContent = `Update to ${update.version} and restart`;
  button.title = update.notes || `lv-notes ${update.version} is available`;
  button.hidden = false;
  button.onclick = async () => {
    installing = true;
    button.disabled = true;
    button.textContent = `Downloading ${update.version}…`;
    try {
      await flush();
      await update.install();
    } catch (e) {
      installing = false;
      button.disabled = false;
      button.textContent = `Update to ${update.version} and restart`;
      setStatus(`Couldn't update: ${e}`, "error");
    }
  };
}

void start().catch((e) => {
  console.error(e);
  setStatus(String(e), "error");
});
