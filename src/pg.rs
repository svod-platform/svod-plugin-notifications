//! Notification storage: its own table and queries.
//!
//! Notifications are a platform component, but not every project stores them this way. That is why
//! both the port and its implementations belong to the plugin. Previously, the rows and queries
//! lived in the product's shared repository alongside unrelated ports.
use std::{
    collections::HashSet,
    sync::{Arc, RwLock},
};

use async_trait::async_trait;
use diesel::prelude::*;
use diesel_async::{AsyncConnection, RunQueryDsl};
use uuid::Uuid;

use svod_kernel::error::ApiResult;
use svod_kernel::storage::{PgPool, Storage, internal};

use crate::store::{Notification, NotificationRepo, PushSubscription};

diesel::table! {
notifications (id) {
    id -> Uuid,
    recipient -> Text,
    code -> Text,
    object_id -> Uuid,
    message -> Text,
    occurred_at -> Text,
    read -> Bool,
    created_at -> Timestamptz,
    anchor -> Nullable<Uuid>,
    recipient_uid -> Nullable<Text>,
}
}

diesel::table! {
notification_deliveries (delivery_id, recipient_uid) {
    delivery_id -> Uuid,
    recipient_uid -> Text,
}
}

diesel::table! {
push_subscriptions (endpoint) {
    endpoint -> Text,
    uid -> Text,
    p256dh -> Text,
    auth -> Text,
    created_at -> Timestamptz,
}
}

/// A notification row.
#[derive(Queryable, Selectable, Insertable)]
#[diesel(table_name = notifications, check_for_backend(diesel::pg::Pg))]
struct NotifRow {
    id: Uuid,
    recipient: String,
    code: String,
    object_id: Uuid,
    message: String,
    occurred_at: String,
    read: bool,
    anchor: Option<Uuid>,
    recipient_uid: Option<String>,
}

impl From<Notification> for NotifRow {
    fn from(n: Notification) -> Self {
        NotifRow {
            id: n.id,
            recipient: n.recipient,
            code: n.code,
            object_id: n.object_id,
            message: n.message,
            occurred_at: n.occurred_at,
            read: n.read,
            anchor: n.anchor,
            recipient_uid: None,
        }
    }
}
impl From<NotifRow> for Notification {
    fn from(r: NotifRow) -> Self {
        Notification {
            id: r.id,
            recipient: r.recipient,
            code: r.code,
            object_id: r.object_id,
            message: r.message,
            occurred_at: r.occurred_at,
            read: r.read,
            anchor: r.anchor,
        }
    }
}

/// Notifications in Postgres.
pub struct PgNotifications {
    pool: PgPool,
}

macro_rules! inbox {
    ($uid:expr, $recipient:expr) => {
        notifications::table.filter(
            notifications::recipient_uid
                .eq($uid)
                .or(notifications::recipient_uid
                    .is_null()
                    .and(notifications::recipient.eq($recipient))),
        )
    };
}

#[async_trait]
impl NotificationRepo for PgNotifications {
    async fn insert_notifications(&self, rows: Vec<Notification>) -> ApiResult<()> {
        if rows.is_empty() {
            return Ok(());
        }
        let new_rows: Vec<NotifRow> = rows.into_iter().map(NotifRow::from).collect();
        let mut conn = self.pool.get().await.map_err(internal)?;
        diesel::insert_into(notifications::table)
            .values(&new_rows)
            .execute(&mut *conn)
            .await
            .map_err(internal)?;
        Ok(())
    }

    async fn insert_once(
        &self,
        delivery_id: Uuid,
        recipient_uid: &str,
        notification: Notification,
    ) -> ApiResult<bool> {
        let mut conn = self.pool.get().await.map_err(internal)?;
        conn.transaction::<_, diesel::result::Error, _>(async |conn| {
            let inserted = diesel::insert_into(notification_deliveries::table)
                .values((
                    notification_deliveries::delivery_id.eq(delivery_id),
                    notification_deliveries::recipient_uid.eq(recipient_uid),
                ))
                .on_conflict_do_nothing()
                .execute(conn)
                .await?;
            if inserted == 0 {
                return Ok(false);
            }
            let mut row = NotifRow::from(notification);
            row.recipient_uid = Some(recipient_uid.to_owned());
            diesel::insert_into(notifications::table)
                .values(row)
                .execute(conn)
                .await?;
            Ok(true)
        })
        .await
        .map_err(internal)
    }

    async fn list_push_subscriptions(&self, uid: &str) -> ApiResult<Vec<PushSubscription>> {
        let mut conn = self.pool.get().await.map_err(internal)?;
        let rows: Vec<(String, String, String, String)> = push_subscriptions::table
            .filter(push_subscriptions::uid.eq(uid))
            .select((
                push_subscriptions::endpoint,
                push_subscriptions::uid,
                push_subscriptions::p256dh,
                push_subscriptions::auth,
            ))
            .load(&mut *conn)
            .await
            .map_err(internal)?;
        Ok(rows
            .into_iter()
            .map(|(endpoint, uid, p256dh, auth)| PushSubscription {
                endpoint,
                uid,
                p256dh,
                auth,
            })
            .collect())
    }

    async fn save_push_subscription(&self, sub: PushSubscription) -> ApiResult<()> {
        let mut conn = self.pool.get().await.map_err(internal)?;
        diesel::insert_into(push_subscriptions::table)
            .values((
                push_subscriptions::endpoint.eq(&sub.endpoint),
                push_subscriptions::uid.eq(&sub.uid),
                push_subscriptions::p256dh.eq(&sub.p256dh),
                push_subscriptions::auth.eq(&sub.auth),
            ))
            .on_conflict(push_subscriptions::endpoint)
            .do_update()
            .set((
                push_subscriptions::uid.eq(&sub.uid),
                push_subscriptions::p256dh.eq(&sub.p256dh),
                push_subscriptions::auth.eq(&sub.auth),
            ))
            .execute(&mut *conn)
            .await
            .map_err(internal)?;
        Ok(())
    }

    async fn delete_push_subscription(&self, endpoint: &str) -> ApiResult<()> {
        let mut conn = self.pool.get().await.map_err(internal)?;
        diesel::delete(push_subscriptions::table.filter(push_subscriptions::endpoint.eq(endpoint)))
            .execute(&mut *conn)
            .await
            .map_err(internal)?;
        Ok(())
    }

    async fn list_notifications_for(
        &self,
        uid: &str,
        recipient: &str,
    ) -> ApiResult<Vec<Notification>> {
        let mut conn = self.pool.get().await.map_err(internal)?;
        let rows: Vec<NotifRow> = inbox!(uid, recipient)
            .select(NotifRow::as_select())
            // Newest first, by event time rather than insertion time: a batch of notifications is
            // written in one query and gets a single `created_at`, so the order within a batch used
            // to be arbitrary.
            .order((
                notifications::occurred_at.desc(),
                notifications::created_at.desc(),
            ))
            .limit(50)
            .load(&mut *conn)
            .await
            .map_err(internal)?;
        Ok(rows.into_iter().map(Notification::from).collect())
    }

    async fn mark_notifications_read_for(&self, uid: &str, recipient: &str) -> ApiResult<()> {
        let mut conn = self.pool.get().await.map_err(internal)?;
        diesel::update(inbox!(uid, recipient))
            .set(notifications::read.eq(true))
            .execute(&mut *conn)
            .await
            .map_err(internal)?;
        Ok(())
    }

    async fn mark_notification_read_for(
        &self,
        id: Uuid,
        uid: &str,
        recipient: &str,
    ) -> ApiResult<()> {
        let mut conn = self.pool.get().await.map_err(internal)?;
        diesel::update(inbox!(uid, recipient).filter(notifications::id.eq(id)))
            .set(notifications::read.eq(true))
            .execute(&mut *conn)
            .await
            .map_err(internal)?;
        Ok(())
    }

    async fn clear_notifications_for(&self, uid: &str, recipient: &str) -> ApiResult<()> {
        let mut conn = self.pool.get().await.map_err(internal)?;
        diesel::delete(inbox!(uid, recipient))
            .execute(&mut *conn)
            .await
            .map_err(internal)?;
        Ok(())
    }

    async fn reassign_recipient(&self, from: &str, to: &str) -> ApiResult<u64> {
        let mut conn = self.pool.get().await.map_err(internal)?;
        let n = diesel::update(notifications::table.filter(notifications::recipient.eq(from)))
            .set(notifications::recipient.eq(to))
            .execute(&mut *conn)
            .await
            .map_err(internal)?;
        Ok(n as u64)
    }
}

/// In-memory notifications (for demos and tests).
#[derive(Default)]
pub struct MemNotifications {
    inbox: RwLock<MemInbox>,
    subs: RwLock<Vec<PushSubscription>>,
}

#[derive(Default)]
struct MemInbox {
    rows: Vec<(Option<String>, Notification)>,
    deliveries: HashSet<(Uuid, String)>,
}

fn owned_by(row: &(Option<String>, Notification), uid: &str, recipient: &str) -> bool {
    match row.0.as_deref() {
        Some(owner) => owner == uid,
        None => row.1.recipient == recipient,
    }
}

#[async_trait]
impl NotificationRepo for MemNotifications {
    async fn insert_notifications(&self, rows: Vec<Notification>) -> ApiResult<()> {
        self.inbox
            .write()
            .map_err(internal)?
            .rows
            .extend(rows.into_iter().map(|row| (None, row)));
        Ok(())
    }

    async fn insert_once(
        &self,
        delivery_id: Uuid,
        recipient_uid: &str,
        notification: Notification,
    ) -> ApiResult<bool> {
        let mut inbox = self.inbox.write().map_err(internal)?;
        if !inbox
            .deliveries
            .insert((delivery_id, recipient_uid.to_owned()))
        {
            return Ok(false);
        }
        inbox
            .rows
            .push((Some(recipient_uid.to_owned()), notification));
        Ok(true)
    }

    async fn list_push_subscriptions(&self, uid: &str) -> ApiResult<Vec<PushSubscription>> {
        Ok(self
            .subs
            .read()
            .map_err(internal)?
            .iter()
            .filter(|s| s.uid == uid)
            .cloned()
            .collect())
    }

    async fn save_push_subscription(&self, sub: PushSubscription) -> ApiResult<()> {
        let mut g = self.subs.write().map_err(internal)?;
        g.retain(|s| s.endpoint != sub.endpoint);
        g.push(sub);
        Ok(())
    }

    async fn delete_push_subscription(&self, endpoint: &str) -> ApiResult<()> {
        self.subs
            .write()
            .map_err(internal)?
            .retain(|s| s.endpoint != endpoint);
        Ok(())
    }

    async fn list_notifications_for(
        &self,
        uid: &str,
        recipient: &str,
    ) -> ApiResult<Vec<Notification>> {
        let g = self.inbox.read().map_err(internal)?;
        // Newest first, by event time. When event times match, later additions come first (reverse
        // iteration and stable sorting), as in the database.
        let mut v: Vec<Notification> = g
            .rows
            .iter()
            .rev()
            .filter(|row| owned_by(row, uid, recipient))
            .map(|(_, n)| n.clone())
            .collect();
        v.sort_by(|a, b| b.occurred_at.cmp(&a.occurred_at));
        Ok(v)
    }
    async fn mark_notifications_read_for(&self, uid: &str, recipient: &str) -> ApiResult<()> {
        for row in &mut self.inbox.write().map_err(internal)?.rows {
            if owned_by(row, uid, recipient) {
                row.1.read = true;
            }
        }
        Ok(())
    }
    async fn mark_notification_read_for(
        &self,
        id: Uuid,
        uid: &str,
        recipient: &str,
    ) -> ApiResult<()> {
        for row in &mut self.inbox.write().map_err(internal)?.rows {
            if row.1.id == id && owned_by(row, uid, recipient) {
                row.1.read = true;
            }
        }
        Ok(())
    }
    async fn clear_notifications_for(&self, uid: &str, recipient: &str) -> ApiResult<()> {
        self.inbox
            .write()
            .map_err(internal)?
            .rows
            .retain(|row| !owned_by(row, uid, recipient));
        Ok(())
    }

    async fn reassign_recipient(&self, from: &str, to: &str) -> ApiResult<u64> {
        let mut n = 0;
        for (_, row) in &mut self.inbox.write().map_err(internal)?.rows {
            if row.recipient == from {
                row.recipient = to.to_string();
                n += 1;
            }
        }
        Ok(n)
    }
}

/// Port implementation for the selected storage backend.
pub fn store(storage: &Storage) -> Arc<dyn NotificationRepo> {
    match storage {
        Storage::Postgres(pool) => Arc::new(PgNotifications { pool: pool.clone() }),
        Storage::Memory { .. } => Arc::new(MemNotifications::default()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn delivery_is_personal_and_retry_does_not_restore_cleared_notification() -> ApiResult<()>
    {
        let repo = MemNotifications::default();
        let delivery = Uuid::new_v4();
        let notification = |recipient: &str| Notification {
            id: Uuid::new_v4(),
            recipient: recipient.into(),
            code: "test".into(),
            object_id: Uuid::nil(),
            message: "Test notification".into(),
            occurred_at: "2026-12-14T00:00:00+00:00".into(),
            read: false,
            anchor: None,
        };
        let row = notification("old-login");
        let id = row.id;
        assert!(repo.insert_once(delivery, "first", row).await?);
        assert!(
            repo.insert_once(delivery, "second", notification("other"))
                .await?
        );
        assert!(
            !repo
                .insert_once(delivery, "first", notification("renamed"))
                .await?
        );

        let public = notification("old-login");
        let public_id = public.id;
        repo.insert_notifications(vec![public]).await?;
        repo.mark_notification_read_for(id, "new-owner", "old-login")
            .await?;
        repo.mark_notifications_read_for("new-owner", "old-login")
            .await?;
        let rows = repo
            .list_notifications_for("new-owner", "old-login")
            .await?;
        assert_eq!(
            rows.iter()
                .map(|row| (row.id, row.read))
                .collect::<Vec<_>>(),
            [(public_id, true)]
        );
        repo.clear_notifications_for("new-owner", "old-login")
            .await?;
        assert!(
            repo.list_notifications_for("new-owner", "old-login")
                .await?
                .is_empty()
        );
        let rows = repo.list_notifications_for("first", "renamed").await?;
        assert_eq!(
            rows.iter()
                .map(|row| (row.id, row.read))
                .collect::<Vec<_>>(),
            [(id, false)]
        );
        repo.clear_notifications_for("first", "renamed").await?;
        assert!(
            !repo
                .insert_once(delivery, "first", notification("renamed"))
                .await?
        );
        assert!(
            repo.list_notifications_for("first", "renamed")
                .await?
                .is_empty()
        );
        let second = repo.list_notifications_for("second", "other").await?;
        assert_eq!(
            second
                .iter()
                .map(|row| row.recipient.as_str())
                .collect::<Vec<_>>(),
            ["other"]
        );
        Ok(())
    }
}
