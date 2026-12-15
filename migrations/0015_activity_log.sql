-- One row per action that changes something: who did it, when, what, and
-- which things it touched. `login` is who is logged in; `actor` is in whose
-- name they acted, which differs when an administrator acts as someone else.
-- Names are copied, so the log stays readable after a user is deleted.
create table activity_log (
    id          bigserial primary key,
    at          timestamptz not null default now(),
    login_id    uuid references users (id) on delete set null,
    login_name  text not null,
    actor_id    uuid references users (id) on delete set null,
    actor_name  text not null,
    action      text not null,
    method      text not null,
    route       text not null,
    status      int not null,
    -- Objects, entries, folders and users the action involved.
    ids         uuid[] not null default '{}'
);
create index activity_log_at on activity_log (at desc);
create index activity_log_ids on activity_log using gin (ids);
create index activity_log_actor on activity_log (actor_id, at desc);
