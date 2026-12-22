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
