//! Clearing up, once an hour: what the `keep.*` settings say is old enough
//! goes, and so do ended sessions and old wrong-login counts.

use std::time::Duration;

use sqlx::PgPool;
use uuid::Uuid;

use crate::{
    error::AppResult,
    settings::{self, INBOX_DAYS, LOG_DAYS, TRASH_DAYS},
};

/// What one round removed.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Cleared {
    pub log_entries: u64,
    pub notices: u64,
    pub objects: u64,
    /// Objects old enough to go that something still needs.
    pub kept: u64,
}

/// Runs [`run`] now and then every hour, for as long as the server runs.
pub fn start(db: PgPool) {
    tokio::spawn(async move {
        let mut every = tokio::time::interval(Duration::from_secs(3600));
        loop {
            every.tick().await;
            match run(&db).await {
                Ok(c) if c != Cleared::default() => tracing::info!("cleared up: {c:?}"),
                Ok(_) => {}
                Err(e) => tracing::error!("cannot clear up: {e:?}"),
            }
        }
    });
}

/// One round of clearing up.
pub async fn run(db: &PgPool) -> AppResult<Cleared> {
    let v = settings::system(db, &[LOG_DAYS, INBOX_DAYS, TRASH_DAYS]).await?;
    let days = |i: usize| v[i].as_i64().unwrap_or(0);
    let mut c = Cleared::default();
    if days(0) > 0 {
        c.log_entries =
            sqlx::query("delete from activity_log where at < now() - make_interval(days => $1)")
                .bind(days(0) as i32)
                .execute(db)
                .await?
                .rows_affected();
    }
    if days(1) > 0 {
        // A hand over still waiting for its user stays.
        c.notices = sqlx::query(
            "delete from inbox_notices i where i.created_at < now() - make_interval(days => $1) \
             and not exists (select 1 from objects o where o.id = i.object_id \
                             and o.proposed_owner = i.user_id)",
        )
        .bind(days(1) as i32)
        .execute(db)
        .await?
        .rows_affected();
    }
    if days(2) > 0 {
        // Runs first: a main form goes only once its run has.
        let old: Vec<Uuid> = sqlx::query_scalar(
            "select t.object_id from trash t join objects o on o.id = t.object_id \
             where t.deleted_at < now() - make_interval(days => $1) \
             order by (o.type = 'workflow-instance') desc, t.deleted_at",
        )
        .bind(days(2) as i32)
        .fetch_all(db)
        .await?;
        for id in old {
            // What something still refers to cannot be deleted: it stays.
            match sqlx::query("delete from objects where id = $1")
                .bind(id)
                .execute(db)
                .await
            {
                Ok(_) => c.objects += 1,
                Err(sqlx::Error::Database(e)) if e.is_foreign_key_violation() => c.kept += 1,
                Err(e) => return Err(e.into()),
            }
        }
    }
    // Agents' codes, tokens and approvals that ran out.
    crate::oauth::clear(db).await?;
    // Ended sessions, and wrong tries of long ago.
    sqlx::query("delete from sessions where created_at < now() - make_interval(hours => $1)")
        .bind(settings::int(db, settings::LONGEST_HOURS).await? as i32)
        .execute(db)
        .await?;
    sqlx::query(
        "delete from login_failures where last_at < now() - interval '1 day' \
         and (locked_until is null or locked_until < now())",
    )
    .execute(db)
    .await?;
    Ok(c)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{access::Actor, settings::Level, tree};
    use serde_json::json;

    #[sqlx::test]
    async fn old_things_go_and_needed_ones_stay(db: PgPool) {
        let sys = Actor::system();
        // Nothing is cleared while the settings keep everything.
        let t = tree::create_tree(&db, &sys, "T").await.unwrap();
        let a = tree::add_object(
            &db,
            &sys,
            t.root_id,
            "note",
            "a",
            tree::Content::Text("x".into()),
        )
        .await
        .unwrap();
        tree::delete_leaf(&db, &sys, a.id).await.unwrap();
        sqlx::query("update trash set deleted_at = now() - interval '40 days'")
            .execute(&db)
            .await
            .unwrap();
        sqlx::query(
            "insert into activity_log (at, login_name, actor_name, action, method, route, status) \
             values (now() - interval '400 days', 'x', 'x', 'old', 'POST', '/', 200), \
                    (now(), 'x', 'x', 'new', 'POST', '/', 200)",
        )
        .execute(&db)
        .await
        .unwrap();
        assert_eq!(run(&db).await.unwrap(), Cleared::default());
        // A year of log, a month of Trash.
        for (k, d) in [(LOG_DAYS, 365), (TRASH_DAYS, 30)] {
            settings::set(&db, &sys, k, Level::System, &json!(d))
                .await
                .unwrap();
        }
        let c = run(&db).await.unwrap();
        assert_eq!((c.log_entries, c.objects, c.kept), (1, 1, 0));
        let left: i64 = sqlx::query_scalar("select count(*) from objects where id = $1")
            .bind(a.object_id)
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(left, 0);
    }
}
