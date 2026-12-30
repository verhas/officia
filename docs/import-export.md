# Import and export of definitions

Agreed on 2026-12-16. Export and import are built (`src/exchange.rs`), and
the linked directory (`src/link.rs`).

Scripts get into Officia in three ways:

1. A user creates and edits them in the browser.
2. They are imported from a directory or a ZIP.
3. Officia is linked to a directory, normally a git work copy, and writes
   every change back to it. Someone commits; Officia never runs git.

Scripts can be exported to a directory or a ZIP, in the same format.

## What it covers

A script is of little use without its workflow, which refers to forms as well.
So the format covers all definitions: scripts, tests, workflows, form
definitions, action forms and [relation kinds](forest.md#relation-kinds-are-objects).
It does not cover runs, filled forms, users, groups, the entries of policies
or the relations between objects: those are for backup and restore, later.

## The format

Directories are folders. Each object is a file with a meta file beside it:

```
Workflows/
  _folder.json
  Purchase approval.workflow.json
  Purchase approval.workflow.json.meta.json
  check-amount.star
  check-amount.star.meta.json
```

```json
{ "id": "<object id>", "type": "workflow-script", "name": "check-amount",
  "policy": "Workflow designers" }
```

- **`id`** is the object's id and stays the same in every installation. A
  renamed or moved file is still the same object, and references from
  workflows to scripts and forms keep working.
- **`policy`** is the name of an access policy. Its entries are not in the
  file: they name groups, which differ between installations. When no policy
  has that name, the object takes the policy of its folder and the import
  says so.
- Groups in a workflow (hand-over) are written by name, for the same reason.

## Import

- It happens when a user with the right to import asks for it, never by itself.
- It first shows what it would do: new, changed, unchanged. It marks objects
  that were also changed in Officia since the last import or export.
- The file wins. Nothing is lost: the content it replaces stays as a version
  of the object.
- It is one transaction, done with the rights of the user who imports. Setting
  a policy needs change-policy.
- An object whose file is missing is reported, never deleted.
- It changes drafts only. Publishing stays a separate act with its own right,
  so importing a file never puts code in effect.

## As built

- **Export**: *Export definitions* on a folder, `POST /api/nodes/{id}/export`,
  gives a ZIP of the folder and the folders inside, with what the user may
  read. Files end in `.star` (scripts), `.test.star` (tests),
  `.workflow.json` (the workflow's draft), `.form.json`, `.action-form.json`
  and `.relation.json` (a relation kind's definition). An object placed in several
  of the folders is written once. Every directory has a `_folder.json` with
  its id, name and policy.
- **Import**: *Import definitions…* on a folder takes a ZIP or a directory
  (the browser sends its files). It needs the right **Import** on that
  folder, a built-in right that administrators got wherever they may change
  the policy. `POST /api/nodes/{id}/import/preview` runs the whole import in
  a transaction and rolls it back, so the preview is exactly what the import
  does; `POST /api/nodes/{id}/import` commits it, unless any item has a
  problem.
- A directory that only wraps everything, as when a folder is zipped with its
  name, is left out.
- **Folders** are found by the id in `_folder.json` inside the folder imported
  into, else by name, else made, with the named policy. An existing folder is
  renamed to match, but keeps its place and its policy.
- **Objects** are found by id, anywhere. Content, name and policy follow the
  files; content and name need write, a new policy needs change-policy. An
  object not yet in its folder is moved there from elsewhere in the imported
  folder, or else placed there too. Folders that take only some types are
  respected.
- A script that does not compile is imported with a note: publishing refuses
  it until it is fixed.
- A **relation kind** is checked as it comes, by the same trigger as in the
  browser. A file that changes a kind's name, names a type this
  installation does not have, takes a name another kind has, or switches
  *parallel* off while two objects are related twice is an error of that
  item: the preview shows why, and the import does not go ahead. A kind
  with a new id but a name that exists here is refused the same way, so two
  installations that made the same kind each on their own need one of them
  renamed or removed first.
- **Changed here**: `definition_sync` keeps a hash of each object's content as
  it was last exported or imported. The preview marks objects whose content
  changed since, as the files replace that change.
- Hand-over groups are written by name; a name with no group here is dropped
  from the state, with a note.

## A linked directory

A setting of its own, separate from `OFFICIA_DEV`: a production server whose
scripts are managed in git uses it too.

- **Starting is not synchronizing.** Only a new, empty database is filled from
  the directory at start. With an existing database a start reads nothing from
  it; after a `git pull`, someone presses *Import*.
- A save in the browser is stored in the database and then written to the
  file. If the file cannot be written, the user is told.
- A file that changed since Officia last read or wrote it is not overwritten:
  the save stays in the database and the user is told to import first.
  Otherwise a save after a `git pull` would put the old text back into the
  file, and the next commit would undo a colleague's change.

### As built

- **Settings**: `OFFICIA_LINK_DIR` (made when missing) and
  `OFFICIA_LINK_FOLDER`, the path of the folder from its tree, such as
  `Company` or `Company/Workflows`. Both or neither; the folder must exist,
  except on a new database. The format is that of an export of the folder.
- **Writing.** After every change through the API (not checks or previews),
  the folder is exported, as the system, and compared with
  `link_files`: the SHA-256 of each file as Officia last read or wrote it.
  - What Officia has not changed since is not touched, whatever is on disk.
  - A file is written (whole, by a rename) only when it is on disk as Officia
    left it, or when it was never there.
  - A file Officia no longer has (an item removed, renamed or moved) is
    removed, with directories left empty, only when it is as Officia left it.
  - Other files, such as `README.md` or `.git`, are never touched.
  - A file not written is reported once to the user whose save it was, in the
    `X-Officia-Link` header; every page shows it at the bottom. The folder's
    panel lists such files until they are solved, and `GET /api/link` too.
- **Importing.** *Import from the linked directory…* on the folder, or
  `POST /api/link/import` (with a `/preview`), reads the definition files of
  the directory (hidden files and directories left out) and imports them like
  any import, with the user's rights. It then notes the files as read, so the
  files that blocked a save are written again at the next change.
- **Start.** On a new database (no trees yet) the folder is made when missing
  and filled from the directory, as the system; then whatever differs is
  written out. That is also how an empty directory gets the folder's
  definitions. With an existing database nothing is read.
- **The sample data** gives its definitions the same ids in every database,
  so `just reset` with a linked directory fills the sample's own forms and
  workflow from the files instead of adding copies.
- File names follow the names of the items in Officia: a file renamed in git
  is written back under the item's name. Rename the item in Officia instead.
- A file removed in git is not written back while Officia's item is
  unchanged. An import lists its item as missing; remove the item in Officia
  to finish the removal.
- Linking another directory or folder forgets what was known of the files:
  a file that is already there and differs is then not overwritten.
