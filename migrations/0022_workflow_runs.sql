-- Workflow runs, their steps and what is attached to them.
-- See docs/workflow.md.
--
-- A run is an object of type workflow-instance; its `form_schema` is the
-- workflow it follows, as that of a filled form is its form definition.
create table workflow_runs (
    run_id      uuid primary key references objects (id) on delete cascade,
    workflow_id uuid not null references objects (id) on delete restrict,
    -- The run follows the newest published version of this major version.
    major       int not null,
    state       text not null,
    step        int not null default 0 check (step >= 0),
    main_form   uuid not null references objects (id) on delete restrict
);
create index workflow_runs_workflow on workflow_runs (workflow_id);
create index workflow_runs_form on workflow_runs (main_form);

-- One row per step, never changed. Step 0 is the start.
create table workflow_steps (
    run_id     uuid not null references workflow_runs (run_id) on delete cascade,
    step       int not null,
    at         timestamptz not null default now(),
    user_id    uuid references users (id) on delete set null,
    -- The name at the time; `login/user` when acting in someone's name.
    by_name    text not null,
    version    text not null,
    from_state text,
    action     text,
    result     text,
    to_state   text not null,
    -- What was filled in for the step, and the form as it was then.
    input      jsonb,
    input_form jsonb,
    automatic  boolean not null default false,
    -- Whom the step offered the run to.
    handed_to  text,
    primary key (run_id, step),
    check ((step = 0) = (action is null))
);

create function workflow_steps_frozen() returns trigger language plpgsql as $$
begin
    raise exception 'a step of a workflow run does not change' using errcode = 'OF009';
end $$;
create trigger workflow_steps_frozen
    before update of run_id, step, at, by_name, version, from_state, action, result,
        to_state, input, input_form, automatic, handed_to
    on workflow_steps for each row execute function workflow_steps_frozen();

create table workflow_attachments (
    run_id    uuid not null references workflow_runs (run_id) on delete cascade,
    object_id uuid not null references objects (id) on delete cascade,
    -- The step the run was at.
    step      int not null,
    at        timestamptz not null default now(),
    by_name   text not null,
    primary key (run_id, object_id)
);

update object_type_openers set position = position + 100 where type_name = 'workflow-instance';
insert into object_type_openers (type_name, position, title, mode, handler) values
    ('workflow-instance', 0, 'Open', 'read', 'workflow-run');
update object_type_openers set position = position - 99 where type_name = 'workflow-instance' and position >= 100;
