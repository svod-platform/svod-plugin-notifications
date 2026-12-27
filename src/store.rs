//! Domain types and the notification storage port.
//!
//! The module gets the port implementation by type from the service registry (`Platform`).

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use svod_kernel::error::ApiResult;

/// A user notification (in-app bell history). Materialized from lifecycle event recipients—one row
/// per recipient.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Notification {
    pub id: Uuid,
    /// Recipient login—not returned externally (queries are already filtered by it).
    #[serde(skip)]
    pub recipient: String,
    pub code: String,
    pub object_id: Uuid,
    pub message: String,
    pub occurred_at: String,
    pub read: bool,
    /// Location within an object: a forum message, a discussion entry. Empty means the notification
    /// is about the entire object.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub anchor: Option<Uuid>,
}

/// Browser push subscription. The key is the address provided by the push service.
#[derive(Debug, Clone)]
pub struct PushSubscription {
    pub endpoint: String,
    /// Recipient login (the same key used by notifications).
    pub uid: String,
    /// Payload encryption keys. Not currently used—we send an empty push—but stored so we can start
    /// sending text without requiring everyone to resubscribe.
    pub p256dh: String,
    pub auth: String,
}

/// Sub-port: in-app notifications (the `notifications` plugin port).
#[async_trait]
pub trait NotificationRepo: Send + Sync {
    /// Persist notifications (one per recipient). Best-effort at the call site.
    async fn insert_notifications(&self, rows: Vec<Notification>) -> ApiResult<()>;

    /// Atomically store a private notice and return whether it was inserted.
    /// The (delivery ID, stable UID) key survives clearing the inbox.
    async fn insert_once(
        &self,
        delivery_id: Uuid,
        recipient_uid: &str,
        notification: Notification,
    ) -> ApiResult<bool>;

    /// A person's push subscriptions (may be several: phone, laptop).
    async fn list_push_subscriptions(&self, uid: &str) -> ApiResult<Vec<PushSubscription>>;
    /// Save a subscription. Repeated calls with the same address update it rather than create a
    /// duplicate: the browser sends the same address on every visit.
    async fn save_push_subscription(&self, sub: PushSubscription) -> ApiResult<()>;
    /// Remove a subscription: the person unsubscribed or the service replied that it no longer
    /// exists.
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
    /// Move notifications when a login changes, including on the first OIDC login. Returns the
    /// number of records moved.
    async fn reassign_recipient(&self, from: &str, to: &str) -> ApiResult<u64>;
}

svod_kernel::port!(dyn NotificationRepo, "NotificationRepo");
