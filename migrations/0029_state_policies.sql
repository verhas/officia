-- A state of a workflow may name a policy; a step into it puts the run and
-- its main form under that policy. The step records the policy it gave.
alter table workflow_steps
    add column policy_id uuid references objects (id) on delete set null;
