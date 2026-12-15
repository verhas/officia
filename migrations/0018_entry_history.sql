-- Old entries of access policies and old members of groups, like
-- object_history: a row is copied here when it is changed or removed, with
-- the time its replacement was made. Saving a policy or a group replaces all
-- its rows in one transaction, so rows with the same `replaced_at` are the
-- whole old set.
create table aces_history (like aces);
alter table aces_history add column replaced_at timestamptz not null default now();
alter table aces_history add column history_id bigserial primary key;
create index aces_history_acl on aces_history (acl_id, replaced_at desc);

create table memberships_history (like memberships);
alter table memberships_history add column replaced_at timestamptz not null default now();
alter table memberships_history add column history_id bigserial primary key;
create index memberships_history_group on memberships_history (group_id, replaced_at desc);

create function aces_keep_history() returns trigger language plpgsql as $$
begin
    insert into aces_history select old.*, now();
    return null;
end $$;
create trigger aces_history after update or delete on aces
    for each row execute function aces_keep_history();

create function memberships_keep_history() returns trigger language plpgsql as $$
begin
    insert into memberships_history select old.*, now();
    return null;
end $$;
create trigger memberships_history after update or delete on memberships
    for each row execute function memberships_keep_history();
