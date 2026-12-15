-- Every earlier version of an object. Before an object row changes or is
-- deleted, its old version is copied here with `replaced_at`: the time the
-- new version was made (or the object was deleted). No foreign key, so the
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
