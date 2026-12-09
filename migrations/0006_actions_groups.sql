-- Actions and groups as objects.
--
-- 1. The rights an access policy can grant are rows of `actions`. Four are
--    built in and cannot be removed; users add their own, which scripts check.
-- 2. A new built-in right, change-policy, controls who may put a thing under
--    another access policy. Until now write did that, so every entry with
--    write gets change-policy too.
-- 3. Groups and roles are objects of kind 'principal', placed in trees like
--    everything else. The object's policy controls the group: read shows its
--    members, write changes them or renames the group, delete removes it.

create table actions (
    name        text primary key check (name ~ '^[a-z][a-z0-9-]*$' and length(name) <= 63),
    title       text not null check (btrim(title) <> '' and length(title) <= 255),
    description text not null default '',
    builtin     boolean not null default false,
    created_at  timestamptz not null default now()
);
insert into actions (name, title, description, builtin) values
    ('read', 'Read', 'See it. A folder: list what is inside. An object: open it.', true),
    ('write', 'Write', 'Change it. A folder: add and remove things inside, rename it. A leaf: rename it.', true),
    ('delete', 'Delete', 'Remove it. A leaf: take it out of its folder.', true),
    ('change-policy', 'Change policy', 'Put it under another access policy.', true);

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

alter table aces drop constraint aces_rights_check;
alter table aces add constraint aces_rights_nonempty check (cardinality(rights) > 0);
update aces set rights = rights || array['change-policy'] where 'write' = any(rights);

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

-- Write on this ACL allows managing the custom actions.
alter table forest add column actions_acl_id uuid references objects (id) on delete restrict;
update forest set actions_acl_id = '00000000-0000-0000-0000-0000000000a1';
alter table forest alter column actions_acl_id set not null;

-- Groups and roles as objects.
alter table objects drop constraint objects_content;
alter table objects add constraint objects_content check (
    (kind in ('file', 'blob') and bytes is not null and text_content is null and form_data is null) or
    (kind = 'text' and text_content is not null and bytes is null and form_data is null) or
    (kind = 'form' and form_data is not null and bytes is null and text_content is null) or
    (kind in ('acl', 'principal') and bytes is null and text_content is null and form_data is null)
);
alter table objects add constraint objects_principal_type
    check ((kind = 'principal') = (type in ('group', 'role')));

-- A group or role is the principal whose object it is. Deleting the object
-- deletes the principal, its memberships and the entries that name it.
alter table principals add column object_id uuid unique references objects (id) on delete cascade;
alter table principals add constraint principals_object
    check ((kind = 'user') = (object_id is null)) not valid;

insert into objects (id, kind, type, name, acl_id)
    select gen_random_uuid(), 'principal', kind::text, name, '00000000-0000-0000-0000-0000000000a1'
    from principals where kind <> 'user';
update principals p set object_id = o.id
    from objects o where o.kind = 'principal' and o.type = p.kind::text and o.name = p.name
    and p.kind <> 'user';
alter table principals validate constraint principals_object;
