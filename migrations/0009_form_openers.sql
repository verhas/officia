-- A filled form opens in its form: edited with write, viewed with read. The
-- JSON editor and viewer stay as further buttons, and take over for data
-- that fills in no form definition.

update object_type_openers set position = position + 2 where type_name = 'form-data';
insert into object_type_openers (type_name, position, title, mode, handler) values
    ('form-data', 0, 'Fill in', 'write', 'form-fill'),
    ('form-data', 1, 'View', 'read', 'form-view');
update object_type_openers set title = 'Edit as JSON'
    where type_name = 'form-data' and handler = 'data-editor';
