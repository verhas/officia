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
| `GET /api/settings/ui` | The personal settings the pages apply: `theme`, `inbox_refresh_seconds` |
| `PUT /api/settings/system/{key}` `{value}` | Sets a system-wide value, or the default of a personal setting. Administrators |
| `PUT /api/settings/mine/{key}` `{value}` | Sets the user's own value of a personal setting |
| `DELETE /api/settings/system/{key}`, `/mine/{key}` | Removes a value, so the default applies again |

A wrong value is refused with 400 and says why, such as
`calendar.holidays row 2, Date: must be a date written as YYYY-MM-DD`.

## The settings

| Key | Scope | Default | What it does |
|---|---|---|---|
| `login.idle_minutes` | system | 480 | A session ends after this many minutes without a request |
| `login.longest_hours` | system | 168 | A session ends this many hours after the login, used or not |
| `login.code_minutes` | system | 5 | How long the login waits for the 2FA code after the password |
| `login.password_min_length` | system | 8 | Shortest new password, 8 to 128 characters |
| `scripts.max_kib` | system | 64 | Largest workflow script, 1 to 64 KiB; checked when a script is checked, published or imported |
| `calendar.holidays` | system, scripts | none | Public holidays, `[{date, name}]`. The leave request does not count them as working days |
| `mcp.access` | system | off | What AI agents over MCP may do at most: `off`, `read` or `write`. For the MCP server to come |
| `mcp.agent_access` | personal | read | What the user's own agents may do; `mcp.access` is the most they get |
| `ui.theme` | personal | auto | Light or dark pages, or as the system is set |
| `ui.inbox_refresh_seconds` | personal | 20 | How often the tree page looks for new inbox entries |

The sample data sets four public holidays of 2027.

## Candidates

Values that are fixed in the code now and could become settings. Each needs
its key, type and explanation added to `src/settings.rs`, and the code that
uses the value changed to read it.

**Login and security**

1. The 2FA clock tolerance: codes one 30-second step early or late are
   accepted (`auth.rs`, `STEP`, ±1).
2. Require two-factor authentication for administrators, or for everyone
   (new: a user without 2FA would be sent to set it up).
3. Lock a login for a while after this many wrong passwords (new).
4. Whether an administrator may act as another user in development
   (`X-Officia-User`), and later standing in for another user in production.
5. The login providers that can be used (Google, Microsoft, GitHub, …): a
   list of records with name, issuer, client id and secret. The secret would
   be the first value the page never shows back.

**Scripts**

6. The limits of one script call: 1,000,000 steps, 64 MiB of memory,
   3 seconds, calls 200 deep (`script.rs`).
7. The weekend days, for scripts that count working days
   (`calendar.weekend`; now Saturday and Sunday in the leave script).
8. The amounts and limits of the sample workflows (1,000 and 5,000 EUR in the
   expense claim, 10 days in the leave request, 10,000 EUR for invoices). These
   belong to one workflow rather than to the whole system: parameters of a
   workflow, set when it is published, may suit them better than settings.

**Files and import**

9. The largest upload (`api.rs`, `MAX_UPLOAD`).
10. The largest import, 32 MiB and 5,000 files (`exchange.rs`).

**Keeping and clearing**

11. How long the activity log keeps entries (now for ever).
12. How long the Trash keeps objects before they go for good (once deleting
    objects exists).
13. How long dismissed and old inbox notices are kept.

**MCP (with the MCP server)**

14. How long an agent's token lasts without use, and at most.
15. The actions an agent may only propose, for the user to confirm in the
    inbox: approve, hand over, change policy, delete.
16. Whether agents may use god mode or act as another user (never, as
    proposed).

**The company**

17. The company's name, shown in the top bar and the page titles.
18. The time zone and the date format the pages show; the first day of the
    week.

**Personal**

19. The page that opens after login: the trees, the inbox, or a folder.
20. Whether *Include subfolders* starts ticked, and how lists are sorted.
21. Whether items open in a new tab or in the same one.
22. The page size of the activity log (now 100), for administrators.
23. Language, once the pages are translated.
