//! Описание поверхности плагина для OpenAPI (фаза 6, шаг 7).
//!
//! Пути и схемы объявляет тот, кто их создаёт, а хост только склеивает: новый
//! проект собирает спеку из своих плагинов, не правя общий код.
use utoipa::OpenApi;

#[derive(OpenApi)]
#[openapi(
    paths(
        crate::list_notifications,
        crate::read_notifications,
        crate::clear_notifications,
    ),
    components(schemas(crate::store::Notification,))
)]
pub struct PluginApi;
