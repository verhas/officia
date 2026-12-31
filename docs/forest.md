# How the forest is stored

This document describes how Officia keeps its trees, the objects placed in them
and the access policies that control both, in PostgreSQL. The schema is in
[`migrations/`](../migrations), the queries in [`src/tree.rs`](../src/tree.rs)
and [`src/access.rs`](../src/access.rs).

## The picture

```
                    forest (one row) ── acl_id ─┐
                                                │
trees ──< nodes ──< leaves >── objects          │
          │  ▲        │           │             │
          └──┘        │           │             ▼
       parent_id      └─ acl_id ──┴── acl_id ──> objects of kind 'acl' ──< aces >── principals ── object_id ──> objects of kind 'principal'
                                                       ▲    │             │             │                  (groups and roles, placed by leaves)
                                                       └────┘ acl_id      └── rights ──> actions            └──< memberships
```

- A **tree** is a row in `trees`. Its folders are **nodes**. Each node belongs to
  exactly one tree and has at most one parent.
- A **leaf** puts one **object** into one node, under a name of its own. The
  leaf is the reference, the object is the content.
- An object can have any number of leaves, in one tree or in several. That is how
  the same documents appear in different trees with different navigation.
- Every object, node and leaf has a controlling **access policy** (ACL). An ACL
  is itself an object, so it has a controlling ACL too.

## Tables

### `trees`

| Column | Type | Meaning |
|---|---|---|
| `id` | uuid | Primary key |
| `created_at` | timestamptz | |

A tree has no name column. Its name is the name of its **root node**, so there
is one place to rename it and one rule for names.

### `nodes`

| Column | Type | Meaning |
|---|---|---|
| `id` | uuid | Primary key |
| `tree_id` | uuid | The tree. `on delete cascade` from `trees` |
| `parent_id` | uuid, null | The parent node; null only for the root |
| `name` | text | Shown to people. Not empty, at most 255 characters, not unique |
| `acl_id` | uuid | Controlling ACL |
| `created_at` | timestamptz | |

Constraints that keep the shape right:

- **Parent in the same tree.** `unique (tree_id, id)` plus the composite
  foreign key `(tree_id, parent_id) → nodes (tree_id, id)`. A node cannot point
  at a parent in another tree, because the pair would not exist.
- **Subtrees go with their folder.** That foreign key is `on delete cascade`:
  deleting a node deletes everything below it.
- **One root per tree.** The partial unique index `nodes_one_root` on
  `(tree_id) where parent_id is null`.
- **No cycles.** The trigger `nodes_check_move` runs before every change of
  `parent_id` or `tree_id`:
  - It refuses to move a node to another tree (error `OF003`).
  - It refuses to move a root, or to turn a node into a root (`OF002`).
  - It walks up from the new parent and refuses if it meets the node itself
    (`OF001`), so a folder cannot go into itself or below itself.
  - It takes a transaction-level advisory lock per tree first. Two moves that
    would each be fine alone but together form a cycle cannot run at the same
    time.

The server turns `OF001` to `OF003` into HTTP 409 with the trigger's message.

### `leaves`

| Column | Type | Meaning |
|---|---|---|
| `id` | uuid | Primary key |
| `node_id` | uuid | The folder. `on delete cascade` from `nodes` |
| `object_id` | uuid | The object. `on delete cascade` from `objects` |
| `name` | text | The name in this folder; may differ from the object's name and from other leaves of the same object |
| `acl_id` | uuid | Controlling ACL of the leaf, not of the object |
| `created_at` | timestamptz | |

`unique (node_id, object_id)`: the same object appears in a folder at most
once. Names may repeat; two leaves with the same name in one folder are fine as
long as they point at different objects.

### `objects`

The content: files, text, form data, form definitions, workflow definitions,
access policies and so on.

| Column | Type | Meaning |
|---|---|---|
| `id` | uuid | Primary key |
| `kind` | enum `object_kind` | How the content is stored: `file`, `blob`, `text`, `form`, `acl` or `principal` |
| `type` | text | What the object is for the business: `form-definition`, `form-data`, `file`, `note`, `workflow-instance`, `acl`… Free text matching `^[a-z][a-z0-9_-]*$`, so scripts can add types |
| `name` | text | The object's own name, used as the default name of new leaves |
| `owner_id` | uuid, null | The user who made it; null for objects the system made |
| `content_type` | text, null | MIME type |
| `bytes` | bytea, null | Content of `file` and `blob` |
| `text_content` | text, null | Content of `text` |
| `form_data` | jsonb, null | Content of `form` |
| `form_schema` | uuid, null | The form definition this data fills in |
| `acl_id` | uuid | Controlling ACL |
| `created_at`, `updated_at` | timestamptz | |

The check `objects_content` makes each kind carry exactly its own content
column. An ACL (`kind = 'acl'`) has no content column: its entries are rows in
`aces`. A group or role (`kind = 'principal'`) has none either: it is the row in
`principals` that points back at it. The checks `objects_acl_type` and
`objects_principal_type` keep the kinds and types together: `acl` with `acl`,
`principal` with `group` or `role`.

### `forest`

One row (`id` is always `true`) holding two system policies:

- `acl_id`, the forest's ACL. Write on it allows creating and deleting trees,
  and new trees start with this ACL on their root.
- `actions_acl_id`. Write on it allows adding, editing and removing custom
  actions.

### Access control tables

| Table | Columns | Meaning |
|---|---|---|
| `principals` | `id`, `kind` (`user`, `group`, `role`), `name`, `object_id` | Who can be granted rights. `unique (kind, name)`. A group or role has an object (`object_id`, `on delete cascade`); a user has none |
| `users` | `id` → `principals.id`, `username`, `password_hash`, `totp_secret` | A user *is* a principal with the same id. A trigger creates the principal when a user is inserted and keeps its name in step with the user name |
| `memberships` | `group_id`, `member_id` | A group or role contains users, groups and roles. A trigger refuses users as containers (`OF004`) |
| `aces` | `acl_id`, `position`, `principal_id`, `rights` | The entries of an ACL, in order. `rights` is a non-empty list of action names; the trigger `aces_check` refuses names not in `actions` (`OF007`) |
| `actions` | `name`, `title`, `description`, `builtin` | What an entry can grant. See [Actions](#actions) |

Two principals have fixed ids that the server knows:

| Id | Principal | Meaning |
|---|---|---|
| `00000000-0000-0000-0000-000000000001` | group **Everyone** | Every user, without membership rows |
| `00000000-0000-0000-0000-000000000002` | group **Administrators** | Granted everything by the system ACL |

The **system ACL** `00000000-0000-0000-0000-0000000000a1`, named *Administrators
only*, gives Administrators every built-in right, and publish. It controls itself, and
the built-in groups and roles are under it.

Groups and roles are objects so they can be placed in trees and protected like
everything else; see [Groups and roles](#groups-and-roles).

The trigger `acl_id_check` on `objects`, `nodes`, `leaves` and `forest` refuses
an `acl_id` that does not point at an ACL (`OF005`). An object may control
itself only if it is an ACL. ACLs in use cannot be deleted
(`on delete restrict`).

## Access policies

An access policy has a name and an ordered list of nameless entries. Each entry
says that one principal holds some of the actions in the `actions` table. There is no deny: what
a user may do is the union of every entry that names the user, any group or
role the user belongs to (directly or through other groups), or Everyone.

The six built-in actions mean different things for different things:

| Action | On a tree or node | On a leaf | On an object |
|---|---|---|---|
| **read** | See it and list its children | See the leaf: its name and that it is there | Open the content |
| **write** | Add and remove children; rename the node | Rename the leaf | Change the content |
| **delete** | Remove it from its parent | Remove the leaf from its node | Delete the object (groups now; other objects to come) |
| **change-policy** | Put it under another ACL | Put the leaf under another ACL | Put the object under another ACL |
| **hand-over** | — | — | Propose a new owner |
| **accept-ownership** | — | — | Be proposed as owner, and take it over |

A tree's rights are its root node's rights. Changing which ACL controls a thing
needs change-policy on that thing and read on the new ACL. Changing an ACL's
entries is changing the ACL's content, so it needs write on the ACL itself, that
is, write granted by the ACL that controls it.

### Where change-policy may switch to

An entry that grants change-policy may also limit where its holders switch
things to (`aces.policy_targets`). The list names policies and
folders; a folder stands for every policy in it or below it, so "Access
policies / Finance" covers Finance's policies, new ones included. No list (null)
means any policy, as before; an empty list, or a list on an entry without
change-policy, is refused.

Switching a thing from policy X to Y is allowed when one of X's entries that
applies to the user (directly, through a group at any depth, or through a role
on the object, such as Owner) grants change-policy and has no list, or lists Y
or a folder holding Y. Rights only allow, so whatever is not listed is out:
"to Y and Z, but not H, K or L" is the list Y, Z. Reading Y is still needed.
Administrators' entries carry no list, and god mode is never limited.

The rule applies wherever a policy is switched: the Change… button for a
folder, an entry or a document; "every folder and entry inside", where each
item inside is checked against its own policy; filing from the inbox with the
folder's policy; and import.

`GET /api/{nodes|leaves|objects}/{id}/acl` lists the policies the user may
switch the thing to (`current`, `limited`, `acls`), which is what the dialog
offers. `GET /api/acl-folders` lists the folders that hold policies, to name as
targets. In the policy editor a row under each entry with change-policy sets
the list: *any policy* or *only to…* with policies and folders. The activity
log shows the lists when it compares a policy's entries before and after a
change.

In the sample data, Finance may switch what "Finance team" controls only to
the policies in Access policies / Finance.

### Groups of groups

A group's members are users and groups. Membership is followed to any depth for
policy entries, hand overs, group offers and the people a workflow step offers
a run to. Name a group for what it is for: the sample *Approval authority* has
Finance and Managers as members; the sample purchase workflow hands a request
to it, and the Purchases policy lets it approve.

### Actions

The `actions` table lists what an entry can grant:

| Column | Meaning |
|---|---|
| `name` | The key stored in `aces.rights` and checked by code and scripts: `^[a-z][a-z0-9_-]*$`, at most 63 characters. Fixed once made |
| `title`, `description` | Shown to people, in the policy editor |
| `builtin` | True for `read`, `write`, `delete` and `change-policy` |

- **Built-in actions** are what the core enforces. The trigger
  `actions_guard` refuses to change or remove them (`OF006`).
- **Custom actions** are for scripts. The core stores and grants them but never
  checks them itself; a workflow script asks whether the user holds, say,
  `approve` on an invoice before letting them sign it off. The sample data
  grants Managers `approve` in the *Finance team* policy.
- **A custom action's name never changes**, because scripts refer to it. Its
  title and description can change.
- **Removing a custom action** removes it from every entry. An entry left with
  no action at all is removed.
- `GET /api/objects/{id}/rights` returns the actions the acting user holds on
  an object, built-in and custom. That is the question a script asks.

When the system itself acts (seeding, tests), it holds every action in the
table.

### Object types

Every object has a `type`, a foreign key into `object_types`
(`name`, `title`, `description`, `builtin`). `object_type_actions`
(`type_name`, `action_name`) lists the **custom** actions that make sense for a
type, such as `approve` for a filled form. The built-in actions apply to every
type and are never listed; the trigger `object_type_actions_check` refuses them
(`OF007`).

- **Built-in types** (note, file, form-definition, form-data,
  workflow-definition, workflow-instance, acl, group, role, relation-kind) cannot be renamed
  or removed (`object_types_guard`, `OF006`). Their action lists can change.
- **Custom types** are added by users. A type some object has cannot be
  removed. Removing an action takes it off every type (`on delete cascade`).
- Creating an object with an unknown type is refused.
- Managing types needs the same right as managing actions: write on
  `forest.actions_acl_id`.

The list is a hint, not a limit: the access policy editor shows the built-in
columns always, and a custom action only when an entry grants it, when a type
of an object the policy controls lists it, or when the user picks a type to
show. `GET /api/acls/{id}` returns `object_types` for that. Forms designed on a
type will use the same list to offer the user what they may do.

### Opening actions

`object_type_openers` (`type_name`, `position`, `title`, `mode`, `handler`)
lists, in order, how an object of a type opens. `mode` is `read` or `write`:
the right the user needs on the object. `handler` names browser code:

| Handler | Opens | Fits kind |
|---|---|---|
| `form-designer` | the form designer on the stored schema, saving back | form |
| `form-preview` | the designer's *Try it* tab, without saving | form |
| `text-editor`, `text-view` | text in an editor or read only | text |
| `form-fill`, `form-view` | a filled form in the form it fills in: answers editable and saved back, or shown disabled | form data with `form_schema` |
| `data-editor` | the JSON in an editor | form |
| `data-view` | the data as labelled, nested values, with the raw JSON folded away | any |
| `file-open`, `download` | the content in a tab, or as a download | file, blob |
| `acl-editor`, `group-editor` | the policy or member editor; read mode is view only | acl, principal |
| `relation-kind-editor` | the editor of a relation kind; without write, view only | form |

The first action the user may perform and whose handler fits the object is the
default: double click runs it. The others are buttons in the details panel.
When there is none, the object is shown with `data-view` and a warning that
says why: the type is not defined, it has no opening actions, none fits, or the
user lacks the rights. The built-in types come with opening actions;
`PUT /api/types/{name}` with `openers` changes them.

An object's type can be changed later with `PUT /api/objects/{id}/type`
(*Change type…* in the browser). It needs write, and the type must fit how
the content is stored: text can be a note, form data a workflow, form
definition, filled form or workflow run, and custom types fit any content.
Policies, groups and roles keep their types.

A filled form names the form definition it fills in with `form_schema`.
`PUT /api/objects/{id}/form` `{form_schema}` sets it; it needs write on the
data and read on the definition, which must have the type `form-definition`.
`GET /api/objects/{id}/form` serves that definition to whoever may read the
data: whoever may see the answers may see the questions. Filled forms open
with *Fill in* (write) or *View* (read); data without a form falls through to
the JSON editor and viewer.

`PUT /api/objects/{id}/content` replaces the content of a text object (a JSON
string) or a form object (any JSON). It needs write on the object.

### Groups and roles

A group or role is two rows: a principal, which entries name and memberships
link, and an object of kind `principal` with type `group` or `role`, which
leaves place in trees. Groups say who people are (Sales) and have members.
**Roles have no members**: a role is a relation between a user and one
object.

- **Owner.** The built-in role Owner: the user who owns the object has it.
- **Form roles.** Any other role has a key, its name in lower case with other
  characters turned into `_` (Approver → `approver`). A filled form whose
  field with that key names a user (a *Role* field in the designer) or a list
  of users (*Roles (one or more)*) gives them the role on that object. A form
  cannot have a field keyed `owner`.
  In the designer the form names the role: a Role field's key is the role
  name, editable like any key, and the designer says whether a role with that
  key exists yet. Only top-level fields give roles; one inside a section or
  table does not.

An entry for a role in an ACL gives its rights, on each object the ACL
controls, to whoever has the role on that object. The `can_obj!` and
`rights_obj!` macros add that to the checks on objects; folders and leaves
have no roles. Adding members to a role is refused (OF008).

### The inbox

The inbox (`inbox_notices`) keeps an entry per hand over and per owner set by
an administrator. A hand over rolled back before anyone took it (cancelled,
declined, replaced by an offer to someone else, ended by a workflow step or
by the Trash) takes its entry with it. Other entries stay until the user
removes them
(`DELETE /api/inbox/{id}`); removing one never touches the object. Once the
user owns the object, `POST /api/inbox/{id}/move` `{node_id}` files it: the
object leaves every folder it was in and is placed in that folder. It needs
write on the folder. The new entry takes the folder's policy; the object keeps
its own. A Finance document handed to Production for review or advice stays a
Finance document, under the Finance policy, while it sits in a Production
folder. With `"take_policy": true` the object takes the folder's policy too;
that needs change-policy on the object, and the page offers it as a checkbox
only to those who have it (`can_change_policy` in the inbox). This is how what
was handed over from Sales reaches Finance without either department making a
shared folder. On the page the owner may also drag an entry from the inbox onto
a folder in the tree on the left; when they may change the document's policy,
a short dialog asks whether to give it the folder's policy as well.

Removing an entry is called *Dismiss* on the page: it takes only the notice
away. An offer to a group leaves every member's inbox once someone takes it
over; the page reloads the inbox every 20 seconds and when its window gets
the focus again, so an offer someone else took does not linger there.

### Hidden and tracked form fields

A field `X` of a form definition, at any level (inside sections, repeating
sections and table rows too), may have two technical companions, next to it,
which the designer adds with *Hidden until the workflow shows it* and *Record
who last changed it*:

- `X_visible` (boolean, false until set): X is not shown when filling in or
  viewing the form until it is true. Workflows will set it; until they exist,
  administrators can, with `PUT /api/objects/{id}/visible/{path}` and body
  `true` or `false`; the path is dotted, like `approved`, `supplier.vat` or
  `items.0.price` (each row of a table has its own visibility).
- `X_filled_by` (string): who last changed X, written by the server on every
  save that changes X: the user's name, or `login/user` when an administrator
  acts in the user's name.

Saving a filled form never changes either of them, nor the value of a hidden
field, whatever the request sends: they are taken from the stored version.

Each row of a table or repeating section carries a hidden `_id` (the page
gives new rows one; the server gives one to a row without). A row is matched
with the stored row of the same id wherever it moved; a row repeating an id
already used in the same save is new and gets a fresh id, so copying a row
cannot copy its signatures. Rows stored before ids existed are matched by
position once. A row can be named by its id when showing a field:
`items.<_id>.price`.
So a tracked approval was made by the user it names, even if a policy lets
others write the form.

### Object history

Before an object row changes or is deleted, a trigger copies the old row to
`object_history`: the same columns as `objects`, plus `replaced_at` (when the
new version was made, or the object deleted) and `history_id`. The history
has no foreign key, so it outlives the object. In the activity log, *Changes*
on an entry shows each involved object before and after that action: name,
type, owner and policy; changed form fields, key by key; a line diff for text.
The entries of a policy and the members of a group have their own history
tables, `aces_history` and `memberships_history`, filled the same way. Saving a
policy or a group replaces all its rows in one transaction, so rows with the
same `replaced_at` are the whole old set; *Changes* lists the entries and
members removed and added.

Columns added to `objects` later must be added to `object_history` in the
same position, before `replaced_at`, since the trigger copies by position.

### God mode

An administrator can switch on god mode in the top line of the Trees page.
While it is on, the browser sends `X-Officia-God: 1` and the server lets the
administrator past every access policy, as it does for the system, so a policy
change that locked them out can be undone without touching the database.
Membership of Administrators decides, not a policy, so no policy can take god
mode away. It is not available while acting as a user who is not an
administrator. The page turns red while it is on, and the activity log marks what
was done in god mode.

### Types in a folder

A folder may list object types (`nodes.types`). New items are offered in that
order, the first one chosen already; without a list, the browser offers the
often used types first. With `nodes.types_only`, the folder takes only those
types: triggers refuse placing any other object there, however it is done
(making, uploading, moving, linking, duplicating, filing from the inbox), and
refuse changing the type of an object in it to another. What is in the folder
when the limit is set stays. The limit is a rule of the folder, not a right,
so it holds for administrators too, in god mode as well; they can change it.

Changing the list needs change-policy on the folder. A new folder starts with
the settings of its parent.

### Markdown notes

The type `markdown-note` is text shown formatted. `web/common/markdown.js`
renders it in the browser. HTML in a note shows as text, and links lead only
to web pages, mail addresses and this site. *Link to an object…* in the
editor writes `[name](/o/<id>)`, a link that stays when the object moves;
the object is searched by name or found by browsing the folders, starting
in the note's own folder.

## Relations

Any two objects can be related: an invoice *belongs to* a contract, a
project is the *parent of* a subproject. A relation shows on both objects,
each with its own name, so a **relation kind** has two: `title`, what the
first object is to the second (*contains*), and `inverse_title`, what the
second is to the first (*contained by*). A kind that reads the same both
ways (*related to*) has the same name twice. A kind may take only some
types as its first or its second object; the database checks it (OF011).

A kind relates the same two objects **once**, unless it is **parallel**:
an invoice belongs to a contract once, but a document may be *commented on*
many times by the same person. A kind with the same name on both sides
relates two objects once either way round (OF012). A kind can be made
parallel at any time; it stops being parallel only when no two objects are
related by it more than once. That matters most once relations carry data
of their own.

Workflow scripts read relations (`run.related`, `related(x)`), and make and
remove them in a step (`relate`, `unrelate`) with the rights of the user who
acts: see [scripts.md](scripts.md#relations). Queries along several
relations at once are drafted in [plans.md](plans.md#relation-queries).

### Relation kinds are objects

A kind is an object of the built-in type **Relation kind**
(`relation-kind`), kept in a folder like a form or a script; the sample
data keeps them in *Company / Relation kinds*. So a kind has an access
policy, appears in the activity log and its history, moves with its
folder, is exported and imported as a `.relation.json` file, and goes to the
Trash. Its content is form data:

```json
{"name": "belongs-to", "title": "belongs to", "inverse_title": "has",
 "description": "An offer, order or invoice under a contract.",
 "from_types": [], "to_types": [], "parallel": false}
```

`name` is how scripts and the API name the kind; it is fixed once made.
The object's own name is only what the folder shows (*belongs to / has*).
The trigger `relation_kind_sync` checks the content on every insert and
update, whatever writes it (the editor, `PUT /api/objects/{id}/content`, an
import), and keeps the table `relation_kinds` in step with it: one row per
kind object, `object_id` pointing back, so relations point at a kind by
name and the database checks them. A bad definition is refused (OF013):
a name that is not lower-case letters, digits, `_` and `-`; no title; an
unknown type; a changed name. A name another kind has, or switching
*parallel* off while two objects are related twice, is a conflict (OF012).
A kind cannot be duplicated (its name is its own), and an object cannot
change its type to or from Relation kind. A removed type leaves the kinds
that named it, in their content too.

| A kind's object is | Its relations | New relations by it |
|---|---|---|
| in a folder | shown | made, by those who may read the kind |
| in the Trash (its last place deleted) | stay, shown | refused (409) until it is put back |
| deleted for good | deleted with it, kept in `relations_history` | the kind is gone |

**Deleting for good** needs delete on the kind's object:
`DELETE /api/relation-kinds/{name}`. A kind in use is refused (409, saying
how many pairs of objects it relates) unless `?with_relations=true` is
given; the answer is `{relations_deleted}`. In the browser *Delete for
good…* in the kind's editor, or × in the *Relations* dialog, says first how
many relations go, and the button says it again (*Delete it and 2
relations*); a kind nothing uses is deleted after a plain confirmation.
Deleting the place of a kind in use warns too: the kind goes to the Trash,
its relations stay, and no new ones are made until it is put back.

| Table | What it holds |
|---|---|
| `relation_kinds` | `name`, `title`, `inverse_title`, `description`, `from_types`, `to_types` (empty: any type), `parallel`, `object_id`: the kind's object, kept in step by `relation_kind_sync` |
| `relations` | `kind`, `from_id`, `to_id`, who made it and when; `parallel`, copied from the kind for the partial unique index `relations_once` |
| `relations_history` | removed relations, with `replaced_at` |

**Rights.** A relation is a fact about both objects, so the rule is the
same on both sides: making or removing one needs **read** and **relate** on
both objects. Relate is a built-in right; administrators have it where they
have write, and a policy can grant it without write, so that people relate
objects they may not change. Using a kind needs read on its object; making
one needs write on its folder, changing it write on it, and deleting it for
good delete on it, as for any object. Relations go with their objects when
an object is deleted for good.

**Where they show.** The info panel of an object lists its relations under
*Related*, each with the other object's name and the name of the relation
as read from this object; a click goes to the other object, × removes the
relation, *Relate to…* (also in the right-click menu) makes one. The dialog
lists every kind as a pair, one side per column: *this belongs to …* or
*this has …*; the side this object's type cannot take is greyed. With more
than six kinds a filter narrows the list by either name, and the kinds used
last come first, the very last one chosen already. Below, choose the other
object: type a part of its name, or its id, to search; or, with nothing
typed, browse the folders as in the tree. Browsing starts in the folder of
this object; a click opens a folder, the path above goes back up, and so
does Backspace in the empty search box. Browsing lists only objects the chosen
side takes and the user may relate, and says how many others are there. How it is related and to which object are chosen in any
order: changing one keeps the other. A side that does not take the object
chosen is struck through, and the sentence says why *Relate* waits. The sentence at the bottom says what will be
made, and only *Relate* makes it. Relations to objects the user may not
read are only counted. A relation is not edited: remove it and make
another.

**References from the content** show there too, under *From the content*,
read-only: a filled form *fills in* its form definition, a run *follows*
its workflow, *has the form* and *has attached*; a workflow *uses* its
scripts and forms; any object *refers to* (a note or a test: *mentions*)
the objects whose ids are in its content, and the other side reads *used
by*, *filled in by*, *referred to by*, *mentioned in*. The ids in an
object's content are kept in the generated column `objects.refs`, indexed,
so the other side is found quickly.

**Scripts** see the relations of a run's main form as `run.related`
([scripts.md](scripts.md)); tests make them with `fake.related`.

Export and import carry relation kinds, as `.relation.json` files
([import-export.md](import-export.md)), but not relations; relations are
for backup and restore, later. Relations may get form data of their own
later (a *parent* relation with "type: mother"; see
[plans.md](plans.md#data-on-relations)).

### Ids and links

An object's id never changes: not when it is moved or renamed, and not
through export and import, which keep it in the `.meta.json` beside each
file. So references are made by id: workflows name their scripts and forms
by id, a test may name its script as `script("<id>")` (*Insert script…* in
the test editor writes it), and every object has a **permanent link**,
`/o/<id>`, shown in its info panel (*Copy*) and the right-click menu (*Copy
link*). The link opens the trees at a place of the object the user may see
and opens it. Import finds objects by id anywhere, so importing the same
files into a second folder moves or updates the objects, it does not copy
them.

### Activity log

Every request through the data API that changes something writes a row to
`activity_log` (a middleware, `src/audit.rs`, so no handler can forget):
when, who was logged in (the session), in
whose name they acted (`X-Officia-User`; only administrators act as others, and only in development),
the action named from the route, the result status (refusals are logged
too), and the ids involved: those in the path and, for creations, those in the
response. Names are copied so the log outlives deleted users. Reads are not
logged. Administrators browse it in the Trees page (Log), go to what an entry
involves, and filter by user or object.

### Users and principals

A user is a principal with the same id. Triggers keep them in step: adding or
renaming a user writes its principal (0004), and deleting a user deletes its
principal (0013), which takes its memberships and the policy entries naming it
along. Deleting the principal deletes the user, through the foreign key.

Only administrators add and delete users and set passwords. A user who owns
objects is deleted only when their objects go to another user
(`?owner_to=`); the last administrator is never deleted. Roles, too, are made,
changed and deleted by administrators only. Groups are ordinary objects:
whoever their policy gives write changes their members. In the sample data,
the policy *Managers edit groups* lets Managers keep Sales and Finance up to
date.

### Owners and hand over

Every object has an owner (`objects.owner_id`), the user who made it; the
system's own objects have none. Ownership passes in two steps:

1. Someone with the right **hand-over** proposes a user who has the right
   **accept-ownership** on the object (`POST /api/objects/{id}/handover`
   `{user_id}`; `GET` lists who may accept). This sets `proposed_owner`,
   `proposed_by` and `proposed_at`. The object appears in that user's inbox
   (`GET /api/inbox`) besides its usual places.
2. The proposed owner **takes it over** (`POST /api/objects/{id}/takeover`).
   The right is checked again at that moment, so someone who lost it since
   cannot. The owner changes and the proposal is cleared.

An object can also be offered **to a group** (`{group_id}` instead of
`{user_id}`; table `group_offers`). It is in the inbox of every member, other
than the owner, who may accept it. The first to take it over owns it, and it
leaves the others' inboxes. The offer belongs to the group: someone who joins
sees it, someone who leaves does not. Removing it from the inbox hides it from
that member only; members do not decline for the group. An object is offered to
one user or to one group, never both: a new offer replaces the old one.

A workflow run and its main form that are offered to the same user or group
are taken over together.

`DELETE /api/objects/{id}/handover` rolls back a hand over nobody has taken
yet: whoever may hand over cancels it, the proposed owner declines it. The
offer leaves the inbox. Deleting the object's last place does the same
([the Trash](#the-trash)). Administrators set the owner directly with
`PUT /api/objects/{id}/owner` `{user_id}`. The new owner gets a notice in their
inbox (table `inbox_notices`), which they dismiss with `DELETE /api/inbox/{id}`. Both are built-in actions, like
read and write: they apply to every object and always show in the policy
editor. Grant them, usually to Owner (hand-over) and the team
(accept-ownership).

Because a group is an object, its ACL controls who may manage it:

| Action | On a group or role |
|---|---|
| read | See its members (a role: its key) |
| write | Rename it; add and remove members (groups only) |
| delete | Delete the group itself |
| change-policy | Put it under another ACL |

- **Deleting a group** deletes its object. Through `on delete cascade` that
  removes the principal, its memberships both ways, every entry that names it,
  and its leaves in every tree. This is the first case of deleting an object
  rather than a leaf. The delete key in a folder still only removes the leaf.
- **Built-in principals.** Everyone, Administrators and Owner cannot be renamed or
  deleted. Everyone takes no members: every user belongs to it implicitly.
  Administrators always keeps at least one member, so nobody locks the system
  out by emptying it.
- **Names are unique per kind:** there can be a group and a role both called
  Auditors, but not two groups.
- **New groups and roles** are made in a folder like any item. They take the
  folder's ACL. The sample data files them in a tree *People*, with folders
  *Groups* and *Roles*.

### How the rules combine

- **Hidden means absent.** Rows the user may not read are left out of every
  list, every count and every path. Asking for one by id answers 404, the same
  as for something that does not exist, so ids cannot be probed. A visible
  thing without the needed right answers 403.
- **A leaf is not its object.** A user who may read a leaf but not its object
  sees the leaf's name, and nothing about the object: no type, size, date or
  content. The rights on a leaf never control the object.
- **Parents gate children.** A child shows only when the user may read both the
  parent (to list it) and the child (to see it).
  - Path crumbs through a folder the user may not read show `…`.
  - A deep listing does not descend into such folders.
- **Removing needs both sides.**
  - Removing a leaf or a folder needs delete on it and write on the folder it
    leaves.
  - Moving needs those plus write on the target.
  - Deleting a folder or a tree also needs delete on everything inside, hidden
    or not. Otherwise it is refused, and `GET /api/nodes/{id}/stats` reports
    how many items are in the way.
- **A target you can see answers 403 before anything else.** Changing a
  policy without change-policy is "you may not", even if the user could not
  read the new policy either.
- **New things start like their folder.** A new folder, leaf or object takes
  the ACL of the folder it is created in. A leaf made by *Also place in…* takes
  the ACL of its new folder. A moved folder or leaf keeps its own ACL.
- **No self lockout.** A change to an ACL's entries is refused if the user
  making it would lose write on that ACL.

### How checks run

Checks run inside the SQL that reads the rows, not after it, so a user never
receives a row they may not read. `src/access.rs` defines two SQL fragments
used throughout `src/tree.rs`:

- `can!(acl, right, $p)` is true when the principal ids in parameter `$p` hold
  `right` on the ACL in column `acl`:

  ```sql
  ($p::uuid[] is null or exists (
      select 1 from aces ace_
      where ace_.acl_id = <acl> and ace_.principal_id = any($p)
        and '<right>' = any(ace_.rights)))
  ```

- `rights!(acl, $p)` is the sorted array of rights those principals hold.

The principal ids are worked out once per request: the user, the closure of
their memberships (a recursive query with `union`, so cycles end), and
Everyone. A null array is the system itself, which passes every check. It is
used for seeding and tests.

## Common queries

**A folder's children,** for one level of a file manager, uses the index
`nodes_children (parent_id)`:

```sql
select * from nodes where parent_id = $1 order by lower(name), name, id;
```

**The path to a folder** walks up the parent links:

```sql
with recursive up as (
    select id, parent_id, name, 0 as depth from nodes where id = $1
    union all
    select n.id, n.parent_id, n.name, up.depth + 1
    from nodes n join up on n.id = up.parent_id
) select id, name from up order by depth desc;
```

**A subtree** walks down the same way, starting at the node and joining on
`n.parent_id = sub.id`. Deep listings, delete statistics and recursive ACL
changes use it.

**Every place an object appears** starts from `leaves where object_id = $1`
(index `leaves_object`) and walks up from each leaf's node to build its path.

**Moving** a folder is one `update nodes set parent_id = …`; moving a leaf is
one `update leaves set node_id = …`. A move of several items runs in one
transaction, so either all of them move or none does.

## Deleting

Deleting in a tree removes **places**, never content:

| Deleting | Removes | Leaves alone |
|---|---|---|
| A leaf | That leaf | The object, and every other leaf of it |
| A folder | The folder, its subfolders and all their leaves | The objects |
| A tree | The tree, all its nodes and leaves | The objects |

An object whose last leaf is gone still exists, and goes into the **Trash**.

### The Trash

The Trash (table `trash`, `src/trash.rs`) holds the objects that lost their
last place. It keeps the name of that place, its folder while the folder
exists, who deleted it and when. Deleting a leaf, a folder or a tree puts
there, in the same transaction, every object that has no leaf left.

- **A hand over is rolled back.** A hand over of the object that nobody has
  taken yet ends, and leaves the inbox of the user or the group it was
  offered to. For a workflow run or its main form, the hand over of the
  other one ends too: they are handed over and taken over together. Once
  someone has taken the object over, nothing new happens: it goes into the
  Trash with its new owner, and who may delete its places is up to their
  policies, as always.
- **Nothing in the Trash is handed over.** Offering it to a user or a group
  is refused (409, "it is in the Trash"), and so is a workflow step
  that would hand the run over. A hand over and a delete that meet are
  serialised on the object's row: either the take over comes first and the
  owner has changed, or the offer is gone when it is looked for.
- **Who sees it.** `GET /api/trash` lists what the user deleted and what they
  own, newest first; god mode sees all of it. The folder is shown only to
  those who may read it.
- **Putting it back.** `POST /api/trash/{id}/restore` `{node_id}` places it
  into a folder, under its last name. It needs write on the folder, and the
  user's Trash must hold it. The place takes the folder's policy; the object
  keeps its own. Placing an object anywhere, by any means, takes it out of
  the Trash (trigger `leaves_leave_trash`).

On the tree page the Trash is at the bottom of the forest: *Put back* returns an object to
its folder, *Move to folder…* or a drag onto a folder puts it elsewhere. The
Trash cannot be emptied yet; deleting objects for good is to come.

Deleting an **object** is a separate operation, governed by delete
on the object's own ACL. So far only groups and roles can be deleted that way.
The `on delete cascade` from `objects` to `leaves` removes the object's leaves
in every tree with it.

## Why an adjacency list

Each node stores only its parent. The alternatives were considered:

- **Materialised paths** (`/a/b/c`) and **ltree** make subtree queries one
  index scan. But moving a folder rewrites the path of everything below it,
  and folder names are not unique, so they cannot be the path.
- **Nested sets** read subtrees fast and make every insert and move rewrite
  much of the tree.
- **A closure table** answers ancestor and descendant questions directly, at
  the cost of O(depth) rows per node to keep in step on every move.

A file manager mostly reads one level at a time and moves things often.
The adjacency list makes both a single-row operation. Recursive queries for
paths and subtrees are fast at the depths people build by hand.
