//! Доменные типы и порт хранилища уведомлений.
//!
//! Переехали из ядра (фаза 6, шаг 3): ядро — это словарь и загрузчик, доменные
//! типы и порты принадлежат тому, кто их определяет. Реализацию порта
//! регистрирует хост в реестре служб (`Platform`), плагин достаёт её по типу.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use airegistry_kernel::error::ApiResult;

/// Имя порта — единственный источник строки для манифеста плагина и реестра
/// служб (внутри трейта нельзя: ассоциированная константа ломает dyn-совместимость).
pub const NOTIFICATION_REPO: &str = "NotificationRepo";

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
}

/// Суб-порт: in-app уведомления (порт плагина `notifications`).
#[async_trait]
pub trait NotificationRepo: Send + Sync {
    /// Сохранить уведомления (по одному на получателя). Best-effort на стороне вызова.
    async fn insert_notifications(&self, rows: Vec<Notification>) -> ApiResult<()>;
    /// Уведомления получателя — свежие сначала.
    async fn list_notifications(&self, recipient: &str) -> ApiResult<Vec<Notification>>;
    /// Пометить все уведомления получателя прочитанными.
    async fn mark_notifications_read(&self, recipient: &str) -> ApiResult<()>;
    /// Удалить все уведомления получателя.
    async fn clear_notifications(&self, recipient: &str) -> ApiResult<()>;
}
