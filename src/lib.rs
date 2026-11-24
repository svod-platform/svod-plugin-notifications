//! Плагин «Уведомления» — эталонный физический плагин-крейт платформы.
//!
//! Вносит HTTP-маршруты in-app уведомлений (`/notifications*`) и пункт навигации.
//! Материализация уведомлений по событиям жизненного цикла (`record`) живёт в
//! продукте (`api::handlers::notifications`) — она кросс-каттинг (email/адресаты,
//! завязана на auth/настройки/email), а плагин отвечает за чтение/маршруты/тумблер.
pub mod openapi;
pub mod pg;
pub mod push;
pub mod record;
mod schema_sql;
pub mod store;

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
use svod_kernel::plugin::{NavContribution, Plugin, PluginManifest};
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
    Ok(Json(cx.repo.list_notifications(&user.sub).await?))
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
    cx.repo.mark_notifications_read(&user.sub).await?;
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
    cx.repo.mark_notification_read(id, &user.sub).await?;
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
    cx.repo.clear_notifications(&user.sub).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Плагин уведомлений.
pub struct NotificationsPlugin;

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
            kernel: "0.3",
            name: "Уведомления",
            deps: &[],
            default_enabled: true,
            requires: &[Storage::NAME, <dyn store::NotificationRepo as Port>::NAME],
            provides: &[],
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
        // Кто исполняет отложенные письма. Регистрируем здесь, а не в
        // provide_ports: там реестр служб ещё собирается, а обработчику нужен
        // готовый — он через него берёт почтовый канал и настройки НА МОМЕНТ
        // отправки, а не на момент постановки в очередь.
        if let Some(q) = platform.get::<dyn svod_kernel::jobs::JobQueue>() {
            let app = platform.clone();
            q.register(
                record::EMAIL_JOB,
                std::sync::Arc::new(move |payload: Vec<u8>| {
                    let app = app.clone();
                    Box::pin(async move {
                        let l: record::Letter = serde_json::from_slice(&payload)?;
                        let settings = svod_kernel::settings_snapshot::current(&app);
                        match &l.card {
                            Some(card) => {
                                svod_kernel::mailer::send_letter(&app, &settings, &l.to, card).await
                            }
                            None => {
                                svod_kernel::mailer::send(
                                    &app, &settings, &l.to, &l.subject, &l.body,
                                )
                                .await
                            }
                        }
                    })
                }),
            );
        }

        // Превращение события в персональные уведомления — дело этого плагина.
        // Состояние захватываем здесь: так плагин не обращается к глобальной
        // статике процесса и работает со СВОИМ реестром служб.
        let Some(bus) = platform.get::<dyn svod_kernel::events::EventBus>() else {
            return;
        };
        let state = platform.clone();
        bus.set_notifier(Box::new(move |ev, actor| {
            let state = state.clone();
            Box::pin(async move { crate::record::record(&state, ev, actor).await })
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
            // Web Push: ключ для подписки и сама подписка. Ключ отдаём и гостю —
            // он публичный по назначению, а подписка уже требует входа.
            .route("/push/key", get(push::key))
            .route("/push/devices", get(push::devices))
            .route("/push/subscribe", axum::routing::post(push::subscribe))
            .route("/push/unsubscribe", axum::routing::post(push::unsubscribe))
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
