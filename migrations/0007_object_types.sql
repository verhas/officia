-- Object types and the actions that apply to them.
--
-- Every object has a type. The four built-in actions (read, write, delete,
-- change-policy) apply to every type. A type lists the further, custom actions
-- that make sense for it, such as approve for an invoice. The access policy
-- editor shows those columns only, and a form designed on a type will offer
-- the user what the type allows.
--
-- Built-in types cannot be renamed or removed; their action lists can be
-- edited. Users add their own types. A type in use by an object cannot be
-- removed.

create table object_types (
    name        text primary key check (name ~ '^[a-z][a-z0-9-]*$' and length(name) <= 63),
    title       text not null check (btrim(title) <> '' and length(title) <= 255),
    description text not null default '',
    builtin     boolean not null default false,
    created_at  timestamptz not null default now()
);

insert into object_types (name, title, description, builtin) values
    ('note', 'Note', 'Plain text.', true),
    ('file', 'File', 'An uploaded file.', true),
    ('form-definition', 'Form definition', 'The design of a form.', true),
    ('form-data', 'Filled form', 'The data entered into a form.', true),
    ('workflow-definition', 'Workflow', 'A workflow script.', true),
    ('workflow-instance', 'Workflow run', 'One run of a workflow.', true),
    ('acl', 'Access policy', 'Says who may do what with the things it controls.', true),
    ('group', 'Group', 'Users, groups and roles: who people are.', true),
    ('role', 'Role', 'Users, groups and roles: what people do.', true);

-- Types already used by objects but not listed above become custom types.
insert into object_types (name, title)
    select distinct type, type from objects on conflict do nothing;

alter table objects add constraint objects_type_fk
    foreign key (type) references object_types (name) on update restrict on delete restrict;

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
