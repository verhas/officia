-- Actions done in god mode, where an administrator passes every policy, are
-- marked in the activity log.
alter table activity_log add column god boolean not null default false;
