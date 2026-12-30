-- The whole Officia schema.
--
-- Until the first release the schema is one file, and changes are made here.
-- From the first release on, each change between two releases is a migration
-- of its own after this one.
--
-- The triggers raise errors with codes OF001..OF013, which src/error.rs
-- turns into HTTP answers. gen_random_uuid() is built into PostgreSQL 13 and later.


-- ===========================================================================
-- Principals and users
-- ===========================================================================

-- Principals are users, groups and roles. Groups and roles are also objects,
-- so they can be placed in trees and controlled by access policies; a user is
-- a principal with the same id as the user.
create type principal_kind as enum ('user', 'group', 'role');

create table principals (
    id         uuid primary key default gen_random_uuid(),
    kind       principal_kind not null,
    name       text not null check (btrim(name) <> '' and length(name) <= 255),
    created_at timestamptz not null default now(),
    -- The object of a group or role (foreign key below, after objects).
    -- Deleting the object deletes the principal, its memberships and the
    -- policy entries that name it.
    object_id  uuid unique,
    -- Roles are relations between a user and an object, not memberships: a
    -- user has a role on an object when the object says so. Owner is the
    -- object's owner, and any other role is a field of a filled form whose
    -- key is the role's key: its name in lower case, with every run of other
    -- characters turned into an underscore.
    role_key   text generated always as (
        case when kind = 'role'
             then btrim(lower(regexp_replace(name, '[^A-Za-z0-9]+', '_', 'g')), '_') end
    ) stored,
    unique (kind, name),
    constraint principals_object check ((kind = 'user') = (object_id is null))
);
create unique index principals_role_key on principals (role_key) where role_key is not null;

create table users (
    id             uuid primary key default gen_random_uuid()
                   references principals (id) on delete cascade,
    username       text not null unique,
    password_hash  text not null,          -- argon2id, PHC string format
    totp_secret    text,                   -- base32; null until 2FA is set up
    -- A secret shown as a QR code, until the user confirms it with a code.
    totp_pending   text,
    -- The last 30-second step a code was accepted for: a code works once.
    totp_last_step bigint,
    created_at     timestamptz not null default now()
);

-- Users and principals stay in step: inserting or renaming a user writes its
-- principal, and deleting either deletes the other, with the memberships and
-- the policy entries that name the user. A user who still owns objects
-- cannot be deleted: their objects go to another owner first.
create function users_principal() returns trigger language plpgsql as $$
begin
    if tg_op = 'INSERT' then
        insert into principals (id, kind, name) values (new.id, 'user', new.username);
    elsif new.username <> old.username then
        update principals set name = new.username where id = new.id;
    end if;
    return new;
end
$$;
create trigger users_principal before insert or update of username on users
    for each row execute function users_principal();

create function users_principal_delete() returns trigger language plpgsql as $$
begin
    delete from principals where id = old.id and kind = 'user';
    return old;
end
$$;
create trigger users_principal_delete after delete on users
    for each row execute function users_principal_delete();

-- Groups contain users and groups. Cycles are harmless: the membership
-- closure is computed with UNION, which stops on repeats. Roles have no
-- members: people have them through the objects they relate to.
create table memberships (
    group_id  uuid not null references principals (id) on delete cascade,
    member_id uuid not null references principals (id) on delete cascade,
    primary key (group_id, member_id),
    check (group_id <> member_id)
);
create index memberships_member on memberships (member_id);

create function memberships_check() returns trigger language plpgsql as $$
begin
    if (select kind from principals where id = new.group_id) = 'user' then
        raise exception 'a user cannot have members' using errcode = 'OF004';
    end if;
    if (select kind from principals where id = new.group_id) = 'role' then
        raise exception 'a role has no members: people have it through the objects they relate to'
            using errcode = 'OF008';
    end if;
    if (select kind from principals where id = new.member_id) = 'role' then
        raise exception 'a role cannot be a member of a group' using errcode = 'OF008';
    end if;
    return new;
end
$$;
create trigger memberships_check before insert or update on memberships
    for each row execute function memberships_check();


-- ===========================================================================
-- Actions and object types
-- ===========================================================================

-- The rights an access policy can grant. The built-in ones apply to every
-- type and cannot be changed or removed; users add their own, which scripts
-- check.
create table actions (
    name        text primary key check (name ~ '^[a-z][a-z0-9_-]*$' and length(name) <= 63),
    title       text not null check (btrim(title) <> '' and length(title) <= 255),
    description text not null default '',
    builtin     boolean not null default false,
    created_at  timestamptz not null default now()
);

create function actions_guard() returns trigger language plpgsql as $$
begin
    if old.builtin then
        raise exception 'the built-in action % cannot be changed or removed', old.name using errcode = 'OF006';
    end if;
    if tg_op = 'UPDATE' then
        if new.name <> old.name or new.builtin then
            raise exception 'an action keeps its name; only the title and description change' using errcode = 'OF006';
        end if;
        return new;
    end if;
    -- Removing an action removes it from every entry; entries left without
    -- any right go.
    update aces set rights = array_remove(rights, old.name) where old.name = any(rights);
    delete from aces where cardinality(rights) = 0;
    return old;
end
$$;
create trigger actions_guard before update or delete on actions
    for each row execute function actions_guard();

-- Publishing puts code in effect that runs with other people's rights, so it
-- is a right of its own. It is not built in, since it applies to workflows
-- only, but it cannot be removed.
create function actions_keep_publish() returns trigger language plpgsql as $$
begin
    if old.name = 'publish' then
        raise exception 'the action publish is needed for workflows, so it stays' using errcode = 'OF006';
    end if;
    return old;
end $$;
create trigger actions_keep_publish before delete on actions
    for each row execute function actions_keep_publish();

-- What an object is for the business: note, form-definition, acl, ... A type
-- lists the custom actions that make sense for it, such as approve for an
-- invoice; the access policy editor shows those columns only. Built-in types
-- cannot be renamed or removed; their action lists can be edited. A type in
-- use by an object cannot be removed.
create table object_types (
    name        text primary key check (name ~ '^[a-z][a-z0-9_-]*$' and length(name) <= 63),
    title       text not null check (btrim(title) <> '' and length(title) <= 255),
    description text not null default '',
    builtin     boolean not null default false,
    created_at  timestamptz not null default now()
);

create function object_types_guard() returns trigger language plpgsql as $$
begin
    if old.builtin then
        if tg_op = 'DELETE' or new.name <> old.name or not new.builtin then
            raise exception 'the built-in type % cannot be renamed or removed', old.name
                using errcode = 'OF006';
        end if;
    elsif tg_op = 'UPDATE' and (new.name <> old.name or new.builtin) then
        raise exception 'a type keeps its name; only the title and description change'
            using errcode = 'OF006';
    end if;
    return case when tg_op = 'DELETE' then old else new end;
end
$$;
create trigger object_types_guard before update or delete on object_types
    for each row execute function object_types_guard();

-- A removed type leaves the folders that offered it, and the relation kinds
-- that named it: their objects, which relation_kind_sync passes on.
create function object_types_leave_folders() returns trigger language plpgsql as $$
begin
    update nodes set types = array_remove(types, old.name) where old.name = any (types);
    update objects set form_data = form_data || jsonb_build_object(
            'from_types', coalesce(form_data -> 'from_types', '[]') - old.name,
            'to_types', coalesce(form_data -> 'to_types', '[]') - old.name)
        where type = 'relation-kind'
          and (form_data -> 'from_types' ? old.name or form_data -> 'to_types' ? old.name);
    return null;
end $$;
create trigger object_types_leave_folders after delete on object_types
    for each row execute function object_types_leave_folders();

-- Built-in actions apply to every type and are never listed here.
create table object_type_actions (
    type_name   text not null references object_types (name) on delete cascade,
    action_name text not null references actions (name) on delete cascade,
    primary key (type_name, action_name)
);

create function object_type_actions_check() returns trigger language plpgsql as $$
begin
    if (select builtin from actions where name = new.action_name) then
        raise exception 'the built-in action % applies to every type', new.action_name
            using errcode = 'OF007';
    end if;
    return new;
end
$$;
create trigger object_type_actions_check before insert or update on object_type_actions
    for each row execute function object_type_actions_check();

-- Opening actions: how an object of a type is opened. Each has a title, a
-- mode (read or write: the right the user needs on the object) and a
-- handler, the name of the client code that opens it, such as form-designer.
-- The first one the user may perform is the default, used on double click;
-- the others are offered as buttons. A type with none is shown as data.
create table object_type_openers (
    type_name text not null references object_types (name) on delete cascade,
    position  int not null check (position >= 0),
    title     text not null check (btrim(title) <> '' and length(title) <= 255),
    mode      text not null check (mode in ('read', 'write')),
    handler   text not null check (handler ~ '^[a-z][a-z0-9_-]*$' and length(handler) <= 63),
    primary key (type_name, position)
);


-- ===========================================================================
-- Objects
-- ===========================================================================

-- Every id written in a text, in lower case and without repeats.
create function uuids_in(t text) returns uuid[] language sql immutable parallel safe as $$
    select coalesce(array_agg(distinct lower(m[1])::uuid), '{}')
    from regexp_matches(coalesce(t, ''),
        '([0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12})', 'g') m
$$;

-- `kind` says how the content is stored; `type` what the object is.
-- Groups and roles are of kind 'principal'; access policies of kind 'acl'
-- keep their entries in `aces`.
create type object_kind as enum ('file', 'blob', 'text', 'form', 'acl', 'principal');

create table objects (
    id             uuid primary key default gen_random_uuid(),
    kind           object_kind not null,
    type           text not null check (type ~ '^[a-z][a-z0-9_-]*$'),
    name           text not null,
    -- Every object has an owner, the user who made it; objects made by the
    -- system have none.
    owner_id       uuid references users (id) on delete restrict,
    -- The access policy that controls it; a policy may control itself.
    acl_id         uuid not null references objects (id) on delete restrict,
    content_type   text,          -- MIME type, for files and binary objects
    bytes          bytea,         -- file and blob content
    text_content   text,          -- text content
    -- The form definition this data fills in; for a workflow run, the
    -- workflow it follows.
    form_schema    uuid references objects (id) on delete restrict,
    form_data      jsonb,         -- form content, and other JSON
    -- Hand over: the proposed owner takes it over when they still have the
    -- right to accept ownership.
    proposed_owner uuid references users (id) on delete set null,
    proposed_by    uuid references users (id) on delete set null,
    proposed_at    timestamptz,
    created_at     timestamptz not null default now(),
    updated_at     timestamptz not null default now(),
    -- The ids written in the content: the scripts and forms a workflow
    -- uses, the objects a form's fields name, links in a note, scripts a
    -- test calls by id. The Related list shows them both ways.
    refs           uuid[] not null generated always as (uuids_in(coalesce(form_data::text, text_content))) stored,
    -- Each kind carries exactly its own kind of content.
    constraint objects_content check (
        (kind in ('file', 'blob') and bytes is not null and text_content is null and form_data is null) or
        (kind = 'text' and text_content is not null and bytes is null and form_data is null) or
        (kind = 'form' and form_data is not null and bytes is null and text_content is null) or
        (kind in ('acl', 'principal') and bytes is null and text_content is null and form_data is null)
    ),
    constraint objects_acl_type check ((kind = 'acl') = (type = 'acl')),
    constraint objects_principal_type check ((kind = 'principal') = (type in ('group', 'role'))),
    constraint objects_type_fk foreign key (type) references object_types (name)
        on update restrict on delete restrict
);
create index objects_owner on objects (owner_id);
create index objects_type on objects (type);
create index objects_acl on objects (acl_id);
create index objects_form_data on objects using gin (form_data jsonb_path_ops);
create index objects_form_schema on objects (form_schema);
create index objects_refs on objects using gin (refs);

alter table principals add foreign key (object_id) references objects (id) on delete cascade;


-- ===========================================================================
-- Trees
-- ===========================================================================

-- An object does not live in one folder. A leaf places an object at a node
-- of a tree under a name of its own, and one object can have any number of
-- leaves, so the same objects can be arranged in several trees. Removing a
-- leaf or a node never removes an object. A tree's name is the name of its
-- root node.
create table trees (
    id         uuid primary key default gen_random_uuid(),
    created_at timestamptz not null default now()
);

create table nodes (
    id         uuid primary key default gen_random_uuid(),
    tree_id    uuid not null references trees (id) on delete cascade,
    parent_id  uuid,                      -- null only for the root node
    name       text not null check (btrim(name) <> '' and length(name) <= 255),
    acl_id     uuid not null references objects (id) on delete restrict,
    -- The types the "new item" dialog offers, in order. With types_only,
    -- objects of other types cannot be placed into the folder in any way:
    -- made, uploaded, moved, linked or retyped. What is in it already stays.
    -- A new folder starts with the settings of its parent.
    types      text[] not null default '{}',
    types_only boolean not null default false,
    created_at timestamptz not null default now(),
    unique (tree_id, id),
    -- The parent must be in the same tree. Deleting a node deletes its subtree.
    foreign key (tree_id, parent_id) references nodes (tree_id, id) on delete cascade
);
-- Exactly one root per tree.
create unique index nodes_one_root on nodes (tree_id) where parent_id is null;
create index nodes_children on nodes (parent_id);
create index nodes_acl on nodes (acl_id);

create table leaves (
    id         uuid primary key default gen_random_uuid(),
    node_id    uuid not null references nodes (id) on delete cascade,
    object_id  uuid not null references objects (id) on delete cascade,
    name       text not null check (btrim(name) <> '' and length(name) <= 255),
    acl_id     uuid not null references objects (id) on delete restrict,
    created_at timestamptz not null default now(),
    -- Names need not be unique, but the same object appears in a folder only once.
    unique (node_id, object_id)
);
create index leaves_object on leaves (object_id);
create index leaves_acl on leaves (acl_id);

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

-- A folder with types_only takes objects of its types only.
create function leaves_check_type() returns trigger language plpgsql as $$
declare
    folder nodes;
    ty text;
begin
    if tg_op = 'UPDATE' and new.node_id = old.node_id then
        return new;
    end if;
    select * into folder from nodes where id = new.node_id;
    if folder.types_only then
        select type into ty from objects where id = new.object_id;
        if ty <> all (folder.types) then
            raise exception 'the folder “%” does not take objects of the type %. It takes: %',
                folder.name,
                (select title from object_types where name = ty),
                coalesce((select string_agg(t.title, ', ' order by array_position(folder.types, t.name))
                          from object_types t where t.name = any (folder.types)), 'only folders')
                using errcode = 'OF010';
        end if;
    end if;
    return new;
end $$;
create trigger leaves_check_type before insert or update of node_id on leaves
    for each row execute function leaves_check_type();

create function objects_check_folder_types() returns trigger language plpgsql as $$
begin
    if new.type <> old.type and exists (
        select 1 from leaves l join nodes n on n.id = l.node_id
        where l.object_id = new.id and n.types_only and new.type <> all (n.types)
    ) then
        raise exception 'it is in a folder that does not take objects of the type %',
            (select title from object_types where name = new.type)
            using errcode = 'OF010';
    end if;
    return new;
end $$;
create trigger objects_check_folder_types before update of type on objects
    for each row execute function objects_check_folder_types();

-- The Trash: objects whose last place in the trees was deleted. An object
-- leaves it when it is placed in a folder again, however that happens.
create table trash (
    object_id  uuid primary key references objects (id) on delete cascade,
    -- The name of the place that was deleted last.
    name       text not null,
    -- The folder it was in, while that folder exists.
    node_id    uuid references nodes (id) on delete set null,
    deleted_by uuid references users (id) on delete set null,
    deleted_at timestamptz not null default now()
);
create index trash_deleted_by on trash (deleted_by);

create function trash_leave() returns trigger language plpgsql as $$
begin
    delete from trash where object_id = new.object_id;
    return null;
end $$;
create trigger leaves_leave_trash after insert on leaves
    for each row execute function trash_leave();


-- ===========================================================================
-- Access policies
-- ===========================================================================

-- An access policy (ACL) is an object of kind 'acl': a name and an ordered
-- list of nameless entries (ACE), each granting one principal a set of
-- rights. Rights only allow; there is no deny, so a user's rights are the
-- union over every entry that names the user, a group they belong to, a
-- role they have on the object, or Everyone. Every object, node and leaf
-- points at its controlling ACL, possibly itself for an ACL.
create table aces (
    acl_id         uuid not null references objects (id) on delete cascade,
    position       int not null,
    principal_id   uuid not null references principals (id) on delete cascade,
    rights         text[] not null,
    -- Where an entry's change-policy right may switch things to: policies
    -- (objects of kind acl) and folders (nodes), a folder meaning every
    -- policy in it or below it. Null means any policy.
    policy_targets uuid[],
    primary key (acl_id, position),
    constraint aces_rights_nonempty check (cardinality(rights) > 0),
    constraint aces_policy_targets check (
        policy_targets is null
        or (cardinality(policy_targets) > 0 and 'change-policy' = any(rights))
    )
);
create index aces_principal on aces (principal_id);

create function aces_check() returns trigger language plpgsql as $$
declare unknown text;
begin
    select r into unknown from unnest(new.rights) r
        where not exists (select 1 from actions where name = r) limit 1;
    if unknown is not null then
        raise exception 'there is no action %', unknown using errcode = 'OF007';
    end if;
    return new;
end
$$;
create trigger aces_check before insert or update of rights on aces
    for each row execute function aces_check();

-- The forest itself: write on its ACL allows creating trees, and new roots
-- get this ACL. Write on actions_acl_id allows managing the custom actions.
create table forest (
    id             boolean primary key default true check (id),
    acl_id         uuid not null references objects (id) on delete restrict,
    actions_acl_id uuid not null references objects (id) on delete restrict
);

-- acl_id must point at an ACL. Only a policy may control itself. Two
-- functions, because PL/pgSQL fixes the types of `new` in an expression on
-- its first call in a session, and the forest's id is not a uuid.
create function acl_id_check() returns trigger language plpgsql as $$
begin
    if not exists (select 1 from objects where id = new.acl_id and kind = 'acl') then
        raise exception 'the controlling object is not an access policy' using errcode = 'OF005';
    end if;
    return new;
end
$$;
create function objects_acl_id_check() returns trigger language plpgsql as $$
begin
    if new.acl_id = new.id then
        if new.kind <> 'acl' then
            raise exception 'only an access policy can control itself' using errcode = 'OF005';
        end if;
    elsif not exists (select 1 from objects where id = new.acl_id and kind = 'acl') then
        raise exception 'the controlling object is not an access policy' using errcode = 'OF005';
    end if;
    return new;
end
$$;
create trigger objects_acl_check before insert or update of acl_id on objects
    for each row execute function objects_acl_id_check();
create trigger nodes_acl_check before insert or update of acl_id on nodes
    for each row execute function acl_id_check();
create trigger leaves_acl_check before insert or update of acl_id on leaves
    for each row execute function acl_id_check();
create trigger forest_acl_check before insert or update of acl_id on forest
    for each row execute function acl_id_check();


-- ===========================================================================
-- History
-- ===========================================================================

-- Every earlier version of an object. Before an object row changes or is
-- deleted, its old version is copied here with `replaced_at`: the time the
-- new version was made (or the object was deleted). No foreign keys, so the
-- history outlives the object.
create table object_history (like objects);
alter table object_history add column replaced_at timestamptz not null default now();
alter table object_history add column history_id bigserial primary key;
create index object_history_object on object_history (id, replaced_at desc);

create function objects_keep_history() returns trigger language plpgsql as $$
begin
    insert into object_history select old.*, now();
    return null;
end $$;
create trigger objects_history_update after update on objects
    for each row when (old.* is distinct from new.*)
    execute function objects_keep_history();
create trigger objects_history_delete after delete on objects
    for each row execute function objects_keep_history();

-- Old entries of access policies and old members of groups, the same way.
-- Saving a policy or a group replaces all its rows in one transaction, so
-- rows with the same `replaced_at` are the whole old set.
create table aces_history (like aces);
alter table aces_history add column replaced_at timestamptz not null default now();
alter table aces_history add column history_id bigserial primary key;
create index aces_history_acl on aces_history (acl_id, replaced_at desc);

create function aces_keep_history() returns trigger language plpgsql as $$
begin
    insert into aces_history (acl_id, position, principal_id, rights, policy_targets, replaced_at)
    values (old.acl_id, old.position, old.principal_id, old.rights, old.policy_targets, now());
    return null;
end $$;
create trigger aces_history after update or delete on aces
    for each row execute function aces_keep_history();

create table memberships_history (like memberships);
alter table memberships_history add column replaced_at timestamptz not null default now();
alter table memberships_history add column history_id bigserial primary key;
create index memberships_history_group on memberships_history (group_id, replaced_at desc);

create function memberships_keep_history() returns trigger language plpgsql as $$
begin
    insert into memberships_history select old.*, now();
    return null;
end $$;
create trigger memberships_history after update or delete on memberships
    for each row execute function memberships_keep_history();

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
    ids         uuid[] not null default '{}',
    -- Done in god mode, where an administrator passes every policy.
    god         boolean not null default false,
    -- The AI agent that made the change, when one did.
    agent       text
);
create index activity_log_at on activity_log (at desc);
create index activity_log_ids on activity_log using gin (ids);
create index activity_log_actor on activity_log (actor_id, at desc);


-- ===========================================================================
-- Relations (docs/forest.md)
-- ===========================================================================

-- What can relate one object to another. A kind has two names, one for each
-- side: the invoice "belongs to" the contract, the contract "has" the
-- invoice. A symmetric kind has the same name twice. It may limit the types
-- on each side; an empty list takes any type. A kind is `parallel` if two
-- objects may be related by it more than once; otherwise once at most, and a
-- symmetric kind not the other way round either.
--
-- A kind is an object of type `relation-kind`, placed in trees and under an
-- access policy like any other. Its form data defines it:
--   {"name": "belongs-to", "title": "belongs to", "inverse_title": "has",
--    "description": "", "from_types": [], "to_types": [], "parallel": false}
-- and relation_kind_sync keeps this table in step, so that relations point
-- at a kind by name and the database checks them. Deleting the object
-- deletes the kind and its relations; the relations go to their history.
create table relation_kinds (
    name          text primary key check (name ~ '^[a-z][a-z0-9_-]*$' and length(name) <= 63),
    title         text not null check (btrim(title) <> '' and length(title) <= 255),
    inverse_title text not null check (btrim(inverse_title) <> '' and length(inverse_title) <= 255),
    description   text not null default '',
    from_types    text[] not null default '{}',
    to_types      text[] not null default '{}',
    parallel      boolean not null default false,
    object_id     uuid not null unique references objects (id) on delete cascade,
    created_at    timestamptz not null default now()
);

create function relation_kind_sync() returns trigger language plpgsql as $$
declare
    d jsonb := new.form_data;
    k relation_kinds;
    n text;
    t text;
    inv text;
    ft text[];
    tt text[];
    par boolean;
    bad text;
    twice bigint;
begin
    if new.type <> 'relation-kind' then
        raise exception 'a relation kind keeps its type' using errcode = 'OF013';
    end if;
    if jsonb_typeof(d) is distinct from 'object' then
        raise exception 'a relation kind is a JSON object with its name, title and inverse_title'
            using errcode = 'OF013';
    end if;
    n := btrim(coalesce(d ->> 'name', ''));
    if n !~ '^[a-z][a-z0-9_-]*$' or length(n) > 63 then
        raise exception 'the name of a relation kind is lower-case letters, digits, _ and -, starting with a letter: not “%”', n
            using errcode = 'OF013';
    end if;
    t := btrim(coalesce(d ->> 'title', ''));
    inv := coalesce(nullif(btrim(coalesce(d ->> 'inverse_title', '')), ''), t);
    if t = '' or length(t) > 255 or length(inv) > 255 then
        raise exception 'a relation kind needs a title, and the titles are at most 255 characters'
            using errcode = 'OF013';
    end if;
    if jsonb_typeof(d -> 'from_types') not in ('array', 'null')
        or jsonb_typeof(d -> 'to_types') not in ('array', 'null') then
        raise exception 'from_types and to_types are lists of type names' using errcode = 'OF013';
    end if;
    if jsonb_typeof(d -> 'parallel') not in ('boolean', 'null') then
        raise exception 'parallel is true or false' using errcode = 'OF013';
    end if;
    ft := array(select x from jsonb_array_elements_text(coalesce(d -> 'from_types', '[]')) with ordinality e (x, i)
                where btrim(x) <> '' group by x order by min(i));
    tt := array(select x from jsonb_array_elements_text(coalesce(d -> 'to_types', '[]')) with ordinality e (x, i)
                where btrim(x) <> '' group by x order by min(i));
    select x into bad from unnest(ft || tt) x
        where not exists (select 1 from object_types o where o.name = x) limit 1;
    if bad is not null then
        raise exception 'there is no type “%”', bad using errcode = 'OF013';
    end if;
    par := coalesce((d ->> 'parallel')::boolean, false);

    select * into k from relation_kinds where object_id = new.id;
    if not found then
        if exists (select 1 from relation_kinds where name = n) then
            raise exception 'there is already a relation kind named “%”', n using errcode = 'OF012';
        end if;
        insert into relation_kinds (name, title, inverse_title, description, from_types, to_types, parallel, object_id)
            values (n, t, inv, btrim(coalesce(d ->> 'description', '')), ft, tt, par, new.id);
        return null;
    end if;
    if k.name <> n then
        raise exception 'a relation kind keeps its name, “%”', k.name using errcode = 'OF013';
    end if;
    -- Once, or once either way round, only if no two are related more often.
    if not par and (k.parallel or (t = inv and k.title <> k.inverse_title)) then
        select count(*) into twice from (
            select 1 from relations where kind = n
            group by case when t = inv then least(from_id, to_id) else from_id end,
                     case when t = inv then greatest(from_id, to_id) else to_id end
            having count(*) > 1) x;
        if twice > 0 then
            raise exception '% of objects % related as “%” more than once%; remove the extra relations first',
                case when twice = 1 then '1 pair' else twice || ' pairs' end,
                case when twice = 1 then 'is' else 'are' end, t,
                case when t = inv then ', counting both ways round' else '' end
                using errcode = 'OF012';
        end if;
    end if;
    update relation_kinds set title = t, inverse_title = inv,
            description = btrim(coalesce(d ->> 'description', '')),
            from_types = ft, to_types = tt, parallel = par
        where object_id = new.id;
    return null;
end $$;
create trigger objects_relation_kind_insert after insert on objects
    for each row when (new.type = 'relation-kind')
    execute function relation_kind_sync();
create trigger objects_relation_kind_update after update of form_data, type on objects
    for each row when (new.type = 'relation-kind' or old.type = 'relation-kind')
    execute function relation_kind_sync();

-- One relation: `from_id` is to `to_id` what the kind's title says, and
-- `to_id` to `from_id` what its inverse title says. Making or removing one
-- needs read and relate on both objects. Removing the kind removes them.
create table relations (
    id              uuid primary key default gen_random_uuid(),
    kind            text not null references relation_kinds (name) on update restrict on delete cascade,
    from_id         uuid not null references objects (id) on delete cascade,
    to_id           uuid not null references objects (id) on delete cascade,
    created_by      uuid references users (id) on delete set null,
    -- The name at the time; `login/user` when acting in someone's name.
    created_by_name text not null,
    created_at      timestamptz not null default now(),
    -- The kind's `parallel`, kept here for the unique index below; the
    -- triggers set it.
    parallel        boolean not null default false,
    check (from_id <> to_id)
);
create unique index relations_once on relations (kind, from_id, to_id) where not parallel;
create index relations_from on relations (from_id);
create index relations_to on relations (to_id);

create function relations_check() returns trigger language plpgsql as $$
declare
    k relation_kinds;
    ty text;
begin
    select * into k from relation_kinds where name = new.kind;
    new.parallel := k.parallel;
    -- A symmetric kind relates the two either way round, once.
    if not k.parallel and k.title = k.inverse_title and exists (
        select 1 from relations r where r.kind = new.kind and r.from_id = new.to_id
            and r.to_id = new.from_id and r.id <> new.id) then
        raise exception 'these two are related as “%” already', k.title
            using errcode = 'OF012';
    end if;
    if tg_op = 'UPDATE' and new.kind = old.kind and new.from_id = old.from_id
        and new.to_id = old.to_id then
        return new;
    end if;
    if cardinality(k.from_types) > 0 then
        select type into ty from objects where id = new.from_id;
        if ty <> all (k.from_types) then
            raise exception '“%” relates only %, not %', k.title,
                (select string_agg(t.title, ', ') from object_types t where t.name = any (k.from_types)),
                (select title from object_types where name = ty)
                using errcode = 'OF011';
        end if;
    end if;
    if cardinality(k.to_types) > 0 then
        select type into ty from objects where id = new.to_id;
        if ty <> all (k.to_types) then
            raise exception '“%” relates to %, not to %', k.title,
                (select string_agg(t.title, ', ') from object_types t where t.name = any (k.to_types)),
                (select title from object_types where name = ty)
                using errcode = 'OF011';
        end if;
    end if;
    return new;
end $$;
create trigger relations_check before insert or update on relations
    for each row execute function relations_check();

-- A kind made parallel, or no longer, passes it on to its relations;
-- relation_kind_sync has made sure no two are related twice.
create function relation_kinds_parallel() returns trigger language plpgsql as $$
begin
    update relations set parallel = new.parallel where kind = new.name;
    return null;
end $$;
create trigger relation_kinds_parallel after update of parallel on relation_kinds
    for each row when (old.parallel is distinct from new.parallel)
    execute function relation_kinds_parallel();

-- Removed relations, like the history of policies and groups.
create table relations_history (like relations);
alter table relations_history add column replaced_at timestamptz not null default now();
alter table relations_history add column history_id bigserial primary key;
create index relations_history_from on relations_history (from_id, replaced_at desc);
create index relations_history_to on relations_history (to_id, replaced_at desc);

create function relations_keep_history() returns trigger language plpgsql as $$
begin
    insert into relations_history select old.*, now();
    return null;
end $$;
create trigger relations_history after update of kind, from_id, to_id or delete on relations
    for each row execute function relations_keep_history();


-- ===========================================================================
-- Inbox
-- ===========================================================================

-- Entries in a user's inbox: an administrator making them the owner of an
-- object, or a hand over to them. They stay until the user removes them, so
-- the user can still find the object; removing one never touches the object.
create table inbox_notices (
    id         uuid primary key default gen_random_uuid(),
    user_id    uuid not null references users (id) on delete cascade,
    object_id  uuid not null references objects (id) on delete cascade,
    kind       text not null check (kind in ('owner-set', 'handover')),
    by_user    uuid references users (id) on delete set null,
    created_at timestamptz not null default now()
);
create index inbox_notices_user on inbox_notices (user_id, created_at desc);

-- A hand over to a whole group: whoever in it takes the object first owns it.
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


-- ===========================================================================
-- Workflows (docs/workflow.md)
-- ===========================================================================

create function workflow_frozen() returns trigger language plpgsql as $$
begin
    raise exception '% does not change',
        case tg_table_name when 'workflow_versions' then 'a published version of a workflow'
                           else 'a step of a workflow run' end
        using errcode = 'OF009';
end $$;

-- Published versions, M.m.p, with copies of their scripts and action forms.
-- Frozen: only who published may be cleared, when that user is deleted.
create table workflow_versions (
    workflow_id       uuid not null references objects (id) on delete cascade,
    major             int not null check (major >= 0),
    minor             int not null check (minor >= 0),
    patch             int not null check (patch >= 0),
    definition        jsonb not null,
    published_at      timestamptz not null default now(),
    published_by      uuid references users (id) on delete set null,
    -- The name at the time; `login/user` when acting in someone's name.
    published_by_name text not null,
    primary key (workflow_id, major, minor, patch)
);
create trigger workflow_versions_frozen
    before update of workflow_id, major, minor, patch, definition, published_at, published_by_name
    on workflow_versions for each row execute function workflow_frozen();

-- A run is an object of type workflow-instance; its `form_schema` is the
-- workflow it follows, as that of a filled form is its form definition.
create table workflow_runs (
    run_id      uuid primary key references objects (id) on delete cascade,
    workflow_id uuid not null references objects (id) on delete restrict,
    -- The run follows the newest published version of this major version.
    major       int not null,
    state       text not null,
    step        int not null default 0 check (step >= 0),
    main_form   uuid not null references objects (id) on delete restrict
);
create index workflow_runs_workflow on workflow_runs (workflow_id);
create index workflow_runs_form on workflow_runs (main_form);

-- One row per step, never changed. Step 0 is the start.
create table workflow_steps (
    run_id     uuid not null references workflow_runs (run_id) on delete cascade,
    step       int not null,
    at         timestamptz not null default now(),
    user_id    uuid references users (id) on delete set null,
    -- The name at the time; `login/user` when acting in someone's name.
    by_name    text not null,
    version    text not null,
    from_state text,
    action     text,
    result     text,
    to_state   text not null,
    -- What was filled in for the step, and the form as it was then.
    input      jsonb,
    input_form jsonb,
    automatic  boolean not null default false,
    -- Whom the step offered the run to.
    handed_to  text,
    -- The policy the step put the run and its main form under, when the
    -- state it led to names one.
    policy_id  uuid references objects (id) on delete set null,
    -- What the step's script said with explain(), in order.
    explained  text[] not null default '{}',
    -- The relations the step's script made and removed, in order: each
    -- {"do": "relate" | "unrelate", "kind", "title", "from", "to"}, and
    -- "relation", the id of one removed. See src/relations.rs, Planned.
    relations  jsonb not null default '[]',
    primary key (run_id, step),
    check ((step = 0) = (action is null))
);
create trigger workflow_steps_frozen
    before update of run_id, step, at, by_name, version, from_state, action, result,
        to_state, input, input_form, automatic, handed_to, explained
    on workflow_steps for each row execute function workflow_frozen();

create table workflow_attachments (
    run_id    uuid not null references workflow_runs (run_id) on delete cascade,
    object_id uuid not null references objects (id) on delete cascade,
    -- The step the run was at.
    step      int not null,
    at        timestamptz not null default now(),
    by_name   text not null,
    primary key (run_id, object_id)
);
create index workflow_attachments_object on workflow_attachments (object_id);


-- ===========================================================================
-- Import, export and the linked directory (docs/import-export.md)
-- ===========================================================================

-- The content of each object as it was when it was last exported or
-- imported, as an md5 of the stored text or JSON. An import says which
-- objects were changed in Officia since.
create table definition_sync (
    object_id uuid primary key references objects (id) on delete cascade,
    hash      text not null,
    at        timestamptz not null default now()
);

-- Which directory and folder the files below belong to. When the settings
-- name another, what is known of the files is forgotten.
create table link_state (
    single    boolean primary key default true check (single),
    dir       text not null,
    folder_id uuid not null
);

-- Each file as Officia last read or wrote it, as a SHA-256 of its bytes. A
-- file that is different on disk was changed by someone else, and is not
-- overwritten.
create table link_files (
    path text primary key,
    hash text not null,
    at   timestamptz not null default now()
);


-- ===========================================================================
-- Login, settings and AI agents
-- ===========================================================================

create table sessions (
    -- SHA-256 of the cookie value, in hex; the value itself is not kept.
    token_hash  text primary key,
    user_id     uuid not null references users (id) on delete cascade,
    created_at  timestamptz not null default now(),
    seen_at     timestamptz not null default now(),
    -- The password was right, and the code too when the user has 2FA.
    -- Until then the session only lets the code be entered.
    verified    boolean not null
);
create index sessions_user on sessions (user_id);

-- Wrong passwords and 2FA codes in a row, per user name as typed (lower
-- case), for unknown names too, so a lock tells nobody which names exist.
create table login_failures (
    username     text primary key,
    failures     integer not null default 0,
    last_at      timestamptz not null default now(),
    locked_until timestamptz
);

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


-- ===========================================================================
-- Built-in data. The server knows these ids.
-- ===========================================================================

insert into actions (name, title, description, builtin) values
    ('read', 'Read', 'See it. A folder: list what is inside. An object: open it.', true),
    ('write', 'Write', 'Change it. A folder: add and remove things inside, rename it. A leaf: rename it.', true),
    ('delete', 'Delete', 'Remove it. A leaf: take it out of its folder.', true),
    ('change-policy', 'Change policy', 'Put it under another access policy.', true),
    ('hand-over', 'Hand over', 'Propose another user as the owner.', true),
    ('accept-ownership', 'Accept ownership', 'Become the owner when proposed.', true),
    ('relate', 'Relate', 'Relate it to other objects, and remove its relations. Needed on both objects.', true),
    ('publish', 'Publish', 'Put a new version of a workflow in effect, with its scripts.', false),
    ('import', 'Import', 'A folder: import definitions from files into it.', true);

insert into object_types (name, title, description, builtin) values
    ('note', 'Note', 'Plain text.', true),
    ('markdown-note', 'Markdown note', 'Text formatted with Markdown.', true),
    ('file', 'File', 'An uploaded file.', true),
    ('form-definition', 'Form definition', 'The design of a form.', true),
    ('form-data', 'Filled form', 'The data entered into a form.', true),
    ('workflow-definition', 'Workflow', 'States, and the actions that lead from one to another.', true),
    ('workflow-action-form', 'Workflow action form', 'The form a step of a workflow asks for.', true),
    ('workflow-script', 'Workflow script',
     'Starlark code that decides when an action is offered and what its result is.', true),
    ('workflow-test', 'Workflow test',
     'Starlark tests of workflow scripts: made-up runs, and what the scripts should do with them.', true),
    ('workflow-instance', 'Workflow run', 'One run of a workflow.', true),
    ('acl', 'Access policy', 'Says who may do what with the things it controls.', true),
    ('group', 'Group', 'Users, groups and roles: who people are.', true),
    ('role', 'Role', 'Users, groups and roles: what people do.', true),
    ('relation-kind', 'Relation kind', 'How one object can be related to another, named from both sides.', true);

insert into object_type_actions (type_name, action_name) values
    ('workflow-definition', 'publish');

-- A filled form opens in its form; the JSON editor and viewer take over for
-- data that fills in no form definition. A role is shown, not edited as a
-- member list.
insert into object_type_openers (type_name, position, title, mode, handler) values
    ('note', 0, 'Edit', 'write', 'text-editor'),
    ('note', 1, 'View', 'read', 'text-view'),
    ('markdown-note', 0, 'Edit', 'write', 'markdown-editor'),
    ('markdown-note', 1, 'View', 'read', 'markdown-view'),
    ('file', 0, 'Open', 'read', 'file-open'),
    ('file', 1, 'Download', 'read', 'download'),
    ('form-definition', 0, 'Design', 'write', 'form-designer'),
    ('form-definition', 1, 'Preview', 'read', 'form-preview'),
    ('form-definition', 2, 'View data', 'read', 'data-view'),
    ('form-data', 0, 'Fill in', 'write', 'form-fill'),
    ('form-data', 1, 'View', 'read', 'form-view'),
    ('form-data', 2, 'Edit as JSON', 'write', 'data-editor'),
    ('form-data', 3, 'View data', 'read', 'data-view'),
    ('workflow-definition', 0, 'Design', 'write', 'workflow-designer'),
    ('workflow-definition', 1, 'View', 'read', 'workflow-view'),
    ('workflow-definition', 2, 'View data', 'read', 'data-view'),
    ('workflow-action-form', 0, 'Design', 'write', 'form-designer'),
    ('workflow-action-form', 1, 'Preview', 'read', 'form-preview'),
    ('workflow-action-form', 2, 'View data', 'read', 'data-view'),
    ('workflow-script', 0, 'Edit', 'write', 'script-editor'),
    ('workflow-script', 1, 'View', 'read', 'script-view'),
    ('workflow-test', 0, 'Edit', 'write', 'test-editor'),
    ('workflow-test', 1, 'Run', 'read', 'test-run'),
    ('workflow-test', 2, 'View', 'read', 'test-view'),
    ('workflow-instance', 0, 'Open', 'read', 'workflow-run'),
    ('workflow-instance', 1, 'View data', 'read', 'data-view'),
    ('acl', 0, 'Edit policy', 'write', 'acl-editor'),
    ('acl', 1, 'View policy', 'read', 'acl-editor'),
    ('group', 0, 'Edit members', 'write', 'group-editor'),
    ('group', 1, 'View members', 'read', 'group-editor'),
    ('role', 0, 'View role', 'read', 'group-editor'),
    ('relation-kind', 0, 'Edit', 'write', 'relation-kind-editor'),
    ('relation-kind', 1, 'View', 'read', 'relation-kind-editor'),
    ('relation-kind', 2, 'View data', 'read', 'data-view');

-- The system policy, "Administrators only", controls itself and, at first,
-- everything else.
insert into objects (id, kind, type, name, acl_id) values
    ('00000000-0000-0000-0000-0000000000a1', 'acl', 'acl', 'Administrators only',
     '00000000-0000-0000-0000-0000000000a1'),
    ('00000000-0000-0000-0000-0000000000b1', 'principal', 'group', 'Everyone',
     '00000000-0000-0000-0000-0000000000a1'),
    ('00000000-0000-0000-0000-0000000000b2', 'principal', 'group', 'Administrators',
     '00000000-0000-0000-0000-0000000000a1'),
    ('00000000-0000-0000-0000-0000000000b3', 'principal', 'role', 'Owner',
     '00000000-0000-0000-0000-0000000000a1');

-- Everyone: every user, without a membership row. Administrators: the
-- members get every right through the system policy. Owner: an object's
-- owner.
insert into principals (id, kind, name, object_id) values
    ('00000000-0000-0000-0000-000000000001', 'group', 'Everyone',
     '00000000-0000-0000-0000-0000000000b1'),
    ('00000000-0000-0000-0000-000000000002', 'group', 'Administrators',
     '00000000-0000-0000-0000-0000000000b2'),
    ('00000000-0000-0000-0000-000000000003', 'role', 'Owner',
     '00000000-0000-0000-0000-0000000000b3');

insert into aces (acl_id, position, principal_id, rights) values
    ('00000000-0000-0000-0000-0000000000a1', 0, '00000000-0000-0000-0000-000000000002',
     array['read', 'write', 'delete', 'change-policy', 'relate', 'publish', 'import']);

insert into forest (acl_id, actions_acl_id) values
    ('00000000-0000-0000-0000-0000000000a1', '00000000-0000-0000-0000-0000000000a1');
