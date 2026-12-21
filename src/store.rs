//! Доменные типы и порт хранилища уведомлений.
//!
//! Переехали из ядра (фаза 6, шаг 3): ядро — это словарь и загрузчик, доменные
//! типы и порты принадлежат тому, кто их определяет. Реализацию порта
//! регистрирует хост в реестре служб (`Platform`), плагин достаёт её по типу.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use svod_kernel::error::ApiResult;

/// Уведомление пользователя (история in-app колокольчика).
/// Материализуется по адресатам события жизненного цикла — одна строка на получателя.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Notification {
    pub id: Uuid,
    /// Логин получателя — наружу не отдаётся (выборка уже по нему).
    #[serde(skip)]
    pub recipient: String,
    pub code: String,
    pub object_id: Uuid,
    pub message: String,
    pub occurred_at: String,
    pub read: bool,
    /// Место внутри объекта: сообщение форума, запись обсуждения. Пусто —
    /// уведомление про объект целиком.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub anchor: Option<Uuid>,
}

/// Подписка браузера на push. Ключ — адрес, выданный push-службой.
#[derive(Debug, Clone)]
pub struct PushSubscription {
    pub endpoint: String,
    /// Логин получателя (тот же ключ, что у уведомлений).
    pub uid: String,
    /// Ключи шифрования тела. Сейчас не используются — шлём пустой push, — но
    /// хранятся: без них нельзя будет начать слать текст, не переподписав всех.
    pub p256dh: String,
    pub auth: String,
}

/// Суб-порт: in-app уведомления (порт плагина `notifications`).
#[async_trait]
pub trait NotificationRepo: Send + Sync {
    /// Сохранить уведомления (по одному на получателя). Best-effort на стороне вызова.
    async fn insert_notifications(&self, rows: Vec<Notification>) -> ApiResult<()>;

    /// Atomically store a private notice and deduplicate by (delivery ID, stable UID).
    /// Clearing the inbox must not release the deduplication key.
    async fn insert_once(
        &self,
        delivery_id: Uuid,
        recipient_uid: &str,
        notification: Notification,
    ) -> ApiResult<()>;

    /// Подписки человека на push (может быть несколько: телефон, ноутбук).
    async fn list_push_subscriptions(&self, uid: &str) -> ApiResult<Vec<PushSubscription>>;
    /// Сохранить подписку. Повтор по тому же адресу — обновление, а не дубль:
    /// браузер присылает один и тот же адрес при каждом заходе.
    async fn save_push_subscription(&self, sub: PushSubscription) -> ApiResult<()>;
    /// Убрать подписку: человек отписался или служба ответила «её больше нет».
    async fn delete_push_subscription(&self, endpoint: &str) -> ApiResult<()>;
    /// Freshest first. Private notices match the stable UID; only public-event notices match the login.
    async fn list_notifications_for(
        &self,
        uid: &str,
        recipient: &str,
    ) -> ApiResult<Vec<Notification>>;
    async fn mark_notifications_read_for(&self, uid: &str, recipient: &str) -> ApiResult<()>;
    async fn mark_notification_read_for(
        &self,
        id: Uuid,
        uid: &str,
        recipient: &str,
    ) -> ApiResult<()>;
    async fn clear_notifications_for(&self, uid: &str, recipient: &str) -> ApiResult<()>;
    /// Переписать получателя: логин человека сменился (переименование в админке
    /// или примирение при первом входе через ЕЛК), и уже накопленные уведомления
    /// должны поехать за ним — иначе они молча пропадают из его колокольчика.
    /// Возвращает число перенесённых записей.
    async fn reassign_recipient(&self, from: &str, to: &str) -> ApiResult<u64>;
}

svod_kernel::port!(dyn NotificationRepo, "NotificationRepo");
