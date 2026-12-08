-- Core tables: users, folders and objects.
-- gen_random_uuid() is built into PostgreSQL 13 and later.

create table users (
    id            uuid primary key default gen_random_uuid(),
    username      text not null unique,
    password_hash text not null,                 -- argon2id, PHC string format
    totp_secret   text,                          -- base32; null until 2FA is set up
    created_at    timestamptz not null default now()
);

create table folders (
    id         uuid primary key default gen_random_uuid(),
    parent_id  uuid references folders (id) on delete restrict,  -- null: top level
    name       text not null check (name <> '' and position('/' in name) = 0),
    created_at timestamptz not null default now()
);

-- Two folders with the same parent cannot share a name.
-- The top level (parent_id null) gets its own index, because nulls never collide.
create unique index folders_name_in_parent on folders (parent_id, name) where parent_id is not null;
create unique index folders_name_at_top on folders (name) where parent_id is null;

create type object_kind as enum ('file', 'blob', 'text', 'form');

create table objects (
    id           uuid primary key default gen_random_uuid(),
    kind         object_kind not null,
    name         text not null,
    folder_id    uuid references folders (id) on delete restrict,
    owner_id     uuid not null references users (id) on delete restrict,
    content_type text,          -- MIME type, for files and binary objects
    bytes        bytea,         -- file and blob content
    text_content text,          -- text content
    form_schema  uuid references objects (id) on delete restrict,  -- the form this data fills in
    form_data    jsonb,         -- form content
    created_at   timestamptz not null default now(),
    updated_at   timestamptz not null default now(),
    -- Each kind carries exactly its own kind of content.
    check (
        (kind in ('file', 'blob') and bytes is not null and text_content is null and form_data is null) or
        (kind = 'text' and text_content is not null and bytes is null and form_data is null) or
        (kind = 'form' and form_data is not null and bytes is null and text_content is null)
    )
);

create index objects_folder on objects (folder_id);
create index objects_owner on objects (owner_id);
create index objects_form_data on objects using gin (form_data jsonb_path_ops);
