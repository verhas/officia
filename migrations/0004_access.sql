-- Access control.
--
-- Principals are users, groups and roles. An access policy (ACL) is an object
-- of kind 'acl': a name and an ordered list of nameless access control entries
-- (ACE), each granting one principal a set of rights. Rights only allow; there
-- is no deny, so a user's rights are the union over every entry that names the
-- user, a group or role the user belongs to, or Everyone.
--
-- Every object, node and leaf points at its controlling ACL. ACLs are objects,
-- so each ACL is controlled by an ACL too, possibly itself.

create type principal_kind as enum ('user', 'group', 'role');

create table principals (
    id         uuid primary key default gen_random_uuid(),
    kind       principal_kind not null,
    name       text not null check (btrim(name) <> '' and length(name) <= 255),
    created_at timestamptz not null default now(),
    unique (kind, name)
);

-- A user is a principal with the same id.
insert into principals (id, kind, name) select id, 'user', username from users;
alter table users add foreign key (id) references principals (id) on delete cascade;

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

-- Groups and roles contain users, groups and roles. Cycles are harmless: the
-- membership closure is computed with UNION, which stops on repeats.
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
    return new;
end
$$;
create trigger memberships_check before insert or update on memberships
    for each row execute function memberships_check();

-- Built-in principals, with fixed ids the server knows.
-- Everyone: every user, without a membership row.
-- Administrators: the members get every right through the system ACL.
insert into principals (id, kind, name) values
    ('00000000-0000-0000-0000-000000000001', 'group', 'Everyone'),
    ('00000000-0000-0000-0000-000000000002', 'group', 'Administrators');
insert into memberships (group_id, member_id)
    select '00000000-0000-0000-0000-000000000002', id from users;

-- Objects made by the system have no owner.
alter table objects alter column owner_id drop not null;

-- An ACL keeps its entries in `aces`, so it has no content column of its own.
-- Policies made as JSON before this migration become empty policies.
alter table objects drop constraint objects_check;
update objects set kind = 'acl', bytes = null, text_content = null, form_data = null,
                   content_type = null
    where type = 'acl';
alter table objects add constraint objects_content check (
    (kind in ('file', 'blob') and bytes is not null and text_content is null and form_data is null) or
    (kind = 'text' and text_content is not null and bytes is null and form_data is null) or
    (kind = 'form' and form_data is not null and bytes is null and text_content is null) or
    (kind = 'acl' and bytes is null and text_content is null and form_data is null)
);
alter table objects add constraint objects_acl_type check ((kind = 'acl') = (type = 'acl'));

create table aces (
    acl_id       uuid not null references objects (id) on delete cascade,
    position     int not null,
    principal_id uuid not null references principals (id) on delete cascade,
    rights       text[] not null check (
        cardinality(rights) > 0 and rights <@ array['read', 'write', 'delete']
    ),
    primary key (acl_id, position)
);
create index aces_principal on aces (principal_id);

-- The system ACL: Administrators may do everything. It controls itself.
insert into objects (id, kind, type, name)
    values ('00000000-0000-0000-0000-0000000000a1', 'acl', 'acl', 'Administrators only');
insert into aces (acl_id, position, principal_id, rights)
    values ('00000000-0000-0000-0000-0000000000a1', 0,
            '00000000-0000-0000-0000-000000000002', array['read', 'write', 'delete']);

alter table objects add column acl_id uuid references objects (id) on delete restrict;
update objects set acl_id = '00000000-0000-0000-0000-0000000000a1';
alter table objects alter column acl_id set not null;

alter table nodes add column acl_id uuid references objects (id) on delete restrict;
update nodes set acl_id = '00000000-0000-0000-0000-0000000000a1';
alter table nodes alter column acl_id set not null;

alter table leaves add column acl_id uuid references objects (id) on delete restrict;
update leaves set acl_id = '00000000-0000-0000-0000-0000000000a1';
alter table leaves alter column acl_id set not null;

create index objects_acl on objects (acl_id);
create index nodes_acl on nodes (acl_id);
create index leaves_acl on leaves (acl_id);

-- The forest itself: write on its ACL allows creating trees, and new roots get
-- this ACL.
create table forest (
    id     boolean primary key default true check (id),
    acl_id uuid not null references objects (id) on delete restrict
);
insert into forest (acl_id) values ('00000000-0000-0000-0000-0000000000a1');

-- acl_id must point at an ACL.
create function acl_id_check() returns trigger language plpgsql as $$
begin
    if tg_table_name = 'objects' and new.acl_id = new.id then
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
    for each row execute function acl_id_check();
create trigger nodes_acl_check before insert or update of acl_id on nodes
    for each row execute function acl_id_check();
create trigger leaves_acl_check before insert or update of acl_id on leaves
    for each row execute function acl_id_check();
create trigger forest_acl_check before insert or update of acl_id on forest
    for each row execute function acl_id_check();
