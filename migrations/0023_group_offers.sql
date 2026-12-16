-- A hand over to a whole group: whoever in it takes the object first owns it.
--
-- The offer belongs to the group, not to its members of the moment: someone
-- who joins sees it, someone who leaves does not. An object is offered either
-- to one user (objects.proposed_owner) or to one group (here), never both.
create table group_offers (
    id         uuid primary key default gen_random_uuid(),
    object_id  uuid not null unique references objects (id) on delete cascade,
    group_id   uuid not null references principals (id) on delete cascade,
    by_user    uuid references users (id) on delete set null,
    created_at timestamptz not null default now()
);
create index group_offers_group on group_offers (group_id);

-- Members who took the offer out of their own inbox. It stays in the others'.
create table group_offers_hidden (
    offer_id uuid not null references group_offers (id) on delete cascade,
    user_id  uuid not null references users (id) on delete cascade,
    primary key (offer_id, user_id)
);
