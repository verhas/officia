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
       parent_id      └─ acl_id ──┴── acl_id ──> objects of kind 'acl' ──< aces >── principals
                                                       ▲    │                          │
                                                       └────┘ acl_id                    └──< memberships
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
| `kind` | enum `object_kind` | How the content is stored: `file`, `blob`, `text`, `form` or `acl` |
| `type` | text | What the object is for the business: `form-definition`, `form-data`, `file`, `note`, `workflow-instance`, `acl`… Free text matching `^[a-z][a-z0-9-]*$`, so scripts can add types |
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
`aces`. The check `objects_acl_type` keeps `kind = 'acl'` and `type = 'acl'`
together.

### `forest`

One row (`id` is always `true`) with the forest's `acl_id`. Write on it allows
creating and deleting trees, and new trees start with this ACL on their root.

### Access control tables

| Table | Columns | Meaning |
|---|---|---|
| `principals` | `id`, `kind` (`user`, `group`, `role`), `name` | Who can be granted rights. `unique (kind, name)` |
| `users` | `id` → `principals.id`, `username`, `password_hash`, `totp_secret` | A user *is* a principal with the same id. A trigger creates the principal when a user is inserted and keeps its name in step with the user name |
| `memberships` | `group_id`, `member_id` | A group or role contains users, groups and roles. A trigger refuses users as containers (`OF004`) |
| `aces` | `acl_id`, `position`, `principal_id`, `rights` | The entries of an ACL, in order. `rights` is a non-empty subset of `{read, write, delete}` |

Two principals have fixed ids that the server knows:

| Id | Principal | Meaning |
|---|---|---|
| `00000000-0000-0000-0000-000000000001` | group **Everyone** | Every user, without membership rows |
| `00000000-0000-0000-0000-000000000002` | group **Administrators** | Granted everything by the system ACL |

The **system ACL** `00000000-0000-0000-0000-0000000000a1`, named *Administrators
only*, gives Administrators read, write and delete. It controls itself. The
migration put everything that existed before access control under it.

The trigger `acl_id_check` on `objects`, `nodes`, `leaves` and `forest` refuses
an `acl_id` that does not point at an ACL (`OF005`). An object may control
itself only if it is an ACL. ACLs in use cannot be deleted
(`on delete restrict`).

## Access policies

An access policy has a name and an ordered list of nameless entries. Each entry
says that one principal holds some of the three rights. There is no deny: what
a user may do is the union of every entry that names the user, any group or
role the user belongs to (directly or through other groups), or Everyone.

The three rights mean different things for different things:

| Right | On a tree or node | On a leaf | On an object |
|---|---|---|---|
| **read** | See it and list its children | See the leaf: its name and that it is there | Open the content |
| **write** | Add and remove children; rename the node | Rename the leaf | Change the content |
| **delete** | Remove it from its parent | Remove the leaf from its node | Delete the object (not implemented yet) |

A tree's rights are its root node's rights. Changing which ACL controls a thing
needs write on that thing and read on the new ACL. Changing an ACL's entries
needs write on the ACL itself, that is, on the ACL that controls it.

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

An object whose last leaf is gone still exists; nothing in a tree reaches it
any more. Deleting an **object** will be a separate operation, governed by
delete on the object's own ACL. It is not implemented yet. When it is, the
`on delete cascade` from `objects` to `leaves` removes the object's leaves in
every tree with it.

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
