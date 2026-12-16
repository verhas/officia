# Import and export of definitions

A draft for discussion. Nothing of this is built.

Scripts get into Officia in three ways:

1. A user creates and edits them in the browser.
2. They are imported from a directory or a ZIP.
3. In development, Officia works on a directory, normally a git work copy, and
   writes every change back to it. The developer commits; Officia never runs
   git.

Scripts can be exported to a directory or a ZIP, in the same format.

## What it covers

A script is of little use without its workflow, which refers to forms as well.
So the format covers all definitions: scripts, workflows, form definitions and
action forms. It does not cover runs, filled forms, users or groups.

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

- It first shows what it would do: new, changed, unchanged, in conflict.
- Officia remembers the content of each object at the last import or export.
  When both the file and the object changed since, it is a conflict, and the
  user chooses which to keep.
- It is one transaction, done with the rights of the user who imports. Setting
  a policy needs change-policy.
- An object whose file is missing is reported, never deleted.
- It changes drafts only. Publishing stays a separate act with its own right,
  so importing a file never puts code in effect.

## Development mode

Only with `OFFICIA_DEV=1` and a configured directory.

- A save in the browser is stored in the database and then written to the
  file. If the file cannot be written, the user is told.
- Changes made to the files (an editor, `git pull`, another branch) are read
  at start and on request, by the rules of the import.
