-- Access policies get their own storage kind. A new enum value cannot be used
-- in the transaction that adds it, so this migration only adds it; 0004 uses it.
alter type object_kind add value 'acl';
