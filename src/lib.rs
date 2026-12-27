//! Personal in-app notifications and pluggable delivery channels.
mod email;
pub mod openapi;
pub mod pg;
#[cfg(feature = "static-channels")]
pub mod push;
pub mod record;
mod schema_sql;
pub mod store;
#[cfg(feature = "static-channels")]
mod telegram;

pub use email::EmailNotificationsPlugin;
#[cfg(feature = "static-channels")]
pub use push::WebPushNotificationsPlugin;
#[cfg(feature = "static-channels")]
pub use telegram::TelegramNotificationsPlugin;

#[async_trait::async_trait]
pub trait DeliveryChannels: Send + Sync {
    async fn notify(&self, state: &AppState, recipients: &[String], message: &str);
}
svod_kernel::port!(dyn DeliveryChannels, "NotificationDeliveryChannels");

use axum::{Json, extract::State, http::StatusCode, routing::get};
use svod_kernel::platform::Port;

use axum::extract::FromRef;
use std::sync::Arc;
use svod_kernel::AppState;

use crate::store::{Notification, NotificationRepo};

/// Plugin context: only its OWN port, not “the whole storage.” Built once from the service
/// registry; handlers receive it through `FromRef`.
#[derive(Clone)]
pub struct NotificationsCtx {
    pub repo: Arc<dyn NotificationRepo>,
}

impl FromRef<AppState> for NotificationsCtx {
    fn from_ref(p: &AppState) -> Self {
        NotificationsCtx {
            repo: p.require::<dyn NotificationRepo>(),
        }
    }
}
use svod_kernel::error::{ApiResult, AppError};
use svod_kernel::plugin::{NavContribution, Plugin, PluginDep, PluginManifest};
use svod_kernel::session::CurrentUser;
use svod_kernel::storage::Storage;

#[utoipa::path(
    get, path = "/api/v1/notifications", tag = "notifications",
    description = "Notifications for the current user.",
    responses((status = 200, body = [Notification]), (status = 401))
)]
pub async fn list_notifications(
    State(cx): State<NotificationsCtx>,
    CurrentUser(user): CurrentUser,
) -> ApiResult<Json<Vec<Notification>>> {
    if user.is_guest() {
        return Err(AppError::Unauthorized);
    }
    Ok(Json(
        cx.repo
            .list_notifications_for(user.uid(), &user.sub)
            .await?,
    ))
}

#[utoipa::path(
    post, path = "/api/v1/notifications/read", tag = "notifications",
    description = "Mark notifications as read.",
    responses((status = 204), (status = 401))
)]
pub async fn read_notifications(
    State(cx): State<NotificationsCtx>,
    CurrentUser(user): CurrentUser,
) -> ApiResult<StatusCode> {
    if user.is_guest() {
        return Err(AppError::Unauthorized);
    }
    cx.repo
        .mark_notifications_read_for(user.uid(), &user.sub)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post, path = "/api/v1/notifications/{id}/read", tag = "notifications",
    description = "Mark one notification as read.",
    params(("id" = uuid::Uuid, Path,)),
    responses((status = 204), (status = 400, description = "Invalid UUID", body = String, content_type = "text/plain"), (status = 401))
)]
pub async fn read_notification(
    State(cx): State<NotificationsCtx>,
    CurrentUser(user): CurrentUser,
    axum::extract::Path(id): axum::extract::Path<uuid::Uuid>,
) -> ApiResult<StatusCode> {
    if user.is_guest() {
        return Err(AppError::Unauthorized);
    }
    cx.repo
        .mark_notification_read_for(id, user.uid(), &user.sub)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    delete, path = "/api/v1/notifications", tag = "notifications",
    description = "Clear notifications.",
    responses((status = 204), (status = 401))
)]
pub async fn clear_notifications(
    State(cx): State<NotificationsCtx>,
    CurrentUser(user): CurrentUser,
) -> ApiResult<StatusCode> {
    if user.is_guest() {
        return Err(AppError::Unauthorized);
    }
    cx.repo
        .clear_notifications_for(user.uid(), &user.sub)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Notifications plugin. The product chooses the delivery channels.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct NotificationsPlugin {}

impl NotificationsPlugin {
    /// In-app notifications without external delivery channels.
    pub const fn core() -> Self {
        Self {}
    }
}

fn channel_manifest(
    id: &'static str,
    name: &'static str,
    provides: &'static [&'static str],
) -> PluginManifest {
    const NOTIFICATIONS: PluginDep = PluginDep {
        id: "notifications",
        version: "0.4",
    };
    PluginManifest {
        id,
        name,
        version: env!("CARGO_PKG_VERSION"),
        kernel: "0.4",
        deps: &[NOTIFICATIONS],
        default_enabled: true,
        requires: &[<dyn NotificationRepo as Port>::NAME],
        provides,
        features: &[],
    }
}

#[cfg(feature = "static-channels")]
fn http_client() -> reqwest::ClientBuilder {
    let roots = webpki_root_certs::TLS_SERVER_ROOT_CERTS
        .iter()
        .flat_map(|cert| reqwest::Certificate::from_der(cert));
    reqwest::Client::builder().tls_certs_only(roots)
}

/// When the login changes, move accumulated notifications to the new address.
///
/// Notifications are addressed by LOGIN, not stable uid, so changing a login without moving
/// notifications silently hid them from their owner's bell.
struct NotificationAuthorship(std::sync::Arc<dyn store::NotificationRepo>);

#[async_trait::async_trait]
impl svod_kernel::authorship::Authorship for NotificationAuthorship {
    async fn reassign(&self, from: String, to: String) -> u64 {
        self.0.reassign_recipient(&from, &to).await.unwrap_or(0)
    }
}

#[async_trait::async_trait]
impl Plugin for NotificationsPlugin {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            id: "notifications",
            version: env!("CARGO_PKG_VERSION"),
            kernel: "0.4",
            name: "Notifications",
            deps: &[],
            default_enabled: true,
            requires: &[Storage::NAME],
            provides: &[<dyn NotificationRepo as Port>::NAME],
            features: &[],
        }
    }

    /// Its own notifications table means its own port implementation.
    async fn provide_ports(
        &self,
        platform: &mut svod_kernel::platform::Platform,
    ) -> anyhow::Result<()> {
        let storage = platform.require::<Storage>();
        let repo = pg::store(&storage);
        platform.provide::<dyn store::NotificationRepo>(repo.clone());
        // Moving notifications when the login changes is part of owning this data.
        platform.provide::<dyn svod_kernel::authorship::Authorship>(std::sync::Arc::new(
            NotificationAuthorship(repo),
        ));
        Ok(())
    }

    fn openapi(&self) -> Option<utoipa::openapi::OpenApi> {
        Some(<openapi::PluginApi as utoipa::OpenApi>::openapi())
    }

    fn wire(&self, platform: &AppState) {
        let Some(bus) = platform.get::<dyn svod_kernel::events::EventBus>() else {
            return;
        };
        let state = Arc::downgrade(platform);
        bus.set_notifier(Box::new(move |ev, actor| {
            let state = state.upgrade();
            Box::pin(async move {
                if let Some(state) = state {
                    record::record(&state, ev, actor).await;
                }
            })
        }));
    }

    /// The plugin brings its own tables.
    fn migrations(&self) -> &'static [svod_kernel::migrations::Migration] {
        schema_sql::MIGRATIONS
    }

    fn routes(&self) -> axum::Router<AppState> {
        axum::Router::new()
            .route(
                "/notifications",
                get(list_notifications).delete(clear_notifications),
            )
            .route(
                "/notifications/read",
                axum::routing::post(read_notifications),
            )
            .route(
                "/notifications/{id}/read",
                axum::routing::post(read_notification),
            )
    }

    fn nav(&self) -> Vec<NavContribution> {
        vec![NavContribution {
            path: "/notifications",
            icon: "pi pi-bell",
            label_key: "notif.inboxTitle",
            group: "work",
            requires_role: None,
        }]
    }
}
