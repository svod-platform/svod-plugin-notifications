# SVOD Notifications

An embedded notification inbox and optional delivery channels for applications built on [SVOD](https://github.com/svod-platform). Store notification history, mark messages as read, and deliver targeted notifications through live updates, email, Web Push or Telegram.

The application decides who receives a notification and which channels it enables. The core inbox does not need external channels or a Redis server.

## Features

- PostgreSQL storage, or an in-memory repository for single-process development.
- Notification history and read/clear operations for the current authenticated user.
- Optional Event Bus integration for recipient-addressed live events and notification materialization.
- Role-based or direct recipient expansion for public product events.
- Stable UID addressing for private notifications, with atomic delivery-key deduplication.
- Separate, optional delivery plugins instead of hard-coding transports into products.

## Getting started

Install current stable Rust and the PostgreSQL development library (`libpq-dev` on Debian/Ubuntu). SVOD crates are checked out as siblings, using compatible revisions of the same kernel 0.4. This library is built from GitHub source.

```sh
mkdir svod && cd svod
for repo in svod-kernel svod-tracing svod-plugin-notifications; do
  git clone "https://github.com/svod-platform/${repo}.git"
done
cd svod-plugin-notifications
cargo test --all
```

Add the local dependency (adjust the path for your application layout):

```toml
svod-plugin-notifications = { path = "../svod-plugin-notifications", default-features = false }
```

Add the core plugin to the host product:

```rust
registry.register(Box::new(svod_plugin_notifications::NotificationsPlugin::core()));
```

It provides `NotificationRepo` and an authorship handler, and owns its migrations. Provide host storage and an authenticated session layer for HTTP use. Enable the default `static-channels` feature if using the built-in Web Push or Telegram clients.

## Components and API

| Plugin | ID | Purpose |
| --- | --- | --- |
| `NotificationsPlugin::core()` | `notifications` | In-app history, read/clear and optional live event materialization. |
| `EmailNotificationsPlugin` | `notifications-email` | Send via the application's `Mailer` port. |
| `WebPushNotificationsPlugin` | `notifications-web-push` | Manage browser subscriptions and issue empty push wake-ups. |
| `TelegramNotificationsPlugin` | `notifications-telegram` | Deliver to explicitly mapped Telegram chats. |

The default host mounts the inbox at `/api/v1/notifications` with GET/DELETE, POST `/api/v1/notifications/read` and POST `/api/v1/notifications/{id}/read`. The Web Push plugin adds `/api/v1/push/*` endpoints. OpenAPI contributions are included by the host.

## Documentation

- [Integration and delivery guide](docs/guide.md): create notifications, connect each channel, configure clients and operate the inbox.
- [Email queue upgrade](docs/email-queue-upgrade.md): required migration procedure for older queued email jobs.
- [Personal event subscriptions](https://github.com/svod-platform/svod-plugin-event-notifications) and [authenticated live streaming](https://github.com/svod-platform/svod-plugin-sse) are separate plugins.

See the [SVOD workspace setup and dependency map](https://github.com/svod-platform/.github/blob/main/docs/workspace.md) for the full source checkout.

## License

Licensed under the [Apache License 2.0](LICENSE). See [NOTICE](NOTICE) for attribution.

Applications built on SVOD may optionally include the attribution **Powered by SVOD**.
