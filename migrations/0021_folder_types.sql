-- Which types of objects a folder offers, and whether it takes only those.
--
-- `types` is in the order the "new item" dialog offers them. With
-- `types_only`, objects of other types cannot be placed into the folder in
-- any way: made, uploaded, moved, linked or retyped. What is in it already
-- stays. A new folder starts with the settings of its parent.
alter table nodes
    add column types      text[]  not null default '{}',
    add column types_only boolean not null default false;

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

create function object_types_leave_folders() returns trigger language plpgsql as $$
begin
    update nodes set types = array_remove(types, old.name) where old.name = any (types);
    return null;
end $$;
create trigger object_types_leave_folders after delete on object_types
    for each row execute function object_types_leave_folders();

-- A note with formatting.
insert into object_types (name, title, description, builtin) values
    ('markdown-note', 'Markdown note', 'Text formatted with Markdown.', true);
insert into object_type_openers (type_name, position, title, mode, handler) values
    ('markdown-note', 0, 'Edit', 'write', 'markdown-editor'),
    ('markdown-note', 1, 'View', 'read', 'markdown-view');
