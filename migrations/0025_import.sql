-- Import and export of definitions. See docs/import-export.md.

-- Importing replaces scripts and workflows with what files say, so it is a
-- right of its own on the folder imported into. Administrators get it where
-- they may change the policy.
insert into actions (name, title, description, builtin) values
    ('import', 'Import', 'A folder: import definitions from files into it.', true)
    on conflict (name) do nothing;
update aces set rights = rights || array['import']
    where principal_id = '00000000-0000-0000-0000-000000000002'
      and 'change-policy' = any (rights) and not 'import' = any (rights);

-- The content of each object as it was when it was last exported or
-- imported, as an md5 of the stored text or JSON. An import says which
-- objects were changed in Officia since.
create table definition_sync (
    object_id uuid primary key references objects (id) on delete cascade,
    hash      text not null,
    at        timestamptz not null default now()
);
