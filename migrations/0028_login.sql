-- Login: sessions, and setting up the second factor.

-- A secret stored before codes were checked was never confirmed by an
-- authenticator, so nobody could have used it: start over.
update users set totp_secret = null;

alter table users
    -- A secret shown as a QR code, until the user confirms it with a code.
    add column totp_pending   text,
    -- The last 30-second step a code was accepted for: a code works once.
    add column totp_last_step bigint;

create table sessions (
    -- SHA-256 of the cookie value, in hex; the value itself is not kept.
    token_hash  text primary key,
    user_id     uuid not null references users (id) on delete cascade,
    created_at  timestamptz not null default now(),
    seen_at     timestamptz not null default now(),
    -- The password was right, and the code too when the user has 2FA.
    -- Until then the session only lets the code be entered.
    verified    boolean not null
);
create index sessions_user on sessions (user_id);
