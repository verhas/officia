-- Where an entry's change-policy right may switch things to.
--
-- An entry that grants change-policy may name the policies its holders may
-- put things under, instead of any policy: `policy_targets` lists policies
-- (objects of kind acl) and folders (nodes), a folder meaning every policy
-- in it or below it. Null means any policy, as before; an empty list is not
-- allowed, nor a list on an entry without change-policy.
alter table aces add column policy_targets uuid[];
alter table aces add constraint aces_policy_targets check (
    policy_targets is null
    or (cardinality(policy_targets) > 0 and 'change-policy' = any(rights))
);

-- The history keeps the list too. Its trigger copied `old.*` by position;
-- the new column comes after replaced_at and history_id there, so the
-- trigger now names its columns.
alter table aces_history add column policy_targets uuid[];
create or replace function aces_keep_history() returns trigger language plpgsql as $$
begin
    insert into aces_history (acl_id, position, principal_id, rights, policy_targets, replaced_at)
    values (old.acl_id, old.position, old.principal_id, old.rights, old.policy_targets, now());
    return null;
end $$;
