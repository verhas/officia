-- Notices in a user's inbox: things to see rather than to do, such as an
-- administrator making them the owner of an object. The user dismisses them.
-- Hand overs waiting to be taken over are not stored here: they follow from
-- objects.proposed_owner.
create table inbox_notices (
    id         uuid primary key default gen_random_uuid(),
    user_id    uuid not null references users (id) on delete cascade,
    object_id  uuid not null references objects (id) on delete cascade,
    kind       text not null check (kind in ('owner-set')),
    by_user    uuid references users (id) on delete set null,
    created_at timestamptz not null default now()
);
create index inbox_notices_user on inbox_notices (user_id, created_at desc);
