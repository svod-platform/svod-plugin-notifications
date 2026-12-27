# Notifications integration guide

[Back to README](../README.md)

## Choose the storage and delivery model

```mermaid
flowchart LR
    E[Addressed product event] --> R[Resolve logins and exclude initiator]
    R --> N[NotificationRepo]
    R --> B[Targeted live notification]
    R --> C[Selected delivery channels]
    P[Private publication subscriber] --> I[insert_once by publication and UID]
    I --> N
    N --> H[Authenticated inbox API]
    B --> SSE[Optional SSE plugin]
    C --> W[Web Push wake-up]
    C --> M[Mailer]
    C --> T[Telegram]
    C --> X[Product-defined DeliveryChannels]
```

The notifications core uses the kernel's `Storage` handle. With `Storage::Postgres`, records and delivery keys persist across restarts. With `Storage::Memory`, they are process-local and lost on restart. Use PostgreSQL for production. The notifications plugin can function without Event Bus, but live signals and the Event Bus materializer require an Event Bus provider.

For product builds, register the core and only the delivery plugins that are needed:

```rust
use svod_kernel::plugin::PluginRegistry;
use svod_plugin_notifications::{NotificationsPlugin, EmailNotificationsPlugin};

fn register_inbox(registry: &mut PluginRegistry) {
    registry.register(Box::new(NotificationsPlugin::core()));
    registry.register(Box::new(EmailNotificationsPlugin));
}
```

Add an implementation of the kernel `Mailer` port if using email (see [Mailer contract](https://github.com/svod-platform/svod-kernel/blob/main/src/mailer.rs)). You do not need to register email if the product is in-app only. The optional channels depend on the core plugin; they are not independent notification stores.

## Create notifications

For public product lifecycle events, use the kernel's optional notification hook with Event Bus and the core notification plugin installed:

```rust
use svod_kernel::{AppState, datetime::now_str, events::{self, Event}};
use uuid::Uuid;

async fn notify_reviewer(state: &AppState, reviewer_login: String, actor_login: &str) {
    let mut event = Event::broadcast(
        "review.assigned",
        Uuid::nil(),
        "review-request".into(),
        "A review has been assigned to you".into(),
        actor_login.into(),
        now_str(),
    );
    event.audience_users = vec![reviewer_login];
    events::notify(state, &event, actor_login).await;
}
```

Set `audience_users` (logins) and/or `audience_roles`. Roles expand through the Directory port; direct recipients are unioned without duplicates and the initiator is removed. A broadcast with no addressed recipients creates no personal notifications. A notification can include an object UUID and optional anchor for linking to a domain object. With SSE, object-level updates are subject to product-provided object access checks.

Public product-event notification materialization is best effort. Storage errors are logged, and external channel operations do not roll back an already completed product action. The application must enforce recipient permissions and select safe, scoped message text before calling the hook.

Private event deliveries should instead use the `NotificationRepo::insert_once(delivery_id, recipient_uid, notification)` contract. The event-notifications plugin implements this pattern, rechecking subscription rights and current identity before storing an inbox notice. It deduplicates by delivery ID and UID even if the inbox is cleared. Channels and live signals are invoked separately from the durable insertion; they do not have an exactly-once delivery guarantee.

For custom repository implementations, keep insertion of the private notice and deduplication key atomic. Do not remove the key when clearing the user's inbox. Carry both stable UID and current login for the `*_for` methods.

## Inbox HTTP API

In the default SVOD host, authenticated clients can use:

| Method | Path | Successful response |
| --- | --- | --- |
| GET | `/api/v1/notifications` | 200, JSON array (most recent first; PostgreSQL query limits to 50). |
| POST | `/api/v1/notifications/read` | 204, mark the user's notifications read. |
| POST | `/api/v1/notifications/{id}/read` | 204, mark one notification read. |
| DELETE | `/api/v1/notifications` | 204, clear the user's inbox. |

Example request using a host-approved bearer credential:

```sh
curl "${BASE_URL}/api/v1/notifications" -H "Authorization: Bearer ${API_TOKEN}"
```

Cookie-based modifying requests must include the host-configured CSRF token (defaults: `X-CSRF-Token` header and `svod_csrf` cookie).

Example inbox item (illustrative IDs):

```json
{
  "id": "00000000-0000-4000-8000-000000000001",
  "code": "review-request",
  "objectId": "00000000-0000-0000-0000-000000000000",
  "message": "A review has been assigned to you",
  "occurredAt": "2026-01-01T10:00:00Z",
  "read": false
}
```

An `anchor` UUID appears when supplied. The recipient login is not serialized. Private notices are selected by stable UID even after a login change; older login-addressed notices remain accessible through the current login. The core's authorship hook supports moving historical login-addressed notifications when a user changes login.

## Configure channels

### Email

Register `EmailNotificationsPlugin`. The product needs a configured `Mailer` implementation, email addresses from the Directory port, and settings. The default `Mailer::configured` checks that `email_enabled` is true and `smtp_host` and `smtp_from` are nonblank. The `Settings` contract also includes `smtp_port`, `smtp_security`, `smtp_username` and `smtp_password`; use your selected mailer's secure configuration mechanism instead of committing credentials.

Optional controls:

- `NOTIFY_LINK_TEMPLATE` environment variable: object link template, e.g. `https://app.example.org/items/{id}`; the link is omitted for a nil object UUID or blank template.
- `notify_email_exclude` setting: exclude recipients from role-addressed email; a directly addressed recipient still receives email.

The email job kind is `notifications.email`. When JobQueue is provided, delivery is queued; otherwise the kernel helper executes delivery inline. Settings are read again when the queued email is processed. Upgrade existing queued jobs following the [email queue upgrade guide](email-queue-upgrade.md).

### Web Push

Keep the default `static-channels` feature enabled. Register `WebPushNotificationsPlugin` in addition to the core.

| Environment variable | Purpose |
| --- | --- |
| `VAPID_PUBLIC_KEY` | Browser-visible base64url uncompressed P-256 public key. |
| `VAPID_PRIVATE_KEY` | PKCS#8 private PEM, literal escaped newline PEM, or base64 of the PEM file. |
| `VAPID_CONTACT` | Contact URI for the sender identity. Set a real operational contact; the fallback is `mailto:admin@localhost`. |

For a new deployment, generate a fresh pair once, outside your repository and with restricted file permissions:

```sh
umask 077
openssl ecparam -name prime256v1 -genkey -noout \
  | openssl pkcs8 -topk8 -nocrypt -out vapid.pem
openssl ec -in vapid.pem -pubout -outform DER | tail -c 65 | base64 | tr '+/' '-_' | tr -d '=\n'
```

Store the PEM in the deployment secret manager; the second command emits the public key. Keep the pair stable or coordinate browser resubscription when rotating it.

The plugin provides the following routes:

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/api/v1/push/key` | Obtain `publicKey`; empty means the public key is not configured. |
| GET | `/api/v1/push/devices` | The current user's device list, containing the service origin and endpoint tail, not full endpoints. |
| POST | `/api/v1/push/subscribe` | Save the browser subscription (`endpoint`, optional `p256dh`, `auth`). |
| POST | `/api/v1/push/unsubscribe` | Remove a subscription by endpoint. |

A push has an empty body: a service worker written by the product must fetch the inbox over the authenticated API to display details. If it cannot authenticate, show a generic notification instead. The push provider receives no notification text. Expired endpoints (HTTP 404 or 410) are removed on delivery.

Keep full subscription endpoints and VAPID private keys secret. As an operator, control outgoing network access for browser push delivery, limit it to intended push services, and verify device registration lifecycle and ownership for your product. Push delivery is best effort and may fail even when the inbox works.

### Telegram

Keep `static-channels` enabled. Register a `TelegramNotificationsPlugin` created with a bot token provided by the application's secret configuration and a verified mapping of SVOD logins to numeric Telegram chat IDs.

```rust
use std::collections::BTreeMap;
use svod_kernel::plugin::PluginRegistry;
use svod_plugin_notifications::TelegramNotificationsPlugin;

fn register_telegram(
    registry: &mut PluginRegistry,
    bot_token: &str,
    chat_ids: BTreeMap<String, i64>,
) -> anyhow::Result<()> {
    registry.register(Box::new(TelegramNotificationsPlugin::new(bot_token, chat_ids)?));
    Ok(())
}
```

The mapping must be nonempty with nonblank logins and nonzero chat IDs. Users need to start their chat with the bot; in a group, the bot needs permission to send. Group members can read notification text, so never map a private login to a shared chat without an explicit decision about visibility.

There is no Telegram HTTP route. The `notifications.telegram` job uses the queue when available or sends inline otherwise. Re-linking a login prevents a queued job for the old chat from being sent. Text is plain (trimmed and bounded to 4096 UTF-16 code units); a blank message gets a generic fallback.

### Product-managed outbound channels

Use the dependency with `default-features = false` to leave out built-in Web Push and Telegram libraries. Implement and provide an `Arc<dyn DeliveryChannels>` from a product plugin. Its method receives the application state, the already-resolved recipient logins and message:

```rust
use svod_kernel::AppState;
use svod_plugin_notifications::DeliveryChannels;

struct ProductChannels;

#[async_trait::async_trait]
impl DeliveryChannels for ProductChannels {
    async fn notify(&self, _state: &AppState, recipients: &[String], message: &str) {
        // Send only to the verified channels for these recipients.
        // Do not broadcast or log private notification text.
        let _ = (recipients, message);
    }
}
```

Install it via `platform.provide::<dyn DeliveryChannels>(Arc::new(ProductChannels))` during your plugin's `provide_ports`. The sample is an interface skeleton; add the product's transport, authorization and error handling there. Email is independent of the `static-channels` feature.

## Data ownership and migrations

The plugin owns the `notifications` and `push_subscriptions` tables. A baseline migration recognizes an existing `notifications` table, while subsequent migrations add anchors, browser subscriptions, and stable UID delivery tracking. The `2026-12-14-000000_notification_deliveries` migration creates `notification_deliveries` and adds `recipient_uid` without rewriting accumulated notices.

Use host-managed migrations, including on an existing database; plan the [email queue upgrade](email-queue-upgrade.md) if upgrading an installation with old email jobs.

## Development

From this crate with its source dependencies in sibling directories:

```sh
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all
cargo test --no-default-features
```

Test both feature sets when changing the channel boundary. Unit tests cover recipient resolution, UID-based deduplication, email formatting and queue integration, and (with static channels) VAPID signatures and Telegram request construction. They are not a live mail, browser vendor or Telegram delivery test.

Source references: [core](../src/lib.rs), [storage port](../src/store.rs), [store implementations](../src/pg.rs), [recipient handling](../src/record.rs), [migrations](../src/schema_sql.rs), [email](../src/email.rs), [Web Push](../src/push.rs), [Telegram](../src/telegram.rs).
