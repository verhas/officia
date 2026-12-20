# Planned, not built

Ideas agreed to be done later, written down on 2026-12-20 so they are not
forgotten. Nothing here exists yet unless it says so.

## Login with a second factor

- **Login** with user name and password. Passwords are already stored as
  argon2id hashes (`users.password_hash`). Login replaces the
  `X-Officia-User` header, and the data API then works outside development
  mode too.
- **The second factor**: a time-synchronized six-digit code from an
  authenticator app or a hardware token. The open standard for this is TOTP,
  [RFC 6238](https://www.rfc-editor.org/rfc/rfc6238), built on HOTP,
  [RFC 4226](https://www.rfc-editor.org/rfc/rfc4226): a shared secret, 30-second
  steps, HMAC-SHA-1 by default. `users.totp_secret` exists already, and
  development mode prints the admin's secret and `otpauth://` URL.
  RSA SecurID tokens use RSA's own algorithm, not TOTP; supporting those would
  mean asking RSA's server (RADIUS or its API). The plan is TOTP.
- To decide:
  - sessions: a cookie, how long it lives;
  - accepting the step before and after, for clocks that drift;
  - refusing a code used once already (keep the last step used);
  - recovery codes, for a lost phone;
  - encrypting the secrets at rest (a TODO in `src/dev.rs`);
  - limiting attempts;
  - setting up the factor: a screen with a QR code;
  - the first administrator of a real installation.

## Settings

Two sets of key-value pairs, each arranged as a tree, such as `ui/theme` or
`mail/smtp/host`:

- **Global settings**, which administrators change in the browser.
- **Settings of each user**, mainly how the browser looks for them: theme,
  columns, sort orders. Today the pages keep such things in the browser's
  local storage, so they do not follow the user to another browser.

A sketch: `settings (path, value jsonb, description)` and
`user_settings (user_id, path, value jsonb)`, `path` like `ui/trees/columns`.

To decide:

- whether a user's value overrides a global one of the same path (likely:
  the user's value, else the global one, else the built-in default), and
  which ones a user may override;
- how values are checked: a JSON schema for each key?
- changes to global settings go into the activity log.

## Standing in for another user

- **Today**: an administrator can act in any user's name in development mode
  (the user switch at the top right), and the activity log shows
  `admin/paul`.
- **Planned**: a right **Can impersonate**, given in a policy entry like other
  rights. Like *change policy*, which may carry a list of the policies it may
  switch to, it carries a list: the users it may stand in for. Each user in
  the list has a flag that says when:
  - **always**, or
  - **when on vacation**: only while that user is marked as on vacation.
- Each user gets a flag **on vacation**, which they or an administrator set
  (perhaps with dates).
- While X stands in for Y, **Y's rights apply**, not X's: X sees and does what
  Y could. The activity log and the histories always show it as
  **X stand-in for Y**.
- What it is for: someone goes on vacation, and a colleague takes over their
  inbox and approvals.
- To decide:
  - where the entry lives: in a policy on each user, once users are objects
    in trees, or in one system policy;
  - whether anyone may stand in for an administrator;
  - whether god mode is off while standing in;
  - whether Y is told, and sees what was done in their name.
