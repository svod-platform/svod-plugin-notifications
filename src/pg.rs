//! Хранение уведомлений: своя таблица, свои запросы.
//!
//! Уведомления — блок платформы, но не всякий проект их держит именно так;
//! поэтому и порт, и обе его реализации принадлежат плагину. Раньше строки и
//! запросы лежали в общем репозитории продукта рядом с чужими портами.
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use diesel::prelude::*;
use diesel_async::RunQueryDsl;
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

/// Строка уведомления.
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

/// Уведомления в Postgres.
pub struct PgNotifications {
    pool: PgPool,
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

    async fn list_notifications(&self, recipient: &str) -> ApiResult<Vec<Notification>> {
        let mut conn = self.pool.get().await.map_err(internal)?;
        let rows: Vec<NotifRow> = notifications::table
            .filter(notifications::recipient.eq(recipient))
            .select(NotifRow::as_select())
            // Свежие сначала — по времени события, а не по времени вставки:
            // пачка уведомлений пишется одним запросом и получает ОДИН
            // `created_at`, из-за чего порядок внутри пачки был произволен.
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

    async fn mark_notifications_read(&self, recipient: &str) -> ApiResult<()> {
        let mut conn = self.pool.get().await.map_err(internal)?;
        diesel::update(notifications::table.filter(notifications::recipient.eq(recipient)))
            .set(notifications::read.eq(true))
            .execute(&mut *conn)
            .await
            .map_err(internal)?;
        Ok(())
    }

    async fn mark_notification_read(&self, id: Uuid, recipient: &str) -> ApiResult<()> {
        let mut conn = self.pool.get().await.map_err(internal)?;
        // Гейт владения — в WHERE: чужую строку не тронем (0 rows affected).
        diesel::update(
            notifications::table
                .filter(notifications::id.eq(id))
                .filter(notifications::recipient.eq(recipient)),
        )
        .set(notifications::read.eq(true))
        .execute(&mut *conn)
        .await
        .map_err(internal)?;
        Ok(())
    }

    async fn clear_notifications(&self, recipient: &str) -> ApiResult<()> {
        let mut conn = self.pool.get().await.map_err(internal)?;
        diesel::delete(notifications::table.filter(notifications::recipient.eq(recipient)))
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

/// Уведомления в памяти (демо и тесты).
#[derive(Default)]
pub struct MemNotifications {
    rows: RwLock<Vec<Notification>>,
    subs: RwLock<Vec<PushSubscription>>,
}

#[async_trait]
impl NotificationRepo for MemNotifications {
    async fn insert_notifications(&self, rows: Vec<Notification>) -> ApiResult<()> {
        self.rows.write().unwrap().extend(rows);
        Ok(())
    }

    async fn list_push_subscriptions(&self, uid: &str) -> ApiResult<Vec<PushSubscription>> {
        Ok(self
            .subs
            .read()
            .unwrap()
            .iter()
            .filter(|s| s.uid == uid)
            .cloned()
            .collect())
    }

    async fn save_push_subscription(&self, sub: PushSubscription) -> ApiResult<()> {
        let mut g = self.subs.write().unwrap();
        g.retain(|s| s.endpoint != sub.endpoint);
        g.push(sub);
        Ok(())
    }

    async fn delete_push_subscription(&self, endpoint: &str) -> ApiResult<()> {
        self.subs
            .write()
            .unwrap()
            .retain(|s| s.endpoint != endpoint);
        Ok(())
    }
    async fn list_notifications(&self, recipient: &str) -> ApiResult<Vec<Notification>> {
        let g = self.rows.read().unwrap();
        // Свежие сначала — по времени события. Добавленные позже идут раньше при
        // равном времени (обход с конца + устойчивая сортировка), как и в базе.
        let mut v: Vec<Notification> = g
            .iter()
            .rev()
            .filter(|n| n.recipient == recipient)
            .cloned()
            .collect();
        v.sort_by(|a, b| b.occurred_at.cmp(&a.occurred_at));
        Ok(v)
    }
    async fn mark_notifications_read(&self, recipient: &str) -> ApiResult<()> {
        for n in self.rows.write().unwrap().iter_mut() {
            if n.recipient == recipient {
                n.read = true;
            }
        }
        Ok(())
    }
    async fn mark_notification_read(&self, id: Uuid, recipient: &str) -> ApiResult<()> {
        for n in self.rows.write().unwrap().iter_mut() {
            if n.id == id && n.recipient == recipient {
                n.read = true;
            }
        }
        Ok(())
    }
    async fn clear_notifications(&self, recipient: &str) -> ApiResult<()> {
        self.rows
            .write()
            .unwrap()
            .retain(|n| n.recipient != recipient);
        Ok(())
    }

    async fn reassign_recipient(&self, from: &str, to: &str) -> ApiResult<u64> {
        let mut n = 0;
        for row in self.rows.write().unwrap().iter_mut() {
            if row.recipient == from {
                row.recipient = to.to_string();
                n += 1;
            }
        }
        Ok(n)
    }
}

/// Реализация порта под выбранное хранилище.
pub fn store(storage: &Storage) -> Arc<dyn NotificationRepo> {
    match storage {
        Storage::Postgres(pool) => Arc::new(PgNotifications { pool: pool.clone() }),
        Storage::Memory { .. } => Arc::new(MemNotifications::default()),
    }
}
