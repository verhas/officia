-- Opening actions: how an object of a type is opened.
--
-- A type lists its opening actions in order. Each has a title, a mode (read
-- or write: the right the user needs on the object) and a handler, the name
-- of the client code that opens it, such as form-designer or text-editor.
-- The first action the user may perform is the default, used on double click;
-- the others are offered as buttons. A type with none is shown as data.

create table object_type_openers (
    type_name text not null references object_types (name) on delete cascade,
    position  int not null check (position >= 0),
    title     text not null check (btrim(title) <> '' and length(title) <= 255),
    mode      text not null check (mode in ('read', 'write')),
    handler   text not null check (handler ~ '^[a-z][a-z0-9-]*$' and length(handler) <= 63),
    primary key (type_name, position)
);

insert into object_type_openers (type_name, position, title, mode, handler) values
    ('form-definition', 0, 'Design', 'write', 'form-designer'),
    ('form-definition', 1, 'Preview', 'read', 'form-preview'),
    ('form-definition', 2, 'View data', 'read', 'data-view'),
    ('form-data', 0, 'Edit data', 'write', 'data-editor'),
    ('form-data', 1, 'View data', 'read', 'data-view'),
    ('note', 0, 'Edit', 'write', 'text-editor'),
    ('note', 1, 'View', 'read', 'text-view'),
    ('workflow-definition', 0, 'Edit script', 'write', 'text-editor'),
    ('workflow-definition', 1, 'View script', 'read', 'text-view'),
    ('workflow-instance', 0, 'View data', 'read', 'data-view'),
    ('file', 0, 'Open', 'read', 'file-open'),
    ('file', 1, 'Download', 'read', 'download'),
    ('acl', 0, 'Edit policy', 'write', 'acl-editor'),
    ('acl', 1, 'View policy', 'read', 'acl-editor'),
    ('group', 0, 'Edit members', 'write', 'group-editor'),
    ('group', 1, 'View members', 'read', 'group-editor'),
    ('role', 0, 'Edit members', 'write', 'group-editor'),
    ('role', 1, 'View members', 'read', 'group-editor');
