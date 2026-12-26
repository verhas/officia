-- Tests of workflow scripts, and what scripts explain. See docs/script-tests.md.
insert into object_types (name, title, description, builtin) values
    ('workflow-test', 'Workflow test',
     'Starlark tests of workflow scripts: made-up runs, and what the scripts should do with them.', true);
insert into object_type_openers (type_name, position, title, mode, handler) values
    ('workflow-test', 0, 'Edit', 'write', 'test-editor'),
    ('workflow-test', 1, 'Run', 'read', 'test-run'),
    ('workflow-test', 2, 'View', 'read', 'test-view');

-- What the script of a step said with explain(), in order.
alter table workflow_steps add column explained text[] not null default '{}';
create trigger workflow_steps_explained_frozen
    before update of explained
    on workflow_steps for each row execute function workflow_steps_frozen();
