-- A linked directory: Officia writes the definitions of one folder to a
-- directory, normally a git work copy. See docs/import-export.md.

-- Which directory and folder the files below belong to. When the settings
-- name another, what is known of the files is forgotten.
create table link_state (
    single    boolean primary key default true check (single),
    dir       text not null,
    folder_id uuid not null
);

-- Each file as Officia last read or wrote it, as a SHA-256 of its bytes. A
-- file that is different on disk was changed by someone else, and is not
-- overwritten.
create table link_files (
    path text primary key,
    hash text not null,
    at   timestamptz not null default now()
);
