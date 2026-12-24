-- AI agents connect over MCP with OAuth 2.1 (docs/mcp.md). An agent program
-- registers itself as a client; a user approves it, which makes a grant; the
-- grant gets short access tokens and a refresh token that renews them.
-- Tokens and codes are stored as SHA-256 hashes only.
create table oauth_clients (
    id            text primary key,
    name          text not null,
    redirect_uris text[] not null,
    created_at    timestamptz not null default now()
);

-- A code lives a few minutes, between the approval and the agent's token
-- request, and works once.
create table oauth_codes (
    code_hash    text primary key,
    client_id    text not null references oauth_clients (id) on delete cascade,
    user_id      uuid not null references users (id) on delete cascade,
    redirect_uri text not null,
    challenge    text not null,
    access       text not null check (access in ('read', 'write')),
    expires_at   timestamptz not null
);

-- One user's approval of one agent: what it may do at most, and when it was
-- last used. Deleting it disconnects the agent.
create table agent_grants (
    id          uuid primary key default gen_random_uuid(),
    user_id     uuid not null references users (id) on delete cascade,
    client_id   text not null references oauth_clients (id) on delete cascade,
    client_name text not null,
    access      text not null check (access in ('read', 'write')),
    created_at  timestamptz not null default now(),
    used_at     timestamptz not null default now()
);
create index agent_grants_user on agent_grants (user_id);

create table agent_tokens (
    token_hash text primary key,
    grant_id   uuid not null references agent_grants (id) on delete cascade,
    kind       text not null check (kind in ('access', 'refresh')),
    expires_at timestamptz not null
);
create index agent_tokens_grant on agent_tokens (grant_id);

-- The agent that made a change, when one did.
alter table activity_log add column agent text;
