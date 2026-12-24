# AI agents: the MCP server

AI agents such as Claude Code, Claude Desktop or Cursor use Officia through
the [Model Context Protocol](https://modelcontextprotocol.io). They talk to
Officia in plain language for their user: find and explain things, say what
happened when and why, help with settings and workflows that do not behave,
and make forms, workflows and scripts from a description.

## Connecting an agent

The server's address is `/mcp`, such as `https://officia.example.com/mcp`.
The Account page shows it, with the command for Claude Code:

```
claude mcp add --transport http officia https://officia.example.com/mcp
```

Nothing else goes into the agent's configuration: no token to copy. The
first time the agent needs Officia, it opens the browser at Officia's
**Connect an AI agent** page. The user logs in there as always (with 2FA where
they use it), sees which agent asks, chooses what it may do — read, or read
and change — and approves. The agent gets its tokens and renews them itself.
It stays connected until:

- it was not used for `mcp.token_idle_days` (30),
- `mcp.token_longest_days` (90) passed since the approval,
- or the user disconnects it on the Account page (**AI agents**).

Then the browser opens again on the next use.

## What an agent may do

An agent acts **as its user**, with exactly their rights: every access policy
applies as on the pages, and nothing it does goes past them. On top:

- **The settings narrow it.** `mcp.access` (system-wide: off, read, write) is
  the most any agent may do; `mcp.agent_access` (each user's own) narrows it
  for that user's agents; the approval narrows it again. The least of the
  three applies, checked on every request, so lowering a setting acts at
  once.
- **A read-only agent** gets only the tools that change nothing.
- **No agent** logs in or out, touches passwords, 2FA, users or the list of
  agents, or changes the `login.*` and `mcp.*` settings: an agent cannot widen
  its own limits.
- **God mode and acting as another user** are offered to administrators'
  agents only where `mcp.god_mode` and `mcp.act_as` (and `login.act_as`) allow.
- **Every change is in the activity log**, with the agent's name next to the
  user's.

## The tools

| Tool | Does |
|---|---|
| `whoami` | The user, whether an administrator, and what the agent may do |
| `guide` | Officia's documentation by topic: overview, api, making, forms, workflows, scripts, briefs, forest, settings, login, import-export, agents |
| `browse` | A folder by path (`Company/Sales`) or id: subfolders and items with types, owners, policies and rights |
| `find` | Folders and items by name, optionally of one type |
| `read` | One item fully: content, form definition, policy entries, workflow draft and versions, a run's state, offered actions and history |
| `history` | What happened to an item or what a user did. Administrators: the activity log and earlier versions; others: the history of runs |
| `inbox` | What waits for the user |
| `api_read` | Any `GET` of the data API, and the checks that change nothing (scripts, workflows, import previews) |
| `api_change` | Any change through the data API; only for agents that may change |

The guides are also MCP resources (`officia://guide/<topic>`). Three prompts
start common work: `build_from_brief`, `what_happened` and `debug_workflow`.

## AI briefs

An **AI brief** is a filled form of the form definition *AI brief*: a name, a
description in the user's words, and where to put it. The user describes a
workflow as people live it; the agent designs the parts — the main form, the
action forms, the scripts, the policies of the states — and puts them with the
workflow in one folder named after it. It writes its design and its questions
into the brief, makes it, and writes back what it made. The guide `briefs` has the steps and the form's schema, so an agent
can also make the form where it does not exist yet. The sample data has it in
*Company / Forms* and a brief in *Company / AI briefs*.

## The protocol

- **Transport:** Streamable HTTP. `POST /mcp` takes one JSON-RPC message and
  answers with JSON; there is no server-sent stream and no session
  (`GET /mcp` answers 405). A request with an `Origin` of another host is
  refused.
- **Versions:** 2025-11-25, 2025-06-18 and 2025-03-26.
- **Calls:** `initialize`, `ping`, `tools/list`, `tools/call`,
  `resources/list`, `resources/read`, `prompts/list`, `prompts/get`.

## OAuth

Officia is its own authorization server, OAuth 2.1 as the MCP specification
asks:

| Endpoint | Does |
|---|---|
| `GET /.well-known/oauth-protected-resource` | RFC 9728: the resource `/mcp` and its authorization server |
| `GET /.well-known/oauth-authorization-server` | RFC 8414: the endpoints below |
| `POST /oauth/register` | RFC 7591 dynamic client registration, public clients (no secret) |
| `GET /oauth/authorize` | Checks the request, then the consent page `/connect/` |
| `POST /oauth/token` | `authorization_code` with PKCE (S256, required), and `refresh_token`, which rotates |
| `POST /oauth/revoke` | RFC 7009; a refresh token ends the whole approval |
| `GET /api/oauth/request`, `POST /api/oauth/approve` | The consent page's calls, with the login session |
| `GET /api/me/agents`, `DELETE /api/me/agents/{id}` | The user's connected agents; disconnecting one |

- A request to `/mcp` without a valid token answers 401 with
  `WWW-Authenticate: Bearer resource_metadata="…"`, which starts the flow.
- Redirects must be https, http to `localhost`/`127.0.0.1`/`[::1]` (any port,
  RFC 8252), or an app's own scheme.
- Access tokens last an hour. Tokens and codes are stored as SHA-256 hashes
  only. Clients nobody approved within a day are removed.
- The address agents see comes from `OFFICIA_PUBLIC_URL`, or from the request
  (`Host`, `X-Forwarded-Proto`). Behind a proxy, set it.
- Later, with login through Google, Microsoft or GitHub: the consent page logs
  the user in however Officia does, and Officia still issues its own tokens,
  so agents see no difference.

## Later

- Client ID metadata documents (an https URL as `client_id`), the newer way
  of the MCP specification; dynamic registration covers today's agents.
- Actions an agent may only propose, for the user to confirm in the inbox.
- Personal tokens for agents that cannot do OAuth.
