# Officia

Officia is an ERP core for small and medium businesses. People do the work;
Officia keeps it moving. Workflows and forms are clicked and dragged together,
access policies decide who may do what, and where a rule needs more than
that, an AI agent writes the few lines of script it takes.
Its site: [verhas.github.io/officia](https://verhas.github.io/officia/).

The name is Latin for "duties, services", the plural of *officium*. The core is
a set of general services: users, rights, objects, forms, folders, inboxes
and workflows. Each business puts its own duties together from them.

Status: early design. The server starts, sets up its database and serves the
[form designer](web/form-designer/index.html) and the [tree browser](web/trees/index.html)
with its API. Users log in with a password and, once they set it up, a code
from an authenticator app ([docs/login.md](docs/login.md)). Administrators
and users change what the application lets them on the settings page
([docs/settings.md](docs/settings.md)). AI agents such as Claude Code connect over MCP,
approved by their user with OAuth, and work with that user's rights
([docs/mcp.md](docs/mcp.md)).

## Idea

- **People do the work.** A business process is carried out by people: they
  fill in, check, approve and hand over. Officia shows each of them what
  waits for them, what they may do now, and why something is not offered.
- **Clicked together.** Workflows are drawn in the
  [workflow designer](web/workflow-designer/index.html), forms dragged into
  shape in the [form designer](web/form-designer/index.html), and rights given
  with access policies. Hand-overs, the policy of each state and the action
  forms need no code; most processes need nothing else.
- **Scripts as the last resort, written by an AI agent.** Some rules cannot be
  clicked together: nobody decides on their own request, a second approver is
  someone else. Many companies need such rules, each to its own taste, so they
  are not built in: the samples show them (four eyes on supplier invoices is
  five lines), and each installation writes its own. Such a rule is a short [Starlark](https://github.com/bazelbuild/starlark)
  script, usually a few lines, with tests that read like the rule. People
  describe what they want in an **AI brief**, in their own words; an AI agent
  connected over MCP reads it and makes the forms, the workflow, the policies
  and the scripts with their tests ([docs/mcp.md](docs/mcp.md#ai-briefs)).
  Starlark is deterministic and sandboxed, so scripts can be trusted with
  business data without being trusted with the machine.
- **One process.** A monolithic Rust server holds the data, runs the workflows
  and their scripts, and serves the static web client (HTML, CSS,
  JavaScript). A small company should be able to run it without a platform
  team.
- **Business-agnostic core.** Out of the box the server knows nothing about
  invoices, stock or payroll. It offers general building blocks that every
  business needs.

## Run it locally

There is no release yet. The steps below run the development version, built
from source, and need the development tools. Released versions will not need
Rust, `just`, Docker or anything like them: Officia will ship as one server
program. It needs a PostgreSQL database to connect to, the program started,
and a network the users can reach it over. That can be in the cloud, on a
server in the office or on a single machine.

For the development version you need Rust, [`just`](https://github.com/casey/just) and a Docker-compatible
container engine (Docker Desktop, Rancher Desktop, OrbStack or Colima).
PostgreSQL runs in a container; the server runs directly on your machine.

```sh
cp .env.example .env
just dev
```

Then open http://localhost:8080. `just dev` starts PostgreSQL 17, waits until
it is ready, then builds and runs the server. On start the server creates the
schema from [`migrations/`](migrations). On an empty database it creates the
user `admin` with password `admin`, and the demo users below. That only happens
when `OFFICIA_DEV=1` and only in debug builds. Outside development, an empty
database gets `admin` with a random password, printed once in the log.

| Command | What it does |
|---|---|
| `just dev` | Start the database, build and run the server |
| `just db` | Start only the database |
| `just psql` | Open a SQL shell on the database |
| `just stop` | Stop the database, keeping its data |
| `just reset` | Delete the database; the next start is empty |
| `just check` | Format check, clippy and tests |

**A linked directory.** Set `OFFICIA_LINK_DIR` to a directory, normally a git
work copy, and `OFFICIA_LINK_FOLDER` to a folder such as `Company` or
`Company/Workflows`. Every change to the scripts, workflows and forms in that
folder is then written to the directory; after a `git pull`, import it with
*Import from the linked directory…* on the folder. A new database is filled
from it at start. See [`docs/import-export.md`](docs/import-export.md).

**AI agents.** As an administrator, set *AI agents (MCP)* in Settings to read
or write; each user's own *My AI agents (MCP)* narrows it (read by default).
Then `claude mcp add --transport http officia http://127.0.0.1:8080/mcp`;
the first use opens the browser to approve the agent. The Account page shows
the address. Behind a proxy, set `OFFICIA_PUBLIC_URL`. See
[`docs/mcp.md`](docs/mcp.md).

Files under `web/` are read from disk on every request, so changes to the web
client show on a browser reload without restarting the server.

**Rancher Desktop without administrative access** puts its socket at
`~/.rd/docker.sock`, while `docker` looks at `/var/run/docker.sock`. Point
`docker` at it once:

```sh
docker context create rancher-desktop --docker host=unix://$HOME/.rd/docker.sock
docker context use rancher-desktop
```

## Core features

| Feature | What it covers |
|---|---|
| Authentication | Username and password login with a second factor (2FA). |
| Authorization | Access policies (ACL) of users, groups and roles on every object, folder and tree entry. |
| Objects | Everything stored is an object with a type: **file**, **binary object (BLOB)**, **text** or **form data** (arbitrary JSON). |
| Forms | Form definitions are JSON Schema documents. Form data objects are validated against them. |
| Inbox | Each user has an inbox of objects waiting for them. |
| Hand-over | A user can hand an object to another user, or to a group where the first to take it gets it. It lands in their inbox. |
| Trees | Objects are placed in trees of folders that users navigate; one object can appear in many places. |
| Relations | Any two objects can be related, with kinds kept as items in folders under their own access policies, named from both sides (*contains* / *contained by*). Each object lists its relations and the references its content makes, and has a permanent link, `/o/<id>`, that survives moves, renames, export and import. Workflow scripts read and follow relations, and make and remove them as part of a step ([docs/scripts.md](docs/scripts.md#relations)). [docs/forest.md](docs/forest.md#relations). |
| Workflows | States, actions and hand-overs, drawn in the workflow designer and versioned. Where a rule needs it, a short Starlark script decides what is offered and where a step leads, and `explain()` tells people why; an AI agent usually writes it from a brief. How scripts work, with sample workflows: [docs/scripts.md](docs/scripts.md). |
| Workflow tests | Starlark tests of scripts with made-up runs, users and steps; their docstrings describe the rules. Run from the editor, or from the trees on a test, script, workflow or folder, with a red, green and yellow report; publishing can require them to pass. [docs/script-tests.md](docs/script-tests.md). |

## Trees

Objects are organised in **trees**, like folders on a disk. The database holds
a whole forest of them. A tree is made of **nodes** (folders), and a node holds
**leaves**: a leaf places one object in that folder under a name of its own.

```
trees ──< nodes ──< leaves >── objects
          (parent_id: adjacency list)
```

- **Names are labels, not keys.** Two folders or leaves in the same place may
  share a name. Everything is addressed by id.
- **One object, many places.** Any number of leaves can point at the same
  object, in the same tree or in different ones. The sample data shows this: the
  ACME offer sits under *Company / Sales / Offers* and under
  *Customers / ACME Ltd*, and both are the same document.
- **Deleting a leaf never deletes the object.** Deleting a leaf, a folder or a
  whole tree removes places only. An object left with no place goes into the
  Trash, and a hand over of it that nobody has taken yet is rolled back.
  Deleting an object will be a separate operation.
- **Folders stay in their tree; items travel.** A folder moves only within its
  own tree. A leaf can move to any folder of any tree.
- **The database guards the shape:** a parent in the same tree, one root per
  tree, no cycles.

[docs/forest.md](docs/forest.md) describes the storage in full: every table and
constraint, the access rules, the queries and why it is an adjacency list.

## Access control

Every object, folder and leaf has a controlling **access policy** (ACL). An
access policy is an object too, kept in a tree like everything else (the sample
data has a tree *Access policies*), and has its own controlling policy. A
policy has a name and a list of nameless entries; each entry gives a user,
group or role some **actions**. Rights only add up; there is no deny.

| Built-in action | Folder or tree | Leaf | Object |
|---|---|---|---|
| read | see it, list what is inside | see the entry | open it |
| write | add and remove things inside, rename | rename the entry | change it |
| delete | remove it | remove the entry from its folder | delete it (groups now, the rest to come) |
| change-policy | put it under another policy | the same | the same |

An entry with change-policy may limit which policies, or folders of policies,
its holders may switch to: "from X only to Y and Z". See
[docs/forest.md](docs/forest.md#where-change-policy-may-switch-to).

Users add **custom actions** under *Actions* in the tree browser, such as
`approve`. Policies grant them like the built-ins; the core never checks them,
scripts do, by asking `GET /api/objects/{id}/rights`. Built-in actions cannot be
changed or removed.

**Object types** (*Types* in the tree browser) say which custom actions apply
to each kind of object. The policy editor shows read, write, delete and change
policy always, and a custom action only where it matters: granted already,
listed by a type of something the policy controls, or for a type you pick.
Built-in types stay; you add your own. Forms will be designed on a type.

Each type also lists its **opening actions**, each needing read or write. A
form definition opens in the form designer and saves back; a note in a text
editor; a policy in the policy editor. Double click runs the first one you
have the right for; the rest are buttons. A type without any shows the object
as readable data, with a warning.

A **filled form** is made by choosing the form definition it fills in. It then
opens in that form: *Fill in* with write, *View* (answers shown, not editable)
with read. The JSON editor and viewer remain as further buttons.

**Groups and roles** are objects as well, filed in trees (the sample tree
*People*) and protected by their own policy: read shows the members, write
changes them, delete deletes the group. Groups can contain each other.
Roles have no members: Owner is the owner of each object, and a role such as
Approver is given by a *Role* field in a filled form. Objects are handed over
to a new owner through the receiver's **Inbox**.

What a user may not read does not appear at all. A user who may read a leaf but
not its object sees the leaf's name and nothing about the object. The full rules
are in [docs/forest.md](docs/forest.md#access-policies).

Log in as one of the sample users to see what they see. In development an
administrator may also act as any user (the setting `login.act_as` decides
where): pick one under **Acting as** in the
tree browser, or send the header `X-Officia-User: <name>` to the API. The
sample users are:

| User | Member of | Sees |
|---|---|---|
| `admin` | Administrators | Everything, and may create trees |
| `sophie` | group Sales | Company (without Finance and HR), Customers; writes in Sales and Customers |
| `frank` | group Finance | Company without Sales and HR; writes in Finance |
| `mia` | group Managers | Reads Sales, Finance and Customers, writes nothing; may `approve` in Finance, and on the ACME offer as its Approver |
| `paul` | group Production | Company / Production; reads what everyone reads |

More demo users, each password their own name, the first letter saying the
department: sally, saul and smaug in Sales; francis and fmungo in Finance;
marius and mikola in Managers; peter, panni and pmoss in Production. smaug,
fmungo and pmoss are in Managers too.

Each department (Sales, Finance, Managers, Production) has a folder in
*Access policies* with two policies: **G public** (the group does anything,
everyone else reads) and **G private** (the group does anything, nobody else
gets in). The folder and both policies are under *G public*, so each
department manages its own policies and makes new ones there.

In *Customers / Globex*, sophie sees the entry *Invoice approval #1042* but cannot
open it: the entry is Sales', the invoice is Finance's.

### Tree browser

[`/trees/`](web/trees/index.html) is a file manager over the API. The forest is
on the left, the open folder in the middle and the selected item's details on
the right.

| To | Do |
|---|---|
| Open a folder | Double-click it, press Enter, or click it in the forest or the path |
| Go up | Backspace, the ↑ button, or the browser's Back button |
| Expand or collapse a subtree | The triangle in the forest |
| List everything below a folder | Tick *Include subfolders* |
| Select several | Ctrl/Cmd-click, Shift-click, Shift+arrows, Ctrl/Cmd+A |
| Rename | F2, or *Rename* |
| Move | Drag onto a folder in the list, the forest or the path; *Move to…*; or Ctrl/Cmd+X then Ctrl/Cmd+V |
| Place an item in a second folder too | Hold Alt (Option) while dropping; *Also place in…*; or Ctrl/Cmd+C then Ctrl/Cmd+V |
| Delete | Delete key or *Delete*; folders report what is inside before going |
| Change who has access | *Change…* next to the access policy in the details panel |
| Edit an access policy | Open it (double-click), or *Edit policy* in the details panel |
| Manage a group's members | Open the group (double-click), or *Edit members* |
| Add, rename or remove custom actions | *Actions* at the top |
| Add | *New folder*, *New item*, *Upload*, or drop files from the desktop |
| Get the actions at hand | Right-click: an item or empty space in a folder gives the toolbar's actions, a folder in the forest opens it and gives them too; an inbox or Trash entry, the details panel, a dialog or a bar gives its own buttons. Shift+F10 or the menu key does the same from the keyboard; Shift+right-click gives the browser's menu |
| Put back what was deleted | *Trash*, at the bottom of the forest: *Put back*, *Move to folder…*, or drag onto a folder |

The details panel lists every place the selected item appears, in all trees,
its access policies and what you may do with it. Buttons for actions you may
not take are disabled.

### API

All endpoints take and return JSON. Errors come back as `{"error": "..."}` with
status 400, 403 (visible, but you may not), 404 (missing or hidden) or 409.

| Method and path | Does |
|---|---|
| `GET /api/trees` | List trees |
| `POST /api/trees` `{name}` | Create a tree with its root node |
| `DELETE /api/trees/{id}` | Delete a tree with all its folders and leaves |
| `GET /api/nodes/{id}?deep=true` | A folder: the node, its path, subfolders and leaves (`deep`: leaves of all subfolders too) |
| `GET /api/nodes/{id}/children` | Subfolders only, for expanding the forest |
| `GET /api/nodes/{id}/stats` | What deleting the folder would remove |
| `POST /api/nodes` `{parent_id, name}` | Create a folder |
| `PATCH /api/nodes/{id}` `{name}` | Rename a folder (renaming a root renames its tree) |
| `DELETE /api/nodes/{id}` | Delete a folder with its subtree |
| `POST /api/move` `{target_id, node_ids, leaf_ids}` | Move folders and leaves, all or nothing |
| `POST /api/link` `{target_id, leaf_ids}` | Place the leaves' objects in another folder too |
| `POST /api/nodes/{id}/objects` `{type, name, kind, content}` | Create a text or form object and place it |
| `POST /api/nodes/{id}/upload` | Upload files (multipart) and place them; more than the setting `files.max_upload_mib` (100 MiB) answers 413 |
| `GET /api/limits` | Limits the browser checks first, such as `max_upload` in bytes |
| `POST /api/leaves` `{node_id, object_id, name?}` | Place an existing object |
| `GET`, `PATCH` `{name}`, `DELETE /api/leaves/{id}` | Read, rename or remove a leaf |
| `GET /api/objects/{id}/content` | An object's content; served sandboxed, because uploads are untrusted |
| `GET /api/objects/{id}/placements` | Every place an object appears that you may see |
| `GET /api/objects/{id}/related` | Its relations, both ways, and the references its content makes, to what you may read; `hidden` counts the rest |
| `POST /api/relations` `{kind, from_id, to_id}` | Relate two objects; needs read and relate on both |
| `DELETE /api/relations/{id}` | Remove a relation; needs read and relate on both |
| `GET /api/relation-kinds[?paths=true]`, `GET /api/relation-kinds/{name}`; `DELETE /api/relation-kinds/{name}[?with_relations=true]` | The relation kinds the user may read. A kind is an object of type `relation-kind`, made with `POST /api/nodes/{id}/objects` and changed with `PUT /api/objects/{id}/content`; deleting one in use needs `with_relations` and deletes its relations |
| `GET /api/search?q=&types=&limit=` | Objects you may read whose name contains `q`, or with the id `q`; `types` separated by commas |
| `GET /o/{id}` | An object's permanent link: opens it wherever it is now |
| `GET /api/me` | The acting user and their rights on the forest |
| `POST /api/login`, `/api/login/code`, `/api/logout`; `GET /api/session` | Logging in and out; see [docs/login.md](docs/login.md#api) |
| `PUT /api/me/password`; `POST`, `DELETE /api/me/totp`; `POST /api/me/totp/confirm` | One's own password and two-factor authentication |
| `DELETE /api/users/{id}/totp` | Administrators: turn off a user's 2FA, for a lost phone |
| `GET /api/principals` | Users, groups and roles; roles with their `role_key` |
| `GET /api/principals/{id}/users` | The users in a group or role, nested members included; every user for Everyone |
| `GET /api/acls` | The access policies you may read |
| `GET /api/acls/{id}` | A policy with its entries |
| `PUT /api/acls/{id}` `{name?, aces: [{principal_id, rights, policy_targets?}]}` | Replace a policy's entries; `policy_targets` limits where change-policy switches to (policy and folder ids; null: any) |
| `GET /api/acl-folders` | Folders holding policies you may read, by path, to name as targets |
| `GET /api/actions` | Built-in and custom actions |
| `POST /api/actions` `{name, title, description?}` | Add a custom action |
| `PUT`, `DELETE /api/actions/{name}` | Change a custom action's title and description, or remove it |
| `GET /api/types`, `GET /api/types/{name}` | Object types with their custom actions and object counts |
| `POST /api/types` `{name, title?, description?, actions?, openers?}` | Add a type |
| `PUT /api/types/{name}` `{title?, description?, actions?, openers?}` | Change a type; a built-in one only its actions |
| `DELETE /api/types/{name}` | Remove a custom type no object has |
| `PUT /api/objects/{id}/content` | Replace a text or form object's content; needs write |
| `GET /api/objects?type=form-definition` | The objects of a type you may read, with a folder each is in |
| `POST /api/leaves/{id}/duplicate` | Copy the item's object into the same folder as “Name Copy”, “Name Copy 1”, …; needs read on it and write on the folder |
| `GET`, `POST`, `DELETE /api/objects/{id}/handover` | Who may accept it; offer it to `{user_id}` or `{group_id}`; roll back (cancel or decline) while nobody has taken it |
| `POST /api/objects/{id}/takeover` | The proposed owner becomes the owner, if they may still accept ownership |
| `PUT /api/objects/{id}/owner` | Administrators set the owner `{user_id}` |
| `GET`, `POST /api/users` | Administrators: list users; add one `{username, password}` |
| `DELETE /api/users/{id}?owner_to=` | Administrators: delete a user, giving what they own to another user |
| `PUT /api/users/{id}/password` | Administrators: set a user's password `{password}` |
| `GET /api/log?before=&limit=&user=&object=` | Administrators: the activity log, newest first, with what each id is and where to find it |
| `GET /api/log/{id}/changes` | Administrators: each object an action involved, before and after |
| `PUT /api/objects/{id}/visible/{path}` | Administrators (later: workflows): show (`true`) or hide (`false`) a hidden field of a filled form; dotted path, like `items.0.price` |
| `GET /api/objects/{id}/versions` | Administrators acting as themselves: the versions of an object's content, numbered, with dates |
| `GET /api/objects/{id}/versions/{history_id}` | One earlier version's form data |
| `GET /api/objects/{id}/workflow` | A workflow: its draft, versions, problems and the suggested next version |
| `POST /api/objects/{id}/workflow/check` | The problems of the draft in the body; saves nothing |
| `POST /api/objects/{id}/workflow/publish` | Freeze the stored draft as a version: `{"version": "1.0.1"}`, with copies of its scripts and action forms; needs publish. Runs the tests of its scripts first, as `scripts.tests_before_publish` says; answers `{"warnings": [...]}`, the tests that did not pass |
| `GET /api/objects/{id}/workflow/versions/{version}` | A published definition |
| `PUT /api/nodes/{id}/types` | The types a folder offers, in order: `{"types": [...], "only": true, "recursive": false}`; needs change-policy |
| `POST /api/nodes/{id}/export` | The definitions in a folder and below as a ZIP, see `docs/import-export.md` |
| `POST /api/nodes/{id}/import/preview` | What importing a ZIP (or JSON `{"files": [{"path", "text"}]}`) would do; changes nothing |
| `POST /api/nodes/{id}/import` | Import it; needs the right import on the folder; nothing is applied if any item has a problem |
| `GET /api/link` | The linked directory: its path, its folder, and the files not written to it now, with why |
| `POST /api/link/import/preview` | What importing the linked directory into its folder would do; changes nothing |
| `POST /api/link/import` | Import it, as the import above. After any change, a response says in the `X-Officia-Link` header what could not be written (percent-encoded JSON, a list of sentences) |
| `POST /api/scripts/check` | What is wrong in a script: `{"source": "..."}`; nothing is run |
| `POST /api/tests/check` | What is wrong in a workflow test: `{"source": "..."}`; its cases and the scripts it calls; nothing is run |
| `POST /api/tests/run` | Run the tests of a test, a script, a workflow or a folder: `{"target": "<id>"}`. See [docs/script-tests.md](docs/script-tests.md) |
| `POST /api/tests/run-source` | Run the text of a test, saved or not: `{"source", "test"?, "only"?}` |
| `GET /api/objects/{id}/locked` | Whether a filled form belongs to a finished run, so it does not change |
| `GET /api/workflows` | The published workflows the user can start |
| `POST /api/nodes/{id}/runs` | Starts a run and its main form: `{"workflow": id, "name": "..."}` |
| `GET /api/objects/{id}/run` | A run: state, offered actions, attachments, history |
| `POST /api/objects/{id}/run/step` | Performs a step: `{"action": "approve", "input": {...}, "hand_to": userId}` |
| `PUT`, `DELETE /api/objects/{id}/run/attachments/{object}` | Attaches an object to a run, or detaches it |
| `GET /api/inbox` | Objects waiting for you: hand overs to take, and notices such as being made an owner |
| `DELETE /api/inbox/{id}` | Remove an entry from your inbox; the object stays |
| `GET /api/settings`, `PUT`, `DELETE /api/settings/{system,mine}/{key}` | Settings: see [docs/settings.md](docs/settings.md#api) |
| `POST /mcp`; `/oauth/…`, `/.well-known/oauth-…`; `GET /api/me/agents`, `DELETE /api/me/agents/{id}` | The MCP server for AI agents, its OAuth, and one's connected agents: see [docs/mcp.md](docs/mcp.md) |
| `GET /api/trash` | What lost its last place: what you deleted and what you own |
| `POST /api/trash/{id}/restore` | Put it back into a folder `{node_id}`; needs write on the folder |
| `POST /api/inbox/{id}/move` | The owner moves the object into a folder `{node_id}`; the entry takes that folder's policy, the object keeps its own unless `take_policy` is true (needs change-policy on it) |
| `PUT /api/objects/{id}/type` | Change an object's type `{type}`; needs write, and the type must fit how the content is stored |
| `GET`, `PUT /api/objects/{id}/form` | The form definition a filled form fills in; `PUT {form_schema}` links one |
| `GET /api/objects/{id}/rights` | The actions the acting user holds on an object |
| `GET /api/groups/{id}` | A group or role (by its object id) with members |
| `PUT /api/groups/{id}` `{name?, members?}` | Rename a group, replace its members |
| `DELETE /api/groups/{id}` | Delete a group or role itself, from every tree |
| `GET /api/nodes/{id}/acl`, `/api/leaves/{id}/acl`, `/api/objects/{id}/acl` | The policies you may switch it to: `{current, current_name, limited, acls}` |
| `PUT /api/nodes/{id}/acl` `{acl_id, recursive?}` | Put a folder (with `recursive`, everything inside it too) under a policy |
| `PUT /api/leaves/{id}/acl`, `PUT /api/objects/{id}/acl` `{acl_id}` | Put a leaf or an object under a policy |

`POST /api/nodes/{id}/objects` with `kind: "acl"`, `type: "acl"` and a list of
entries as `content` creates an access policy; `kind: "group"`, `type: "group"`
or `"role"` and a list of member principal ids creates a group or role.

## Form designer

[`web/form-designer/index.html`](web/form-designer/index.html) lets people who
have never heard of JSON Schema design forms. It is a single static page with
no dependencies apart from Google Fonts, so the server can serve it as it is.
Open the file in a browser to try it.

It has three views:

- **Design.** Field types in plain words on the left, the form drawn as a sheet
  in the middle, and settings for the selected field on the right. It supports
  drag and drop, undo and redo, and flags problems such as a minimum larger than
  the maximum.
- **Try it.** Fills the form in as a user would, checks the answers and shows
  the JSON data object the server would store.
- **JSON Schema.** The generated schema with a copy button, and a box to load an
  existing schema back into the designer.

Opened from a form definition in the tree browser (`?object=<id>`), it loads
the stored schema and saves it back. Opened on its own, it is a scratch pad
kept in the browser's local storage.

### Field types and how they are stored

The designer writes JSON Schema draft 2020-12. Each form, section and table row
is an object with `additionalProperties: false`.

| Designer field | JSON Schema |
|---|---|
| Short text | `"type": "string"`, optional `minLength`, `maxLength`, `pattern` |
| Long text | string, `x-ui.widget: "textarea"` |
| Email / Web link | string with `format: "email"` / `"uri"` |
| Phone | string with a pattern, `x-ui.widget: "phone"` |
| Number | `"type": "number"`, `minimum`, `maximum`, `multipleOf` for decimal places |
| Whole number | `"type": "integer"` |
| Amount | number with `multipleOf: 0.01`, `x-ui.widget: "money"`, `x-ui.currency` |
| Date / Date and time | string with `format: "date"` / `"date-time"`; `"x-default": "today"` / `"now"` starts it with the day or moment the form is filled in |
| Yes / no | `"type": "boolean"` |
| Pick one | string with `oneOf: [{ "const": value, "title": label }]`, shown as a dropdown or radio buttons |
| Pick several | array, `uniqueItems: true`, `items.oneOf` as above, optional `minItems` / `maxItems` |
| Attachment | string with `format: "x-object-ref"` and `x-object-types` listing the allowed object types (`file`, `blob`, `text`, `form`) |
| Section | nested object |
| Repeating section | array of objects with `minItems` / `maxItems`, `x-ui.widget: "section"` |
| Table | array of objects with `minItems` / `maxItems`, `x-ui.widget: "table"` |
| Folder | string with `format: "x-node-ref"`: a folder's id, picked from the trees in a pop-up; `x-need-write: true` offers only folders the person may add to |
| Person | `string`, `format: "x-user-ref"`, `x-group`: the id of the group or role to pick from |
| People | `array` of `x-user-ref` strings, `uniqueItems`, `x-group`, optional `minItems`/`maxItems` |

Every object in a schema lists its field keys in `x-order`. The database
stores JSON as `jsonb`, which sorts object keys, so the order of `properties`
is not kept; the designer and the form pages show fields in `x-order` order.

### Conventions

- **Display settings live in `x-ui`.** Anything that affects how a field is
  drawn, not what data is valid, goes under `x-ui`: the widget, the
  placeholder, the currency and the message shown when a pattern does not
  match. Standard validators ignore it.
- **Choices store values, not labels.** Pick one and Pick several save the
  `const` value, such as `"operations"`. Labels can be reworded without
  breaking saved data.
- **Attachments are references.** A form never embeds a file. It stores the id
  of an object that already exists in the system.
- **Tables and repeating sections store the same data.** Both are arrays of
  objects; only the display differs. A table is a grid of rows whose columns
  can only be simple fields. A repeating section is a stack of boxes and can
  hold anything, including other sections, repeating or not.
- **Telling them apart when loading a schema.** `x-ui.widget` decides. Without
  it, an array of objects whose items contain no nested object or array loads
  as a table. Otherwise it loads as a repeating section.
- **Keys follow labels.** A field's key is generated from its label and follows
  it until someone sets the key by hand. Keys are the property names in the
  saved data and the names Starlark scripts use.

## Open decisions

- **Server-side validation.** The browser's checks are a convenience only. The
  server must validate every form data object against its schema, for example
  with the [`jsonschema`](https://crates.io/crates/jsonschema) crate, configured
  to accept the custom `x-object-ref` format.
- **Form versions.** Renaming a key orphans data saved under the old name.
  Keys should probably be frozen once a form has data, with changes made as a
  new version of the form.
- **Storage of forms.** Form definitions are likely objects themselves, kept in
  trees and protected by ACLs like everything else.
- **Emptying the Trash.** Objects that lost their last place wait in the
  Trash; the setting `keep.trash_days` deletes them for good after a while.
  Deleting one by hand is not there yet.
- **Acting user.** Login decides who acts. Where the setting `login.act_as`
  allows it, an administrator may act as another user with the
  `X-Officia-User` header. Standing in for another user is planned in
  [`docs/login.md`](docs/login.md#later-hardening) and [`docs/plans.md`](docs/plans.md).
- **Managing users.** Groups and roles are managed in the tree browser; users
  are not yet, and are not objects in trees. Development mode seeds them.
- **Custom actions in scripts.** Scripts will ask for a user's actions on an
  object; the Starlark side of that does not exist yet.
- **Applying a policy to a folder's objects.** *Also for everything inside*
  changes folders and leaves, not the objects the leaves point at. Objects take
  their folder's policy only when they are created.
- **Trademark.** "OFFICIA" is a registered US trademark of Officia Imaging, Inc.
  for office equipment and facilities services, not software. A Spanish-language
  scheduling product for small businesses runs at officia.app. Check the EU and
  Hungarian registers in classes 9 and 42 before any commercial launch.

## Layout

```
src/                      the server (axum, sqlx)
migrations/               the SQL schema, applied at start-up; one file until the first release
web/                      static web client, served as is
web/form-designer/        form schema designer
web/trees/                tree browser
web/login/, web/account/  logging in; one's password and two-factor setup
web/settings/             settings: one's own, and the system-wide ones
web/connect/              approving an AI agent (OAuth consent)
web/script-editor/        workflow scripts and tests; web/tests/ the report of tests
web/common/               shared by the pages: login redirect, right-click menus, the editor bundle
docs/                     design documents; docs/scripts.md on writing workflow scripts, docs/script-tests.md on testing them; docs/mcp.md on AI agents
samples/scripts/          the scripts of the sample workflows; samples/tests/ a test of one
tools/codemirror/         builds web/common/codemirror.js (`just codemirror`; needs Node)
site/                     the marketing site, published to https://verhas.github.io/officia/ by .github/workflows/pages.yml
compose.yaml              development database
justfile                  development commands
```

## License

Officia is dual-licensed under the [MIT License](LICENSE-MIT) or the
[Apache License 2.0](LICENSE-APACHE), at your option.

Unless you state otherwise, any contribution you intentionally submit for
inclusion in Officia, as defined in the Apache-2.0 license, is dual-licensed
as above, without any additional terms or conditions.
