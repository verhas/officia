-- Trees replace the single folder hierarchy of 0001.
--
-- An object no longer lives in one folder. A leaf places an object at a node of
-- a tree under a name of its own, and one object can have any number of leaves,
-- so the same objects can be arranged in several trees with different
-- navigation. Removing a leaf or a node never removes an object.

alter table objects drop column folder_id;
drop table folders;

-- What the object is for the business: form-definition, form-data, acl, file,
-- workflow-definition, workflow-instance, note... Open-ended, so scripts can
-- add their own types. `kind` still says how the content is stored.
alter table objects add column type text not null default 'unspecified'
    check (type ~ '^[a-z][a-z0-9-]*$');
alter table objects alter column type drop default;
create index objects_type on objects (type);

-- The forest. A tree's name is the name of its root node.
create table trees (
    id         uuid primary key default gen_random_uuid(),
    created_at timestamptz not null default now()
);

create table nodes (
    id         uuid primary key default gen_random_uuid(),
    tree_id    uuid not null references trees (id) on delete cascade,
    parent_id  uuid,                      -- null only for the root node
    name       text not null check (btrim(name) <> '' and length(name) <= 255),
    created_at timestamptz not null default now(),
    unique (tree_id, id),
    -- The parent must be in the same tree. Deleting a node deletes its subtree.
    foreign key (tree_id, parent_id) references nodes (tree_id, id) on delete cascade
);

-- Exactly one root per tree.
create unique index nodes_one_root on nodes (tree_id) where parent_id is null;
create index nodes_children on nodes (parent_id);

create table leaves (
    id         uuid primary key default gen_random_uuid(),
    node_id    uuid not null references nodes (id) on delete cascade,
    object_id  uuid not null references objects (id) on delete cascade,
    name       text not null check (btrim(name) <> '' and length(name) <= 255),
    created_at timestamptz not null default now(),
    -- Names need not be unique, but the same object appears in a folder only once.
    unique (node_id, object_id)
);

create index leaves_object on leaves (object_id);

-- Guards for moving nodes. Error codes OF001..OF003 are mapped to HTTP 409 by
-- the server.
create function nodes_check_move() returns trigger language plpgsql as $$
begin
    if new.tree_id <> old.tree_id then
        raise exception 'a folder cannot be moved to another tree' using errcode = 'OF003';
    end if;
    if new.parent_id is not distinct from old.parent_id then
        return new;
    end if;
    if old.parent_id is null or new.parent_id is null then
        raise exception 'the root of a tree cannot be moved' using errcode = 'OF002';
    end if;
    -- Serialise moves within one tree, so two concurrent moves cannot
    -- together create a cycle that neither would create alone.
    perform pg_advisory_xact_lock(hashtextextended(new.tree_id::text, 0));
    if exists (
        with recursive up as (
            select id, parent_id from nodes where id = new.parent_id
            union all
            select n.id, n.parent_id from nodes n join up on n.id = up.parent_id
        )
        select 1 from up where id = new.id
    ) then
        raise exception 'a folder cannot be moved into itself or its own subfolder' using errcode = 'OF001';
    end if;
    return new;
end
$$;

create trigger nodes_move before update of parent_id, tree_id on nodes
    for each row execute function nodes_check_move();
