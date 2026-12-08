# Officia

Officia is an ERP core for small and medium businesses. It is one Rust server
that businesses script in [Starlark](https://github.com/bazelbuild/starlark).

The name is Latin for "duties, services", the plural of *officium*. The core is
a set of general services: users, rights, objects, forms, folders and inboxes.
Each business adds its own duties on top of them in scripts.

Status: early design. The server starts, sets up its database and serves the
[form designer](web/form-designer/index.html). There is no login or API yet.

## Idea

- **One process.** A monolithic Rust server holds the data, runs the scripts and
  serves the static web client (HTML, CSS, JavaScript). A small company should
  be able to run it without a platform team.
- **Business-agnostic core.** Out of the box the server knows nothing about
  invoices, stock or payroll. It offers general building blocks that every
  business needs.
- **Scripted business logic.** Company-specific processes are written in
  Starlark and run inside the server. Starlark is deterministic and sandboxed,
  so scripts can be trusted with business data without being trusted with the
  machine.

## Run it locally

You need Rust, [`just`](https://github.com/casey/just) and a Docker-compatible
container engine (Docker Desktop, Rancher Desktop, OrbStack or Colima).
PostgreSQL runs in a container; the server runs directly on your machine.

```sh
cp .env.example .env
just dev
```

Then open http://localhost:8080. `just dev` starts PostgreSQL 17, waits until
it is ready, then builds and runs the server. On start the server applies the
migrations in [`migrations/`](migrations). On an empty database it creates the
user `admin` with password `admin` and prints its 2FA secret. That only happens
when `OFFICIA_DEV=1` and only in debug builds.

| Command | What it does |
|---|---|
| `just dev` | Start the database, build and run the server |
| `just db` | Start only the database |
| `just psql` | Open a SQL shell on the database |
| `just stop` | Stop the database, keeping its data |
| `just reset` | Delete the database; the next start is empty |
| `just check` | Format check, clippy and tests |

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
| Authorization | Access control lists (ACL) on objects and folders. |
| Objects | Everything stored is an object with a type: **file**, **binary object (BLOB)**, **text** or **form data** (arbitrary JSON). |
| Forms | Form definitions are JSON Schema documents. Form data objects are validated against them. |
| Inbox | Each user has an inbox of objects waiting for them. |
| Hand-over | A user can hand an object to another user, and it lands in that user's inbox. |
| Folders | Objects live in a folder hierarchy that users navigate. |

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

Work in progress is kept in the browser's local storage. It is not saved to a
server yet.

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
| Date / Date and time | string with `format: "date"` / `"date-time"` |
| Yes / no | `"type": "boolean"` |
| Pick one | string with `oneOf: [{ "const": value, "title": label }]`, shown as a dropdown or radio buttons |
| Pick several | array, `uniqueItems: true`, `items.oneOf` as above, optional `minItems` / `maxItems` |
| Attachment | string with `format: "x-object-ref"` and `x-object-types` listing the allowed object types (`file`, `blob`, `text`, `form`) |
| Section | nested object |
| Repeating section | array of objects with `minItems` / `maxItems`, `x-ui.widget: "section"` |
| Table | array of objects with `minItems` / `maxItems`, `x-ui.widget: "table"` |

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
  folders and protected by ACLs like everything else.
- **Trademark.** "OFFICIA" is a registered US trademark of Officia Imaging, Inc.
  for office equipment and facilities services, not software. A Spanish-language
  scheduling product for small businesses runs at officia.app. Check the EU and
  Hungarian registers in classes 9 and 42 before any commercial launch.

## Layout

```
src/                      the server (axum, sqlx)
migrations/               SQL migrations, applied at start-up
web/                      static web client, served as is
web/form-designer/        form schema designer
compose.yaml              development database
justfile                  development commands
```

## License

Officia is dual-licensed under the [MIT License](LICENSE-MIT) or the
[Apache License 2.0](LICENSE-APACHE), at your option.

Unless you state otherwise, any contribution you intentionally submit for
inclusion in Officia, as defined in the Apache-2.0 license, is dual-licensed
as above, without any additional terms or conditions.
