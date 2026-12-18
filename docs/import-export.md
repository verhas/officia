# Import and export of definitions

Agreed on 2026-12-16. Export and import are built (`src/exchange.rs`); the
linked directory is not yet.

Scripts get into Officia in three ways:

1. A user creates and edits them in the browser.
2. They are imported from a directory or a ZIP.
3. Officia is linked to a directory, normally a git work copy, and writes
   every change back to it. Someone commits; Officia never runs git.

Scripts can be exported to a directory or a ZIP, in the same format.

## What it covers

A script is of little use without its workflow, which refers to forms as well.
So the format covers all definitions: scripts, workflows, form definitions and
action forms. It does not cover runs, filled forms, users, groups or the
entries of policies: those are for backup and restore, later.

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
  read. Files end in `.star` (scripts), `.workflow.json` (the workflow's
  draft), `.form.json` and `.action-form.json`. An object placed in several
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
