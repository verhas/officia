-- Groups and roles become objects, so they can be placed in trees and
-- controlled by access policies. 0006 uses the new kind.
alter type object_kind add value 'principal';
