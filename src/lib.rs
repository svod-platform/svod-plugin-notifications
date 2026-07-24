//! Плагин «Уведомления» — эталонный физический плагин-крейт платформы.
//!
//! Вносит HTTP-маршруты in-app уведомлений (`/notifications*`) и пункт навигации.
//! Материализация уведомлений по событиям жизненного цикла (`record`) живёт в
//! продукте (`api::handlers::notifications`) — она кросс-каттинг (email/адресаты,
//! завязана на auth/настройки/email), а плагин отвечает за чтение/маршруты/тумблер.
use axum::{Json, extract::State, http::StatusCode, routing::get};

use airegistry_kernel::AppState;
use airegistry_kernel::domain::models::Notification;
use airegistry_kernel::error::{ApiResult, AppError};
use airegistry_kernel::plugin::{NavContribution, Plugin, PluginManifest};
use airegistry_kernel::session::CurrentUser;

#[utoipa::path(
    get, path = "/api/v1/notifications", tag = "notifications",
    description = "Уведомления текущего пользователя.",
    responses((status = 200, body = [Notification]), (status = 401))
)]
pub async fn list_notifications(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
) -> ApiResult<Json<Vec<Notification>>> {
    if user.role.is_guest() {
        return Err(AppError::Unauthorized);
    }
    Ok(Json(state.list_notifications(&user.sub).await?))
}

#[utoipa::path(
    post, path = "/api/v1/notifications/read", tag = "notifications",
    description = "Отметить уведомления прочитанными.",
    responses((status = 204), (status = 401))
)]
pub async fn read_notifications(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
) -> ApiResult<StatusCode> {
    if user.role.is_guest() {
        return Err(AppError::Unauthorized);
    }
    state.mark_notifications_read(&user.sub).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    delete, path = "/api/v1/notifications", tag = "notifications",
    description = "Очистить уведомления.",
    responses((status = 204), (status = 401))
)]
pub async fn clear_notifications(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
) -> ApiResult<StatusCode> {
    if user.role.is_guest() {
        return Err(AppError::Unauthorized);
    }
    state.clear_notifications(&user.sub).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Плагин уведомлений.
pub struct NotificationsPlugin;

impl Plugin for NotificationsPlugin {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            id: "notifications",
            name: "Уведомления",
            deps: &[],
            default_enabled: true,
        }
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
