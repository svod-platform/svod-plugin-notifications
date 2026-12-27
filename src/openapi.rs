//! Descriptions of notification routes and DTOs for OpenAPI.
//!
//! Routes and schemas are declared by whoever creates them; the host only combines them. A new
//! project builds the spec from its own plugins without changing shared code.
use utoipa::OpenApi;

#[derive(OpenApi)]
#[openapi(
    // A spec section describes whose routes they are; the host should not need to know the names of
    // other sections.
    tags(
        (name = "notifications", description = "User notifications"),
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

#[cfg(feature = "static-channels")]
#[derive(OpenApi)]
#[openapi(
    paths(
        crate::push::key,
        crate::push::devices,
        crate::push::subscribe,
        crate::push::unsubscribe
    ),
    components(schemas(
        crate::push::PushKey,
        crate::push::DeviceView,
        crate::push::SubscribeRequest,
        crate::push::UnsubscribeRequest,
    ))
)]
pub(crate) struct WebPushApi;
