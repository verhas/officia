-- Values of settings. Which settings exist, their types and defaults are
-- fixed by the application (src/settings.rs); this table holds only what
-- was changed. A row without a user is system-wide; with a user, it is that
-- user's own value of a personal setting.
create table settings (
    key        text not null,
    user_id    uuid references users (id) on delete cascade,
    value      jsonb not null,
    updated_at timestamptz not null default now(),
    updated_by uuid references users (id) on delete set null,
    unique nulls not distinct (key, user_id)
);
