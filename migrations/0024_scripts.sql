-- Workflow scripts, the right to publish, and frozen scripts and action forms.
-- See docs/workflow.md. Scripts are stored and checked; they do not run yet.
insert into object_types (name, title, description, builtin) values
    ('workflow-script', 'Workflow script',
     'Starlark code that decides when an action is offered and what its result is.', true);
insert into object_type_openers (type_name, position, title, mode, handler) values
    ('workflow-script', 0, 'Edit', 'write', 'script-editor'),
    ('workflow-script', 1, 'View', 'read', 'script-view');

-- Publishing puts code in effect that runs with other people's rights, so
-- write is no longer enough. Administrators get the right wherever they may
-- write; others are given it in the policies.
insert into actions (name, title, description) values
    ('publish', 'Publish', 'Put a new version of a workflow in effect, with its scripts.')
    on conflict (name) do nothing;
insert into object_type_actions (type_name, action_name) values
    ('workflow-definition', 'publish') on conflict do nothing;
update aces set rights = rights || array['publish']
    where principal_id = '00000000-0000-0000-0000-000000000002'
      and 'write' = any (rights) and not 'publish' = any (rights);

create function actions_keep_publish() returns trigger language plpgsql as $$
begin
    if old.name = 'publish' then
        raise exception 'the action publish is needed for workflows, so it stays' using errcode = 'OF006';
    end if;
    return old;
end $$;
create trigger actions_keep_publish before delete on actions
    for each row execute function actions_keep_publish();

-- A published version holds copies of its scripts and action forms. Versions
-- published before this used the forms as they were at each step; from now on
-- they keep them as they are today.
alter table workflow_versions disable trigger workflow_versions_frozen;
update workflow_versions v set definition = definition || jsonb_build_object(
    'scripts', '{}'::jsonb,
    'forms', coalesce((
        select jsonb_object_agg(o.id::text, o.form_data) from objects o
        where o.type = 'workflow-action-form' and o.id::text in (
            select a ->> 'form' from jsonb_array_elements(v.definition -> 'actions') a)
    ), '{}'::jsonb));
alter table workflow_versions enable trigger workflow_versions_frozen;
