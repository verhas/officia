# Login

Built on 2026-12-21. Every page and every call of the data API needs a
logged-in user. What is left for later is at the end.

## Logging in

1. **The password.** `POST /api/login {username, password}` checks it against
   the argon2id hash in `users.password_hash`. A wrong user name and a wrong
   password give the same answer and take the same time.
2. **The code**, for a user who has set up two-factor authentication: the
   six digits an authenticator app shows, `POST /api/login/code {code}`.
   Until then the session lets nothing but the code through, for 5 minutes
   (setting `login.code_minutes`).

The login page is `/login/`. A page whose request is refused with 401 goes
there (`web/common/auth.js`) and comes back afterwards (`?next=`, a path on
this server only).

## Sessions

- A cookie `officia_session` holds a random 256-bit token. The database keeps
  only its SHA-256 (`sessions.token_hash`), so a copy of the database does not
  log anyone in.
- The cookie is `HttpOnly` (scripts cannot read it), `SameSite=Strict` (other
  sites cannot send requests with it) and `Secure` except in development
  mode, which runs on plain HTTP. It lasts until the browser closes.
- A session ends after **8 hours** without a request, **7 days** after the
  login in any case, and when the user logs out. Administrators change both
  on the settings page (`login.idle_minutes`, `login.longest_hours`;
  [settings.md](settings.md)); a new password needs
  `login.password_min_length` characters, 8 at least.
- A new password ends every other session of the user; one an administrator
  sets ends all of them.

## Two-factor authentication

TOTP, [RFC 6238](https://www.rfc-editor.org/rfc/rfc6238): HMAC-SHA-1, six
digits, 30-second steps; any authenticator app works.

- **Setting it up**, on the account page `/account/`: the password, then a QR
  code with the `otpauth://` URL (and the key as text, for typing in), then a
  code from the app, which turns it on. The new secret waits in
  `users.totp_pending` until that code arrives, so a setup left half-way
  changes nothing. Setting up a new phone works the same way and replaces the
  old one at the last step.
- **Codes** from the step before and after are accepted too, for clocks a
  little off. A code works once: `users.totp_last_step` holds the step last
  used, and codes from it or before are refused.
- **Turning it off** takes the password and a current code. For a lost phone,
  an administrator turns it off in **Users**; the user then logs in with the
  password and sets it up again.

For now knowing the password is enough to set up 2FA; see below.

- **Required 2FA.** The setting `login.require_2fa` (`none`, `admins`,
  `everyone`) makes 2FA a must. Someone who must and has not set it up yet
  may log in, but reaches only their account (`/api/me`, `/api/me/totp…`,
  `/api/me/password`, `/api/settings/ui`); everything else answers 403 with
  the header `x-officia-need-2fa: 1`, and the pages go to
  `/account/?need2fa=1`, which says why.

## Wrong tries

After `login.max_failures` wrong passwords or codes in a row (10; 0 turns it
off), logging in with that user name is locked for `login.lockout_minutes`
(15), the right password included. The count is kept per user name as typed,
case ignored, in `login_failures`, for unknown names too, so the answers do
not tell which names exist. A success clears it; so does waiting longer than
the lock time between tries. A lock is logged as `login locked`. A wrong code
that locks also ends the half-done login, so it starts again with the
password.

## Who acts

The session says who is logged in. An administrator may act as another user
(**Acting as**, the `X-Officia-User` header) where the setting `login.act_as`
allows: `off`, `development` (the default: in development mode only), or
`always`. Otherwise it is refused, until standing in for others exists
([plans](plans.md#standing-in-for-another-user)). God mode works as before.

## The first administrator

- **Development mode** creates `admin` with the password `admin` and the demo
  users, each with their own name as password.
- **Otherwise**, a server whose database has no user creates `admin` with a
  random password and prints it once in its log. Log in, change it, and set up
  2FA.

The data API is no longer limited to development mode.

## The activity log

Logging in and out are logged: *log in*, *failed login*, *password accepted*
(the code is still to come), *wrong code*, *log out*. So are changing one's
password and setting up or removing 2FA.

## API

| Route | What it does |
|---|---|
| `POST /api/login` `{username, password}` | Checks the password and sets the cookie; `{need_code}` says whether the code is next |
| `POST /api/login/code` `{code}` | The second step |
| `POST /api/logout` | Ends the session |
| `GET /api/session` | `{username, need_code}`: who is logged in, `null` if nobody; works without a session |
| `PUT /api/me/password` `{old, new}` | Change one's own password |
| `POST /api/me/totp` `{password}` | Start setting up 2FA: `{secret, url, svg}`, the QR code as SVG |
| `POST /api/me/totp/confirm` `{code}` | Finish it with a code from the app |
| `DELETE /api/me/totp` `{password, code}` | Turn it off |
| `DELETE /api/users/{id}/totp` | Administrators: turn off a user's 2FA |

## Later: hardening

- Setting up 2FA asks only for the password. Once it is on, replacing it
  could also ask for a code from the old phone; requiring it could also name
  groups.
- Wrong tries lock one user name; tries spread over many names from one
  address are not limited yet.
- Recovery codes, for a lost phone without an administrator at hand.
- Encrypting the TOTP secrets at rest.
- Listing one's sessions and ending them from the account page.
- Telling a user by mail when 2FA is turned off or the password changes.
