//! Персональные уведомления в приложении и подключаемые каналы доставки.
mod email;
pub mod openapi;
pub mod pg;
pub mod push;
pub mod record;
mod schema_sql;
pub mod store;
mod telegram;

pub use email::EmailNotificationsPlugin;
pub use push::WebPushNotificationsPlugin;
pub use telegram::TelegramNotificationsPlugin;

use axum::{Json, extract::State, http::StatusCode, routing::get};
use svod_kernel::platform::Port;

use axum::extract::FromRef;
use std::sync::Arc;
use svod_kernel::AppState;

use crate::store::{Notification, NotificationRepo};

/// Контекст плагина: только СВОЙ порт, а не «всё хранилище».
/// Собирается один раз из реестра служб; хендлеры получают его через `FromRef`.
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
    description = "Уведомления текущего пользователя.",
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
    description = "Отметить уведомления прочитанными.",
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
    description = "Отметить одно уведомление прочитанным.",
    params(("id" = uuid::Uuid, Path,)),
    responses((status = 204), (status = 401))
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
    description = "Очистить уведомления.",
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

/// Плагин уведомлений. Каналы доставки выбирает продукт.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct NotificationsPlugin {}

impl NotificationsPlugin {
    /// Уведомления в приложении без внешних каналов доставки.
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

fn http_client() -> reqwest::ClientBuilder {
    let roots = webpki_root_certs::TLS_SERVER_ROOT_CERTS
        .iter()
        .flat_map(|cert| reqwest::Certificate::from_der(cert));
    reqwest::Client::builder().tls_certs_only(roots)
}

/// Закрываем шов ядра «перенос авторства»: когда логин человека меняется
/// (переименование в админке или примирение по почте при первом входе через
/// ЕЛК), его уже накопленные уведомления должны поехать за ним.
///
/// Уведомления адресуются ЛОГИНОМ, а не стабильным uid, — поэтому смена логина
/// без переноса тихо прятала их из колокольчика владельца.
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
            name: "Уведомления",
            deps: &[],
            default_enabled: true,
            requires: &[Storage::NAME],
            provides: &[<dyn NotificationRepo as Port>::NAME],
            features: &[],
        }
    }

    /// Своя таблица уведомлений — своя реализация порта.
    async fn provide_ports(
        &self,
        platform: &mut svod_kernel::platform::Platform,
    ) -> anyhow::Result<()> {
        let storage = platform.require::<Storage>();
        let repo = pg::store(&storage);
        platform.provide::<dyn store::NotificationRepo>(repo.clone());
        // Переезд уведомлений при смене логина — часть владения этими данными.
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

    /// Свои таблицы плагин привозит с собой.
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
