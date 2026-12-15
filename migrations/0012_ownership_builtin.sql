-- Hand over and accept ownership apply to every object, like read and write:
-- they become built-in actions. Built-in actions are never listed on types.
delete from object_type_actions where action_name in ('hand-over', 'accept-ownership');
alter table actions disable trigger actions_guard;
update actions set builtin = true where name in ('hand-over', 'accept-ownership');
alter table actions enable trigger actions_guard;
