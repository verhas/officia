-- Names of actions, types and handlers may hold `_`, as the keys of forms,
-- roles and workflows do.
alter table actions drop constraint actions_name_check,
    add constraint actions_name_check check (name ~ '^[a-z][a-z0-9_-]*$' and length(name) <= 63);
alter table object_types drop constraint object_types_name_check,
    add constraint object_types_name_check check (name ~ '^[a-z][a-z0-9_-]*$' and length(name) <= 63);
alter table objects drop constraint objects_type_check,
    add constraint objects_type_check check (type ~ '^[a-z][a-z0-9_-]*$');
alter table object_type_openers drop constraint object_type_openers_handler_check,
    add constraint object_type_openers_handler_check
        check (handler ~ '^[a-z][a-z0-9_-]*$' and length(handler) <= 63);
