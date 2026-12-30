# Planned, not built

Ideas agreed to be done later, written down on 2026-12-20 so they are not
forgotten. Nothing here exists yet unless it says so.

## Login with a second factor

Built on 2026-12-21: password, sessions, TOTP set up with a QR code. See
[login.md](login.md); what is left is under
[Later: hardening](login.md#later-hardening).

## Settings

Two sets of key-value pairs, each arranged as a tree, such as `ui/theme` or
`mail/smtp/host`:

- **Global settings**, which administrators change in the browser.
- **Settings of each user**, mainly how the browser looks for them: theme,
  columns, sort orders. Today the pages keep such things in the browser's
  local storage, so they do not follow the user to another browser.

A sketch: `settings (path, value jsonb, description)` and
`user_settings (user_id, path, value jsonb)`, `path` like `ui/trees/columns`.

To decide:

- whether a user's value overrides a global one of the same path (likely:
  the user's value, else the global one, else the built-in default), and
  which ones a user may override;
- how values are checked: a JSON schema for each key?
- changes to global settings go into the activity log.

## Standing in for another user

- **Today**: an administrator can act in any user's name in development mode
  (the user switch at the top right), and the activity log shows
  `admin/paul`.
- **Planned**: a right **Can impersonate**, given in a policy entry like other
  rights. Like *change policy*, which may carry a list of the policies it may
  switch to, it carries a list: the users it may stand in for. Each user in
  the list has a flag that says when:
  - **always**, or
  - **when on vacation**: only while that user is marked as on vacation.
- Each user gets a flag **on vacation**, which they or an administrator set
  (perhaps with dates).
- While X stands in for Y, **Y's rights apply**, not X's: X sees and does what
  Y could. The activity log and the histories always show it as
  **X stand-in for Y**.
- What it is for: someone goes on vacation, and a colleague takes over their
  inbox and approvals.
- To decide:
  - where the entry lives: in a policy on each user, once users are objects
    in trees, or in one system policy;
  - whether anyone may stand in for an administrator;
  - whether god mode is off while standing in;
  - whether Y is told, and sees what was done in their name.

## Data on relations

Agreed on 2026-12-29. A relation may carry data of its own, as a form: a
*parent of* relation with "type: mother". The kind would name a form
definition, and each relation of it would hold the filled form. With that,
a relation can be edited, not only removed and made again; and a kind is
more often *parallel*, since two relations of it between the same objects
can say different things. Relation kinds are objects already
([forest.md](forest.md#relation-kinds-are-objects)), so the form can be a
field of the kind's definition, and the reference shows under *From the
content*.
