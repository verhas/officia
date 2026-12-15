-- The inbox keeps its entries until the user removes them. A hand over is now
-- an entry too: it stays after the user takes the object over (or declines),
-- so they can still find the object and move it into one of their folders.
-- Removing an entry never touches the object.
alter table inbox_notices drop constraint inbox_notices_kind_check;
alter table inbox_notices add constraint inbox_notices_kind_check
    check (kind in ('owner-set', 'handover'));

-- Hand overs in progress get their entry.
insert into inbox_notices (user_id, object_id, kind, by_user, created_at)
    select proposed_owner, id, 'handover', proposed_by, coalesce(proposed_at, now())
    from objects where proposed_owner is not null;
