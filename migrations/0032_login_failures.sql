-- Wrong passwords and 2FA codes in a row, per user name as typed (lower
-- case), for unknown names too, so a lock tells nobody which names exist.
create table login_failures (
    username     text primary key,
    failures     integer not null default 0,
    last_at      timestamptz not null default now(),
    locked_until timestamptz
);
