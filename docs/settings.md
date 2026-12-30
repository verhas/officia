# Settings

The settings page (`/settings/`, *Settings* at the top of the tree page and
the Account page) changes values the application reads.

- **The application decides which settings exist.** Each one is declared in
  `src/settings.rs` with its key, type, default and explanation, and the code
  that uses it reads it by that key. The page lists only these; nobody adds a
  setting by entering data. A setting can still hold much more than one value:
  a list of records, such as the public holidays, or later the login providers
  that can be used.
- **System-wide settings** apply to everyone. Only administrators see and
  change them.
- **Personal settings** apply to one user. Everyone sets their own; without
  one, the system-wide value applies, which administrators set as the default
  for everyone, and without that the application's default.
- **Every value is checked** against its type, in the page and again in the
  server: a whole number between its bounds, one of a list of choices, a
  date, a text of limited length, or a list of records whose fields are each
  checked so. A value stored earlier that no longer fits (after an upgrade
  narrowed a type) counts as not set.
- **Scripts read** the settings marked for them, as a dictionary
  `run.config`, by key. They cannot change settings and do not see the
  others.
- **Every change is in the activity log**, like any other change.

What has to be known before the database can be reached stays in the
environment (`src/config.rs`, `.env`): the database, the server's address,
development mode, the linked directory.

## API

| Request | What it does |
|---|---|
| `GET /api/settings` | `{admin, items}`: every setting the user may see, with `key`, `title`, `description`, `scope` (`system` or `personal`), `kind`, `default`, `system` (administrators), `mine`, `value` (what applies) and `scripts` |
| `GET /api/settings/ui` | What the pages apply: the user's `ui.*` settings without the prefix, `company`, and the `messages` showing now |
| `PUT /api/settings/system/{key}` `{value}` | Sets a system-wide value, or the default of a personal setting. Administrators |
| `PUT /api/settings/mine/{key}` `{value}` | Sets the user's own value of a personal setting |
| `DELETE /api/settings/system/{key}`, `/mine/{key}` | Removes a value, so the default applies again |

A wrong value is refused with 400 and says why, such as
`calendar.holidays row 2, Date: must be a date written as YYYY-MM-DD`.

## The settings

| Key | Scope | Default | What it does |
|---|---|---|---|
| **Logging in** | | | |
| `login.idle_minutes` | system | 480 | A session ends after this many minutes without a request |
| `login.longest_hours` | system | 168 | A session ends this many hours after the login, used or not |
| `login.code_minutes` | system | 5 | How long the login waits for the 2FA code after the password |
| `login.password_min_length` | system | 8 | Shortest new password, 8 to 128 characters |
| `login.require_2fa` | system | none | `none`, `admins` or `everyone`. Someone who must use 2FA and has not set it up gets 403 with the header `x-officia-need-2fa` for everything but their account (`/api/me`, `/api/me/totp…`, `/api/me/password`, `/api/settings/ui`); the pages send them to `/account/?need2fa=1` |
| `login.max_failures` | system | 10 | Wrong passwords or codes in a row before the user name is locked; 0 never locks. Counted per user name as typed (case ignored), unknown ones too, so a lock does not tell which names exist. Tries older than the lock time start the count again |
| `login.lockout_minutes` | system | 15 | How long the lock lasts. The activity log notes `login locked` |
| `login.act_as` | system | development | Whether administrators may act as another user: `off`, `development` (in development mode only) or `always` |
| **Workflow scripts** | | | |
| `scripts.max_kib` | system | 64 | Largest workflow script, 1 to 64 KiB; checked when a script is checked, published or imported |
| `scripts.max_steps` | system | 1,000,000 | Loop rounds and function calls of one script call |
| `scripts.max_memory_mib` | system | 64 | Memory of one script call |
| `scripts.max_seconds` | system | 3 | Time of one script call |
| `scripts.max_depth` | system | 200 | How deep calls in a script may nest |
| `scripts.max_lookups` | system | 50 | How often one script call may look up relations with `related(…)`; see [scripts](scripts.md#relations) |
| `scripts.tests_before_publish` | system | warn | Publishing a workflow runs the [workflow tests](script-tests.md) that call its scripts: `off`, `warn` (publish, and name the tests that do not pass) or `require` (publish only when none fails or is broken) |
| **Files and import** | | | |
| `files.max_upload_mib` | system | 100 | Largest upload at once; the server never takes more than 1024 MiB. `GET /api/limits` reports it |
| `import.max_mib` | system | 32 | Largest import of definitions, ZIP, directory or linked directory |
| `import.max_files` | system | 5000 | Most files in one import |
| **Keeping** (cleared once an hour, and at start) | | | |
| `keep.log_days` | system | 0 | Activity log entries older than this are deleted; 0 keeps them for ever |
| `keep.trash_days` | system | 0 | What has been in the Trash longer is deleted for good, with its history. What something still needs stays (a main form while its run exists, a policy or form in use) |
| `keep.inbox_days` | system | 0 | Older inbox notices are removed, except a hand over still waiting |
| **The company** | | | |
| `company.name` | system | empty | Shown instead of *Officia* at the top of the pages and in the browser's tab |
| `company.messages` | system | none | `[{start, end, text}]`, times in UTC: shown at the top of every page between start and end. Each user can close a message, in their browser |
| `calendar.holidays` | system, scripts | none | Public holidays, `[{date, name}]`. The leave request does not count them as working days |
| `calendar.week_start` | system, scripts | monday | The first day of the week, for scripts |
| **AI agents** ([mcp.md](mcp.md)) | | | |
| `mcp.access` | system | off | What AI agents over MCP may do at most: `off`, `read` or `write` |
| `mcp.token_idle_days` | system | 30 | An agent's login ends after this many days unused |
| `mcp.token_longest_days` | system | 90 | An agent's login ends this many days after it was approved |
| `mcp.god_mode` | system | false | Whether an administrator's agent may use god mode |
| `mcp.act_as` | system | false | Whether an administrator's agent may act as another user |
| `mcp.agent_access` | personal | read | What the user's own agents may do; `mcp.access` is the most they get |
| **The pages** | | | |
| `ui.theme` | personal | auto | Light or dark pages, or as the system is set |
| `ui.time_zone` | personal, scripts | the computer's | The time zone times are shown in. Scripts see the system-wide value |
| `ui.date_format` | personal | browser | `browser`, `iso`, `european`, `british` or `american` |
| `ui.start_page` | personal | trees | After a login no page asked for: `trees`, `last` (the folder last open, in this browser) or `inbox` |
| `ui.include_subfolders` | personal | false | Whether *Include subfolders* starts ticked |
| `ui.sort_by`, `ui.sort_order` | personal | name, asc | How folder lists start sorted |
| `ui.open_in` | personal | new | Whether editors, runs and files open in a new tab or the same one |
| `ui.inbox_refresh_seconds` | personal | 20 | How often the tree page looks for new inbox entries |
| `ui.log_page_size` | personal | 100 | Activity log entries loaded at once, 10 to 1000 |

The pages apply the `ui.*` settings, the company's name and its messages
through `web/common/auth.js`: it keeps the last values in the browser, so the
colours, names and dates are right at once, and `officiaWhen(time)` writes a
time as the user's time zone and date format say.

The sample data sets four public holidays of 2027.

## Candidates

Values that were fixed in the code. The numbers are those of the first list.

Made settings: 2, 3, 4 (`login.*`), 6 (`scripts.*`), 9, 10 (`files.*`,
`import.*`), 11 to 13 (`keep.*`), 14 and 16 (`mcp.*`), 17 (`company.*`, with messages), 18 (`ui.time_zone`,
`ui.date_format`, `calendar.week_start`), 19 to 22 (`ui.*`).

Left as they are:

1. The 2FA clock tolerance stays one 30-second step early or late.
5. The login providers come with login through OAuth: a list of records with
   name, issuer, client id and secret, the secret the first value the page
   never shows back.
7. The weekend stays Saturday and Sunday.
8. The amounts and limits of the sample workflows belong to one workflow
   rather than to the system: parameters of a workflow, set when it is
   published, may suit them better than settings.
15. The actions an agent may only propose, for the user to confirm in the
    inbox, wait for a way to confirm proposed actions.
23. Language, once the pages are translated; English only for now.
