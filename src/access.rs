//! Access control: principals, access policies (ACL) and rights checks.
//!
//! Every object, node and leaf has a controlling ACL (`acl_id`). An ACL is an
//! object of kind `acl` with an ordered list of nameless entries (ACE); each
//! entry grants one principal (a user, group or role) some of the actions in
//! the `actions` table: the built-in `read`, `write`, `delete` and
//! `change-policy`, and any custom action users define for scripts to check. Rights only allow, so what a user may do is
//! the union over all entries naming the user, a group or role the user is in
//! (directly or through other groups), or Everyone.
//!
//! Checks run in SQL where rows are listed, with the [`can!`] and [`rights!`]
//! fragments, so a user never receives a row they may not read.

use axum::{extract::FromRequestParts, http::request::Parts};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::{
    AppState,
    error::{AppError, AppResult},
};

pub const EVERYONE: Uuid = Uuid::from_u128(1);
pub const ADMINISTRATORS: Uuid = Uuid::from_u128(2);
/// The role of an object's owner.
pub const OWNER_ROLE: Uuid = Uuid::from_u128(3);
/// "Administrators only": the system ACL, which controls itself and the built-ins.
pub const SYSTEM_ACL: Uuid = Uuid::from_u128(0xa1);

pub const READ: &str = "read";
pub const WRITE: &str = "write";
pub const DELETE: &str = "delete";
/// Put a thing under another access policy.
pub const CHANGE_POLICY: &str = "change-policy";

/// SQL that is true when the principals in parameter `$p` hold `right` on the
/// ACL in column `acl`. A null parameter is the system, which may do anything.
#[macro_export]
macro_rules! can {
    ($acl:literal, $right:literal, $p:literal) => {
        concat!(
            "(",
            $p,
            "::uuid[] is null or exists (select 1 from aces ace_ where ace_.acl_id = ",
            $acl,
            " and ace_.principal_id = any(",
            $p,
            ") and '",
            $right,
            "' = any(ace_.rights)))"
        )
    };
}

/// SQL for the sorted rights the principals in `$p` hold on the ACL in `acl`.
#[macro_export]
macro_rules! rights {
    ($acl:literal, $p:literal) => {
        concat!(
            "(case when ",
            $p,
            "::uuid[] is null then (select array_agg(name order by name) from actions) \
             else coalesce((select array_agg(distinct g_.right_ order by g_.right_) from aces ace_ \
             cross join unnest(ace_.rights) as g_(right_) where ace_.acl_id = ",
            $acl,
            " and ace_.principal_id = any(",
            $p,
            ")), '{}') end)"
        )
    };
}

/// SQL that is true when one of the principals in `$p` has the role `r_`
/// (a row of principals) on the object `$o`: Owner is the object's owner, and
/// any other role is a field of the object's form data, keyed by the role's
/// key, holding the user's id or a list of ids.
#[macro_export]
macro_rules! role_hit {
    ($p:literal, $o:literal) => {
        concat!(
            "((r_.role_key = 'owner' and ",
            $o,
            ".owner_id = any(",
            $p,
            ")) or (r_.role_key <> 'owner' and ",
            $o,
            ".type <> 'form-definition' and jsonb_typeof(",
            $o,
            ".form_data) = 'object' and exists (select 1 from unnest(",
            $p,
            "::uuid[]) u_ where ",
            $o,
            ".form_data -> r_.role_key @> to_jsonb(u_::text))))"
        )
    };
}

/// Like [`can!`], for the object `$o`: entries for roles count when the
/// actor has the role on that object.
#[macro_export]
macro_rules! can_obj {
    ($acl:literal, $right:literal, $p:literal, $o:literal) => {
        concat!(
            "(",
            can!($acl, $right, $p),
            " or exists (select 1 from aces ace_ join principals r_ on r_.id = ace_.principal_id \
             and r_.kind = 'role' where ace_.acl_id = ",
            $acl,
            " and '",
            $right,
            "' = any(ace_.rights) and ",
            role_hit!($p, $o),
            "))"
        )
    };
}

/// Like [`rights!`], for the object `$o`, counting the actor's roles on it.
#[macro_export]
macro_rules! rights_obj {
    ($acl:literal, $p:literal, $o:literal) => {
        concat!(
            "(case when ",
            $p,
            "::uuid[] is null then (select array_agg(name order by name) from actions) \
             else coalesce((select array_agg(distinct g_.right_ order by g_.right_) from aces ace_ \
             left join principals r_ on r_.id = ace_.principal_id and r_.kind = 'role' \
             cross join unnest(ace_.rights) as g_(right_) where ace_.acl_id = ",
            $acl,
            " and (ace_.principal_id = any(",
            $p,
            ") or (r_.id is not null and ",
            role_hit!($p, $o),
            "))), '{}') end)"
        )
    };
}

/// Who is acting: a user with the principals they act as, or the system.
#[derive(Clone, Debug)]
pub struct Actor {
    pub user_id: Option<Uuid>,
    principals: Option<Vec<Uuid>>,
    /// An administrator in god mode: every check passes, as for the system,
    /// so a policy change that locked them out can be undone.
    pub god: bool,
    /// The logged-in user, when they act in someone else's name.
    pub on_behalf_of: Option<String>,
}

impl Actor {
    /// The server itself, for seeding and maintenance. It passes every check.
    pub fn system() -> Self {
        Actor {
            user_id: None,
            principals: None,
            god: false,
            on_behalf_of: None,
        }
    }

    /// A user, with every group and role they belong to, and Everyone.
    pub async fn user(db: &PgPool, user_id: Uuid) -> AppResult<Self> {
        let principals: Vec<Uuid> = sqlx::query_scalar(
            "with recursive p as ( \
                 select $1::uuid as id \
                 union \
                 select m.group_id from memberships m join p on m.member_id = p.id \
             ) select id from p union select $2",
        )
        .bind(user_id)
        .bind(EVERYONE)
        .fetch_all(db)
        .await?;
        Ok(Actor {
            user_id: Some(user_id),
            principals: Some(principals),
            god: false,
            on_behalf_of: None,
        })
    }

    /// The system, or a member of Administrators.
    pub fn is_admin(&self) -> bool {
        self.principals
            .as_ref()
            .is_none_or(|p| p.contains(&ADMINISTRATORS))
    }

    /// The actor as the owner of an object that is not made yet: entries for
    /// Owner count for them, as they will once it exists.
    pub fn as_owner(&self) -> Actor {
        let mut a = self.clone();
        if let Some(p) = &mut a.principals
            && !p.contains(&OWNER_ROLE)
        {
            p.push(OWNER_ROLE);
        }
        a
    }

    /// The value for the principals parameter of [`can!`] and [`rights!`].
    pub fn p(&self) -> Option<Vec<Uuid>> {
        self.principals.clone()
    }

    /// The rights this actor holds on an ACL.
    pub async fn rights_on(&self, db: &PgPool, acl_id: Uuid) -> AppResult<Vec<String>> {
        Ok(sqlx::query_scalar(concat!("select ", rights!("$1", "$2")))
            .bind(acl_id)
            .bind(self.p())
            .fetch_one(db)
            .await?)
    }
}

/// The logged-in user, from the session, and the user acted as: the same,
/// or, in development, another user an administrator names in the
/// `X-Officia-User` header. `None` without a session.
pub fn request_users(
    headers: &axum::http::HeaderMap,
    ext: &axum::http::Extensions,
) -> Option<(String, String)> {
    let login = ext.get::<crate::auth::Login>()?.name.clone();
    let user = headers
        .get("x-officia-user")
        .and_then(|v| v.to_str().ok())
        .filter(|v| !v.is_empty())
        .map_or_else(|| login.clone(), str::to_string);
    Some((login, user))
}

/// Whether the request asks for god mode (`X-Officia-God: 1`).
pub fn god_requested(headers: &axum::http::HeaderMap) -> bool {
    headers.get("x-officia-god").and_then(|v| v.to_str().ok()) == Some("1")
}

/// Whether administrators may act as others here: the setting
/// `login.act_as`, where "development" means in development mode.
pub async fn act_as_allowed(db: &PgPool, dev: bool) -> AppResult<bool> {
    let v = crate::settings::system(db, &[crate::settings::ACT_AS]).await?;
    Ok(match v[0].as_str() {
        Some("always") => true,
        Some("development") => dev,
        _ => false,
    })
}

/// Whether the logged-in user (not the one acted as) is an administrator.
pub async fn login_is_admin(db: &PgPool, login: &str) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "select exists (select 1 from memberships m join users u on u.id = m.member_id \
         where m.group_id = $1 and u.username = $2)",
    )
    .bind(ADMINISTRATORS)
    .bind(login)
    .fetch_one(db)
    .await?)
}

impl Actor {
    /// Who did it, for `*_filled_by`: the user's name, or `login/user` when
    /// an administrator acts in the user's name.
    pub async fn signature(&self, db: &PgPool) -> AppResult<String> {
        let name: String = match self.user_id {
            Some(id) => {
                sqlx::query_scalar("select username from users where id = $1")
                    .bind(id)
                    .fetch_one(db)
                    .await?
            }
            None => "system".into(),
        };
        Ok(match &self.on_behalf_of {
            Some(login) => format!("{login}/{name}"),
            None => name,
        })
    }
}

impl FromRequestParts<AppState> for Actor {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, s: &AppState) -> AppResult<Self> {
        let (login, name) = request_users(&parts.headers, &parts.extensions)
            .ok_or_else(|| AppError::Unauthorized("please log in".into()))?;
        let find = |n: String| async move {
            let id: Option<Uuid> = sqlx::query_scalar("select id from users where username = $1")
                .bind(&n)
                .fetch_optional(&s.db)
                .await?;
            id.ok_or_else(|| AppError::Unauthorized(format!("there is no user `{n}`")))
        };
        let id = find(name.clone()).await?;
        // God mode: the logged-in user must be in Administrators. Membership,
        // not a policy, decides, so no policy change can take it away.
        // Both the logged-in user and the one acted as must be administrators:
        // acting for someone else is no way past their policies.
        if god_requested(&parts.headers) {
            let login_id = find(login.clone()).await?;
            let is_admin: bool = sqlx::query_scalar(
                "select count(distinct member_id) = cardinality(array(select distinct unnest($2::uuid[]))) \
                 from memberships where group_id = $1 and member_id = any($2)",
            )
            .bind(ADMINISTRATORS)
            .bind(vec![login_id, id])
            .fetch_one(&s.db)
            .await?;
            if !is_admin {
                return Err(AppError::Forbidden(format!(
                    "god mode is for administrators acting as themselves or another administrator, not as {name}"
                )));
            }
            return Ok(Actor {
                user_id: Some(id),
                principals: None,
                god: true,
                on_behalf_of: (login != name).then(|| login.clone()),
            });
        }
        if login != name {
            // Acting in someone else's name is for administrators, where the
            // setting login.act_as allows it.
            if !act_as_allowed(&s.db, s.dev).await? {
                return Err(AppError::Forbidden(format!(
                    "{login} may not act as {name}: acting as another user is not allowed here"
                )));
            }
            let login_actor = Actor::user(&s.db, find(login.clone()).await?).await?;
            if !login_actor.is_admin() {
                return Err(AppError::Forbidden(format!(
                    "{login} may not act as {name}: only administrators act as others"
                )));
            }
        }
        let mut a = Actor::user(&s.db, id).await?;
        a.on_behalf_of = (login != name).then_some(login);
        Ok(a)
    }
}

pub fn has(rights: &[String], right: &str) -> bool {
    rights.iter().any(|r| r == right)
}

/// Fails with 403 unless `right` is in `rights`.
pub fn need(rights: &[String], right: &str, what: &str) -> AppResult<()> {
    if has(rights, right) {
        Ok(())
    } else {
        Err(AppError::Forbidden(format!("you may not {what}")))
    }
}

#[derive(Debug, Serialize, FromRow)]
pub struct Principal {
    pub id: Uuid,
    pub kind: String,
    pub name: String,
    /// For roles: the form field key that names who has the role.
    #[sqlx(default)]
    pub role_key: Option<String>,
    /// The group's or role's object; null for users.
    pub object_id: Option<Uuid>,
}

#[derive(Debug, Serialize, Deserialize, FromRow, Clone)]
pub struct Ace {
    pub principal_id: Uuid,
    #[sqlx(default)]
    #[serde(default, skip_deserializing)]
    pub principal_kind: Option<String>,
    #[sqlx(default)]
    #[serde(default, skip_deserializing)]
    pub principal_name: Option<String>,
    pub rights: Vec<String>,
    /// With change-policy: the policies, and folders of policies, its
    /// holders may switch things to. None: any policy.
    #[sqlx(default)]
    #[serde(default)]
    pub policy_targets: Option<Vec<Uuid>>,
}

/// An access policy with its entries.
#[derive(Debug, Serialize)]
pub struct Acl {
    pub id: Uuid,
    pub name: String,
    /// The ACL controlling this ACL.
    pub acl_id: Uuid,
    pub acl_name: String,
    /// What the acting user may do with this ACL.
    pub rights: Vec<String>,
    pub aces: Vec<Ace>,
    /// The names of the policies and folders the entries' targets name: a
    /// folder by its path.
    pub targets: Vec<PolicyTarget>,
    /// The types of the objects this ACL controls, so an editor can show the
    /// actions that matter for them.
    pub object_types: Vec<String>,
}

/// One ACL in a list to choose from.
#[derive(Debug, Serialize, FromRow)]
pub struct AclRef {
    pub id: Uuid,
    pub name: String,
}

pub async fn principals(db: &PgPool) -> AppResult<Vec<Principal>> {
    Ok(sqlx::query_as(
        "select id, kind::text as kind, name, role_key, object_id from principals \
         order by kind, lower(name), name",
    )
    .fetch_all(db)
    .await?)
}

/// The users in a group or role, through nested groups too; every user for
/// Everyone. This is what a form's person field offers. Who is in which group
/// is no secret here: the principals list is open to every user as well.
pub async fn group_users(db: &PgPool, id: Uuid) -> AppResult<Vec<Principal>> {
    let kind: Option<String> =
        sqlx::query_scalar("select kind::text from principals where id = $1")
            .bind(id)
            .fetch_optional(db)
            .await?;
    match kind.as_deref() {
        None => return Err(AppError::NotFound("no such group or role".into())),
        Some("user") => return Err(AppError::BadRequest("that is a user, not a group".into())),
        _ => {}
    }
    Ok(sqlx::query_as(
        "with recursive m(id) as ( \
             select member_id from memberships where group_id = $1 \
             union select x.member_id from memberships x join m on x.group_id = m.id) \
         select p.id, p.kind::text as kind, p.name, p.object_id from principals p \
         where p.kind = 'user' and ($1 = $2 or p.id in (select id from m)) \
         order by lower(p.name), p.name",
    )
    .bind(id)
    .bind(EVERYONE)
    .fetch_all(db)
    .await?)
}

/// The ACLs the actor may read, to choose a controlling ACL from.
pub async fn list_acls(db: &PgPool, who: &Actor) -> AppResult<Vec<AclRef>> {
    Ok(sqlx::query_as(concat!(
        "select o.id, o.name from objects o where o.kind = 'acl' and ",
        can!("o.acl_id", "read", "$1"),
        " order by lower(o.name), o.name, o.id"
    ))
    .bind(who.p())
    .fetch_all(db)
    .await?)
}

/// The rights of the actor on an ACL object, with 404 when it is not an ACL
/// or the actor may not read it.
async fn acl_rights(db: &PgPool, who: &Actor, id: Uuid) -> AppResult<Vec<String>> {
    let r: Option<Vec<String>> = sqlx::query_scalar(concat!(
        "select ",
        rights!("o.acl_id", "$2"),
        " from objects o where o.id = $1 and o.kind = 'acl'"
    ))
    .bind(id)
    .bind(who.p())
    .fetch_optional(db)
    .await?;
    match r {
        Some(r) if has(&r, READ) => Ok(r),
        _ => Err(AppError::NotFound("no such access policy".into())),
    }
}

pub async fn acl(db: &PgPool, who: &Actor, id: Uuid) -> AppResult<Acl> {
    let rights = acl_rights(db, who, id).await?;
    let (name, acl_id, acl_name): (String, Uuid, String) = sqlx::query_as(
        "select o.name, o.acl_id, c.name from objects o join objects c on c.id = o.acl_id \
         where o.id = $1",
    )
    .bind(id)
    .fetch_one(db)
    .await?;
    let aces = sqlx::query_as(
        "select a.principal_id, p.kind::text as principal_kind, p.name as principal_name, a.rights, \
         a.policy_targets from aces a join principals p on p.id = a.principal_id \
         where a.acl_id = $1 order by a.position",
    )
    .bind(id)
    .fetch_all(db)
    .await?;
    let ids: Vec<Uuid> = aces
        .iter()
        .filter_map(|a: &Ace| a.policy_targets.clone())
        .flatten()
        .collect();
    let targets = target_names(db, &ids).await?;
    let object_types = sqlx::query_scalar(
        "select distinct type from objects where acl_id = $1 and id <> $1 order by type",
    )
    .bind(id)
    .fetch_all(db)
    .await?;
    Ok(Acl {
        id,
        name,
        acl_id,
        acl_name,
        rights,
        aces,
        targets,
        object_types,
    })
}

/// A policy, or a folder of policies, an entry's change-policy may switch to.
#[derive(Debug, Serialize, FromRow)]
pub struct PolicyTarget {
    pub id: Uuid,
    /// A policy's name, or a folder's path ("Access policies / Finance").
    pub name: String,
    pub folder: bool,
}

/// Names for policy targets. Ids that are neither a policy nor a folder are
/// left out.
pub async fn target_names(db: &PgPool, ids: &[Uuid]) -> AppResult<Vec<PolicyTarget>> {
    Ok(sqlx::query_as(
        "with recursive up(start, id, parent_id, name, depth) as ( \
             select n.id, n.id, n.parent_id, n.name, 0 from nodes n where n.id = any($1) \
             union all \
             select up.start, p.id, p.parent_id, p.name, up.depth + 1 \
             from nodes p join up on p.id = up.parent_id \
         ) select id, name, folder from ( \
             select start as id, string_agg(name, ' / ' order by depth desc) as name, true as folder \
             from up group by start \
             union all select id, name, false from objects where kind = 'acl' and id = any($1) \
         ) t order by lower(name), name",
    )
    .bind(ids)
    .fetch_all(db)
    .await?)
}

/// The folders that hold policies the actor may read, by path, to name as
/// targets: a folder stands for every policy in it or below it.
pub async fn policy_folders(db: &PgPool, who: &Actor) -> AppResult<Vec<PolicyTarget>> {
    let ids: Vec<Uuid> = sqlx::query_scalar(concat!(
        "select distinct n.id from leaves l join nodes n on n.id = l.node_id \
         join objects o on o.id = l.object_id where o.kind = 'acl' and ",
        can!("n.acl_id", "read", "$1"),
        " and ",
        can!("o.acl_id", "read", "$1")
    ))
    .bind(who.p())
    .fetch_all(db)
    .await?;
    target_names(db, &ids).await
}

/// Where the actor may switch something under a policy to.
#[derive(Debug, Clone, PartialEq)]
pub enum Switch {
    Any,
    Only(Vec<Uuid>),
}

impl Switch {
    pub fn allows(&self, acl: Uuid) -> bool {
        match self {
            Switch::Any => true,
            Switch::Only(l) => l.contains(&acl),
        }
    }
}

/// The policies the actor may switch something under `acl_id` to, by the
/// entries of that policy that give them change-policy: any policy when one
/// of them names no targets, otherwise the policies they name, with the
/// policies in and below the folders they name. `object`: the thing being
/// changed, when it is an object, so roles on it count.
pub async fn switch_targets(
    db: &PgPool,
    who: &Actor,
    acl_id: Uuid,
    object: Option<Uuid>,
) -> AppResult<Switch> {
    let Some(p) = who.p() else {
        return Ok(Switch::Any);
    };
    let rows: Vec<Option<Vec<Uuid>>> = sqlx::query_scalar(concat!(
        "select ace_.policy_targets from aces ace_ \
         left join principals r_ on r_.id = ace_.principal_id and r_.kind = 'role' \
         left join objects o on o.id = $3 \
         where ace_.acl_id = $1 and 'change-policy' = any(ace_.rights) \
         and (ace_.principal_id = any($2) or (r_.id is not null and o.id is not null and ",
        role_hit!("$2", "o"),
        "))"
    ))
    .bind(acl_id)
    .bind(&p)
    .bind(object)
    .fetch_all(db)
    .await?;
    if rows.iter().any(|r| r.is_none()) {
        return Ok(Switch::Any);
    }
    let named: Vec<Uuid> = rows.into_iter().flatten().flatten().collect();
    Ok(Switch::Only(target_policies(db, &named).await?))
}

/// The policies a list of change-policy targets allows: the policies named,
/// and those in and below the folders named.
pub async fn target_policies(db: &PgPool, named: &[Uuid]) -> AppResult<Vec<Uuid>> {
    Ok(sqlx::query_scalar(
        "select o.id from objects o where o.kind = 'acl' and (o.id = any($1) or exists ( \
             with recursive sub as ( \
                 select id from nodes where id = any($1) \
                 union all select n.id from nodes n join sub on n.parent_id = sub.id \
             ) select 1 from leaves l join sub on sub.id = l.node_id where l.object_id = o.id))",
    )
    .bind(named)
    .fetch_all(db)
    .await?)
}

/// Why the actor may not switch something under `from` to `to`, or None
/// when they may. Change-policy itself is checked by the caller.
pub async fn switch_refusal(
    db: &PgPool,
    who: &Actor,
    from: Uuid,
    object: Option<Uuid>,
    to: Uuid,
) -> AppResult<Option<String>> {
    if from == to || switch_targets(db, who, from, object).await?.allows(to) {
        return Ok(None);
    }
    let name = |id: Uuid| async move {
        sqlx::query_scalar::<_, String>("select name from objects where id = $1")
            .bind(id)
            .fetch_optional(db)
            .await
            .map(|n| n.unwrap_or_else(|| "a deleted policy".into()))
    };
    Ok(Some(format!(
        "under “{}” you may not put it under “{}”",
        name(from).await?,
        name(to).await?
    )))
}

/// Refuses a switch from `from` to `to` that the entries of `from` do not
/// allow the actor.
pub async fn need_switch(
    db: &PgPool,
    who: &Actor,
    from: Uuid,
    object: Option<Uuid>,
    to: Uuid,
) -> AppResult<()> {
    match switch_refusal(db, who, from, object, to).await? {
        Some(m) => Err(AppError::Forbidden(m)),
        None => Ok(()),
    }
}

/// Checks entries and returns them with rights sorted and deduplicated.
pub fn clean_aces(aces: &[Ace]) -> AppResult<Vec<Ace>> {
    aces.iter()
        .map(|a| {
            let mut rights: Vec<String> = Vec::new();
            // Unknown actions are refused by the aces_check trigger.
            for r in &a.rights {
                if !rights.contains(r) {
                    rights.push(r.clone());
                }
            }
            if rights.is_empty() {
                return Err(AppError::BadRequest(
                    "an entry must grant at least one right".into(),
                ));
            }
            rights.sort();
            // Targets limit change-policy; without it they mean nothing.
            let policy_targets = match &a.policy_targets {
                Some(t) if rights.iter().any(|r| r == CHANGE_POLICY) => {
                    let mut t = t.clone();
                    t.sort();
                    t.dedup();
                    if t.is_empty() {
                        return Err(AppError::BadRequest(
                            "an entry that limits where its policy may be changed to must \
                             name at least one policy or folder"
                                .into(),
                        ));
                    }
                    Some(t)
                }
                _ => None,
            };
            Ok(Ace {
                principal_id: a.principal_id,
                principal_kind: None,
                principal_name: None,
                rights,
                policy_targets,
            })
        })
        .collect()
}

/// Replaces the entries of an ACL inside a transaction.
pub async fn write_aces(
    tx: &mut Transaction<'_, Postgres>,
    acl_id: Uuid,
    aces: &[Ace],
) -> AppResult<()> {
    sqlx::query("delete from aces where acl_id = $1")
        .bind(acl_id)
        .execute(&mut **tx)
        .await?;
    for (i, a) in aces.iter().enumerate() {
        sqlx::query(
            "insert into aces (acl_id, position, principal_id, rights, policy_targets) \
             values ($1, $2, $3, $4, $5)",
        )
        .bind(acl_id)
        .bind(i as i32)
        .bind(a.principal_id)
        .bind(&a.rights)
        .bind(&a.policy_targets)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

/// Replaces the entries of an ACL, and its name when one is given. Needs
/// write on it. A change that would take
/// away the actor's own write right on the ACL is refused, so nobody locks
/// themselves out by accident.
pub async fn set_aces(
    db: &PgPool,
    who: &Actor,
    id: Uuid,
    name: Option<&str>,
    aces: &[Ace],
) -> AppResult<Acl> {
    need(
        &acl_rights(db, who, id).await?,
        WRITE,
        "change this access policy",
    )?;
    let aces = clean_aces(aces)?;
    let named: Vec<Uuid> = aces
        .iter()
        .filter_map(|a| a.policy_targets.clone())
        .flatten()
        .collect();
    let known: i64 = sqlx::query_scalar(
        "select count(*) from unnest($1::uuid[]) t(id) where exists \
         (select 1 from objects o where o.id = t.id and o.kind = 'acl') \
         or exists (select 1 from nodes n where n.id = t.id)",
    )
    .bind(&named)
    .fetch_one(db)
    .await?;
    if known as usize != named.len() {
        return Err(AppError::BadRequest(
            "a policy or folder named as a target does not exist".into(),
        ));
    }
    let name = name.map(crate::tree::clean_name).transpose()?;
    let mut tx = db.begin().await?;
    if let Some(name) = name {
        sqlx::query("update objects set name = $2, updated_at = now() where id = $1")
            .bind(id)
            .bind(name)
            .execute(&mut *tx)
            .await?;
    }
    write_aces(&mut tx, id, &aces).await?;
    let still: Vec<String> = sqlx::query_scalar(concat!(
        "select ",
        rights!("o.acl_id", "$2"),
        " from objects o where o.id = $1"
    ))
    .bind(id)
    .bind(who.p())
    .fetch_one(&mut *tx)
    .await?;
    if !has(&still, WRITE) {
        return Err(AppError::Conflict(
            "after this change you could no longer edit this access policy".into(),
        ));
    }
    tx.commit().await?;
    acl(db, who, id).await
}

/// What a controlling ACL is being changed on.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Target {
    Node,
    Leaf,
    Object,
}

/// Whether the actor may put `target` under the ACL `acl_id` by hand, and
/// the ACL it has now. Needs read and change-policy on the target, read on
/// the new ACL, and the new ACL among those the entries giving change-policy
/// allow. A workflow step that switches a policy is held to the same rule
/// (see `runs.rs`), so a step can do nothing its user could not do by hand.
pub async fn may_set_acl(
    db: &PgPool,
    who: &Actor,
    target: Target,
    id: Uuid,
    acl_id: Uuid,
) -> AppResult<Uuid> {
    let read_q = match target {
        Target::Node => concat!(
            "select ",
            rights!("t.acl_id", "$2"),
            ", t.acl_id from nodes t where t.id = $1"
        ),
        Target::Leaf => concat!(
            "select ",
            rights!("t.acl_id", "$2"),
            ", t.acl_id from leaves t where t.id = $1"
        ),
        Target::Object => concat!(
            "select ",
            rights_obj!("t.acl_id", "$2", "t"),
            ", t.acl_id from objects t where t.id = $1"
        ),
    };
    let found: Option<(Vec<String>, Uuid)> = sqlx::query_as(read_q)
        .bind(id)
        .bind(who.p())
        .fetch_optional(db)
        .await?;
    let (rights, from) = match found {
        Some((r, a)) if has(&r, READ) => (r, a),
        _ => return Err(AppError::NotFound("not found".into())),
    };
    need(&rights, CHANGE_POLICY, "change who has access to this")?;
    acl_rights(db, who, acl_id).await?;
    let object = matches!(target, Target::Object).then_some(id);
    need_switch(db, who, from, object, acl_id).await?;
    Ok(from)
}

/// Whether the actor may read the policy `id`.
pub async fn may_read_policy(db: &PgPool, who: &Actor, id: Uuid) -> AppResult<bool> {
    match acl_rights(db, who, id).await {
        Ok(_) => Ok(true),
        Err(AppError::NotFound(_)) => Ok(false),
        Err(e) => Err(e),
    }
}

/// A policy's name in quotes, for a message; one the actor may not read is
/// not named.
pub async fn policy_label(db: &PgPool, who: &Actor, id: Uuid) -> AppResult<String> {
    Ok(match acl_rights(db, who, id).await {
        Ok(_) => {
            let n: String = sqlx::query_scalar("select name from objects where id = $1")
                .bind(id)
                .fetch_one(db)
                .await?;
            format!("“{n}”")
        }
        Err(AppError::NotFound(_)) => "that you may not read".into(),
        Err(e) => return Err(e),
    })
}

/// Like [`may_set_acl`], for an object the actor is about to make and own
/// under the ACL `from`: whether they may then put it under `to`.
pub async fn may_set_new_acl(db: &PgPool, who: &Actor, from: Uuid, to: Uuid) -> AppResult<()> {
    if from == to {
        return Ok(());
    }
    let owner = who.as_owner();
    need(
        &owner.rights_on(db, from).await?,
        CHANGE_POLICY,
        "change who has access to it",
    )?;
    acl_rights(db, who, to).await?;
    need_switch(db, &owner, from, None, to).await
}

/// Puts `target` under the ACL `acl_id`. Needs change-policy on the target and
/// read on the new ACL. With `recursive`, a node's whole subtree (folders and
/// leaves, not the objects) changes too, and every item in it needs
/// change-policy.
pub async fn set_acl(
    db: &PgPool,
    who: &Actor,
    target: Target,
    id: Uuid,
    acl_id: Uuid,
    recursive: bool,
) -> AppResult<()> {
    let update_q = match target {
        Target::Node => "update nodes set acl_id = $2 where id = $1",
        Target::Leaf => "update leaves set acl_id = $2 where id = $1",
        Target::Object => "update objects set acl_id = $2 where id = $1",
    };
    may_set_acl(db, who, target, id, acl_id).await?;

    let mut tx = db.begin().await?;
    if recursive && matches!(target, Target::Node) {
        let blocked: i64 = sqlx::query_scalar(concat!(
            "with recursive sub as ( \
                 select id, acl_id from nodes where id = $1 \
                 union all \
                 select n.id, n.acl_id from nodes n join sub on n.parent_id = sub.id \
             ), items as ( \
                 select acl_id from sub union all \
                 select l.acl_id from leaves l join sub on sub.id = l.node_id \
             ) select count(*) from items i where not ",
            can!("i.acl_id", "change-policy", "$2")
        ))
        .bind(id)
        .bind(who.p())
        .fetch_one(&mut *tx)
        .await?;
        if blocked > 0 {
            return Err(AppError::Forbidden(format!(
                "you may not change {blocked} of the folders and items inside"
            )));
        }
        // Each policy found inside must let the actor switch to the new one.
        let inside: Vec<Uuid> = sqlx::query_scalar(
            "with recursive sub as ( \
                 select id, acl_id from nodes where id = $1 \
                 union all \
                 select n.id, n.acl_id from nodes n join sub on n.parent_id = sub.id \
             ) select acl_id from sub union \
             select l.acl_id from leaves l join sub on sub.id = l.node_id",
        )
        .bind(id)
        .fetch_all(&mut *tx)
        .await?;
        for from in inside {
            if let Some(m) = switch_refusal(db, who, from, None, acl_id).await? {
                return Err(AppError::Forbidden(format!("inside this folder: {m}")));
            }
        }
        sqlx::query(
            "with recursive sub as ( \
                 select id from nodes where id = $1 \
                 union all \
                 select n.id from nodes n join sub on n.parent_id = sub.id \
             ), a as (update nodes set acl_id = $2 where id in (select id from sub)) \
             update leaves set acl_id = $2 where node_id in (select id from sub)",
        )
        .bind(id)
        .bind(acl_id)
        .execute(&mut *tx)
        .await?;
    } else {
        sqlx::query(update_q)
            .bind(id)
            .bind(acl_id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// The policies the actor may put a thing under, for the policy dialog.
#[derive(Debug, Serialize)]
pub struct Choices {
    /// The policy it has now.
    pub current: Uuid,
    pub current_name: String,
    /// Whether the entries of the current policy limit where it may go.
    pub limited: bool,
    /// The policies to choose from, the current one included.
    pub acls: Vec<AclRef>,
}

pub async fn acl_choices(db: &PgPool, who: &Actor, target: Target, id: Uuid) -> AppResult<Choices> {
    macro_rules! q {
        ($t:literal, $r:expr) => {
            concat!("select ", $r, ", t.acl_id from ", $t, " t where t.id = $1")
        };
    }
    let read_q = match target {
        Target::Node => q!("nodes", rights!("t.acl_id", "$2")),
        Target::Leaf => q!("leaves", rights!("t.acl_id", "$2")),
        Target::Object => q!("objects", rights_obj!("t.acl_id", "$2", "t")),
    };
    let found: Option<(Vec<String>, Uuid)> = sqlx::query_as(read_q)
        .bind(id)
        .bind(who.p())
        .fetch_optional(db)
        .await?;
    let (rights, current) = match found {
        Some((r, a)) if has(&r, READ) => (r, a),
        _ => return Err(AppError::NotFound("not found".into())),
    };
    need(&rights, CHANGE_POLICY, "change who has access to this")?;
    let object = matches!(target, Target::Object).then_some(id);
    let switch = switch_targets(db, who, current, object).await?;
    let acls = list_acls(db, who)
        .await?
        .into_iter()
        .filter(|a| a.id == current || switch.allows(a.id))
        .collect();
    let current_name = sqlx::query_scalar("select name from objects where id = $1")
        .bind(current)
        .fetch_one(db)
        .await?;
    Ok(Choices {
        current,
        current_name,
        limited: switch != Switch::Any,
        acls,
    })
}

/// The forest's ACL controls who may create and delete trees.
pub async fn forest_acl(db: &PgPool) -> AppResult<Uuid> {
    Ok(sqlx::query_scalar("select acl_id from forest")
        .fetch_one(db)
        .await?)
}

pub async fn add_member(db: &PgPool, group: Uuid, member: Uuid) -> AppResult<()> {
    sqlx::query("insert into memberships values ($1, $2) on conflict do nothing")
        .bind(group)
        .bind(member)
        .execute(db)
        .await?;
    Ok(())
}

/// An action a policy entry can grant.
#[derive(Debug, Serialize, FromRow)]
pub struct Action {
    pub name: String,
    pub title: String,
    pub description: String,
    pub builtin: bool,
}

#[derive(Debug, Deserialize)]
pub struct ActionIn {
    pub name: Option<String>,
    pub title: String,
    #[serde(default)]
    pub description: String,
}

pub async fn actions(db: &PgPool) -> AppResult<Vec<Action>> {
    Ok(sqlx::query_as(
        "select name, title, description, builtin from actions \
         order by not builtin, case name when 'read' then 0 when 'write' then 1 \
         when 'delete' then 2 when 'change-policy' then 3 when 'hand-over' then 4 \
         when 'accept-ownership' then 5 else 6 end, name",
    )
    .fetch_all(db)
    .await?)
}

/// Managing actions needs write on the actions ACL of the forest row.
/// Checks a fixed machine name: a letter, then a-z, 0-9, _ and -.
pub fn slug<'a>(name: &'a str, what: &str) -> AppResult<&'a str> {
    let name = name.trim();
    if name.len() > 63
        || !name.starts_with(|c: char| c.is_ascii_lowercase())
        || !name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '-'))
    {
        return Err(AppError::BadRequest(format!(
            "{what} name starts with a letter and holds only a-z, 0-9, _ and -, at most 63 characters"
        )));
    }
    Ok(name)
}

pub async fn need_actions_write(db: &PgPool, who: &Actor) -> AppResult<()> {
    let acl: Uuid = sqlx::query_scalar("select actions_acl_id from forest")
        .fetch_one(db)
        .await?;
    need(&who.rights_on(db, acl).await?, WRITE, "manage actions")
}

/// The rights of the actor on the actions catalogue.
pub async fn actions_rights(db: &PgPool, who: &Actor) -> AppResult<Vec<String>> {
    let acl: Uuid = sqlx::query_scalar("select actions_acl_id from forest")
        .fetch_one(db)
        .await?;
    who.rights_on(db, acl).await
}

pub async fn create_action(db: &PgPool, who: &Actor, a: &ActionIn) -> AppResult<Action> {
    need_actions_write(db, who).await?;
    let name = slug(a.name.as_deref().unwrap_or(""), "an action")?;
    let title = crate::tree::clean_name(&a.title)?;
    let done = sqlx::query(
        "insert into actions (name, title, description) values ($1, $2, $3) on conflict do nothing",
    )
    .bind(name)
    .bind(&title)
    .bind(a.description.trim())
    .execute(db)
    .await?;
    if done.rows_affected() == 0 {
        return Err(AppError::Conflict(format!(
            "there is already an action `{name}`"
        )));
    }
    action(db, name).await
}

async fn action(db: &PgPool, name: &str) -> AppResult<Action> {
    sqlx::query_as("select name, title, description, builtin from actions where name = $1")
        .bind(name)
        .fetch_optional(db)
        .await?
        .ok_or_else(|| AppError::NotFound("no such action".into()))
}

/// Changes a custom action's title and description; the name stays.
pub async fn update_action(
    db: &PgPool,
    who: &Actor,
    name: &str,
    a: &ActionIn,
) -> AppResult<Action> {
    need_actions_write(db, who).await?;
    action(db, name).await?;
    let title = crate::tree::clean_name(&a.title)?;
    sqlx::query("update actions set title = $2, description = $3 where name = $1")
        .bind(name)
        .bind(title)
        .bind(a.description.trim())
        .execute(db)
        .await?;
    action(db, name).await
}

/// Removes a custom action, and with it every grant of it.
pub async fn delete_action(db: &PgPool, who: &Actor, name: &str) -> AppResult<()> {
    need_actions_write(db, who).await?;
    action(db, name).await?;
    sqlx::query("delete from actions where name = $1")
        .bind(name)
        .execute(db)
        .await?;
    Ok(())
}
