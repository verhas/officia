-- Users and principals stay in step. A user is a principal with the same id:
-- inserting or renaming a user writes its principal (users_principal), and
-- deleting a user's principal deletes the user (the foreign key cascades).
-- Deleting a user now deletes its principal too, with its memberships and the
-- policy entries that name it. A user who still owns objects cannot be
-- deleted: their objects go to another owner first.
create function users_principal_delete() returns trigger language plpgsql as $$
begin
    delete from principals where id = old.id and kind = 'user';
    return old;
end
$$;
create trigger users_principal_delete after delete on users
    for each row execute function users_principal_delete();

-- Principals left behind by users deleted before this migration.
delete from principals p
    where p.kind = 'user' and not exists (select 1 from users u where u.id = p.id);
