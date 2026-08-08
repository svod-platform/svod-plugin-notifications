//! Описание поверхности плагина для OpenAPI (фаза 6, шаг 7).
//!
//! Пути и схемы объявляет тот, кто их создаёт, а хост только склеивает: новый
//! проект собирает спеку из своих плагинов, не правя общий код.
use utoipa::OpenApi;

#[derive(OpenApi)]
#[openapi(
    // Раздел спеки описывает тот, чьи это маршруты: хост не должен знать
    // названия чужих разделов.
    tags(
        (name = "notifications", description = "Уведомления пользователя"),
    ),
    paths(
        crate::list_notifications,
        crate::read_notifications,
        crate::read_notification,
        crate::clear_notifications,
    ),
    components(schemas(crate::store::Notification,))
)]
pub struct PluginApi;
