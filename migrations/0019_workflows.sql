-- Workflow definitions: structured drafts and published versions.
-- See docs/workflow.md.

-- A workflow was a text (a script) until now; it becomes JSON, like a form
-- definition. The old text is kept as the description.
update objects set
    kind = 'form',
    content_type = 'application/json',
    form_data = jsonb_build_object(
        'title', name, 'description', text_content, 'form', null, 'start', null,
        'states', '[]'::jsonb, 'actions', '[]'::jsonb, 'transitions', '[]'::jsonb),
    text_content = null,
    updated_at = now()
where type = 'workflow-definition' and kind = 'text';

update object_types set description = 'States, and the actions that lead from one to another.'
    where name = 'workflow-definition';
delete from object_type_openers where type_name = 'workflow-definition';

-- The form an action of a workflow asks for. A type of its own, so that it is
-- never offered as a form to fill in.
insert into object_types (name, title, description, builtin) values
    ('workflow-action-form', 'Workflow action form', 'The form a step of a workflow asks for.', true);

insert into object_type_openers (type_name, position, title, mode, handler) values
    ('workflow-definition', 0, 'Design', 'write', 'workflow-designer'),
    ('workflow-definition', 1, 'View', 'read', 'workflow-view'),
    ('workflow-definition', 2, 'View data', 'read', 'data-view'),
    ('workflow-action-form', 0, 'Design', 'write', 'form-designer'),
    ('workflow-action-form', 1, 'Preview', 'read', 'form-preview'),
    ('workflow-action-form', 2, 'View data', 'read', 'data-view');

-- Published versions, M.m.p. Frozen: only who published may be cleared, when
-- that user is deleted.
create table workflow_versions (
    workflow_id       uuid not null references objects (id) on delete cascade,
    major             int not null check (major >= 0),
    minor             int not null check (minor >= 0),
    patch             int not null check (patch >= 0),
    definition        jsonb not null,
    published_at      timestamptz not null default now(),
    published_by      uuid references users (id) on delete set null,
    -- The name at the time; `login/user` when acting in someone's name.
    published_by_name text not null,
    primary key (workflow_id, major, minor, patch)
);

create function workflow_versions_frozen() returns trigger language plpgsql as $$
begin
    raise exception 'a published version of a workflow does not change' using errcode = 'OF009';
end $$;
create trigger workflow_versions_frozen
    before update of workflow_id, major, minor, patch, definition, published_at, published_by_name
    on workflow_versions for each row execute function workflow_versions_frozen();
