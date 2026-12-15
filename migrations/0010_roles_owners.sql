-- Roles are relations between a user and an object, not memberships.
--
-- A user has a role on an object when the object says so: Owner is the
-- object's owner, and any other role is a field of a filled form whose key is
-- the role's key and whose value is the user (or a list of users). An access
-- policy entry for a role gives its rights to whoever has that role on the
-- object being checked. Roles have no members.
--
-- Every object has an owner, the user who made it, and may have a proposed
-- owner during a hand over: the proposed owner takes it over when they still
-- have the right to accept ownership.

-- Roles with members were used as groups: they become groups.
update objects o set type = 'group'
    from principals p
    where p.object_id = o.id and p.kind = 'role'
      and exists (select 1 from memberships m where m.group_id = p.id);
update principals p set kind = 'group'
    where p.kind = 'role' and exists (select 1 from memberships m where m.group_id = p.id);
delete from memberships where member_id in (select id from principals where kind = 'role');

create or replace function memberships_check() returns trigger language plpgsql as $$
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

-- The key a role is found under in form data: its name in lower case, with
-- every run of other characters turned into an underscore.
alter table principals add column role_key text generated always as (
    case when kind = 'role'
         then btrim(lower(regexp_replace(name, '[^A-Za-z0-9]+', '_', 'g')), '_') end
) stored;
create unique index principals_role_key on principals (role_key) where role_key is not null;

-- The built-in Owner role.
insert into objects (id, kind, type, name, acl_id) values
    ('00000000-0000-0000-0000-0000000000b3', 'principal', 'role', 'Owner',
     '00000000-0000-0000-0000-0000000000a1');
insert into principals (id, kind, name, object_id) values
    ('00000000-0000-0000-0000-000000000003', 'role', 'Owner',
     '00000000-0000-0000-0000-0000000000b3');

-- Hand over.
alter table objects
    add column proposed_owner uuid references users (id) on delete set null,
    add column proposed_by    uuid references users (id) on delete set null,
    add column proposed_at    timestamptz;

insert into actions (name, title, description, builtin) values
    ('hand-over', 'Hand over', 'Propose another user as the owner.', false),
    ('accept-ownership', 'Accept ownership', 'Become the owner when proposed.', false)
    on conflict do nothing;
insert into object_type_actions (type_name, action_name)
    select t.name, a from object_types t cross join (values ('hand-over'), ('accept-ownership')) v(a)
    where t.name not in ('acl', 'group', 'role')
    on conflict do nothing;

-- A role is shown, not edited as a member list.
update object_type_openers set title = 'View role', mode = 'read'
    where type_name = 'role' and position = 0;
delete from object_type_openers where type_name = 'role' and position = 1;
