# svod-plugin-notifications

Implemented behind the platform port. Kernel compatibility is declared in the manifest
(`PluginManifest`) and checked at startup, not in production.

When building from source, place `svod-kernel` version `0.4` next to this
repository. All application plugins must use the same copy of the kernel.

## Channel Setup

Register `NotificationsPlugin::core()`. It stores notifications, publishes
targeted live events for public events, and adds `/notifications*` routes.
Register `EmailNotificationsPlugin` to send through the `Mailer` port.
For process-based channels, set `default-features = false` and provide
`dyn DeliveryChannels`. The port receives the message and resolved logins,
not broadcast events. Products that use the built-in Web Push and Telegram
clients must keep the `static-channels` feature enabled.

| Plugin | Identifier | Configuration |
| --- | --- | --- |
| `WebPushNotificationsPlugin` | `notifications-web-push` | Keys `VAPID_PUBLIC_KEY` and `VAPID_PRIVATE_KEY`, contact `VAPID_CONTACT`. Adds `/push/*` and their descriptions to OpenAPI. |
| `EmailNotificationsPlugin` | `notifications-email` | Email settings and the application's `Mailer` implementation. `NOTIFY_LINK_TEMPLATE` can add a link to an object. |
| `TelegramNotificationsPlugin` | `notifications-telegram` | Bot token and explicit mapping of SVOD logins to numeric `chat_id` values. Adds no HTTP routes. |

Pass the Telegram plugin a token from the application's secrets and a `BTreeMap<String, i64>`
with verified mappings:

```rust
let telegram = TelegramNotificationsPlugin::new(&bot_token, chat_ids)?;
registry.register(Box::new(NotificationsPlugin::core()));
registry.register(Box::new(telegram));
```

Telegram receives notification text only for selected recipients whose login
is in the mapping table. The user must open a chat with the bot and start it;
for a group chat, the bot needs permission to send messages. Group chat members
can read the notification text—do not map such a chat to a personal login
if that is unacceptable. Email and Telegram use the platform queue if it is
connected; otherwise, they send immediately. If a mapping changes, a job for the old
chat will not be sent.

## Storage

Pass a stable UID and the current login when reading, marking, and clearing:
`list_notifications_for(uid, login)`, `mark_notifications_read_for(uid, login)`,
`mark_notification_read_for(id, uid, login)`, `clear_notifications_for(uid, login)`.
A private notification belongs to the UID, even if its owner changes their login.
Accumulated notifications by role and login remain accessible by login.

If the application implements `NotificationRepo`, add `insert_once(delivery_id,
recipient_uid, notification)`: inserting the notification and delivery key must be
atomic, and clearing notifications must not delete the key. In Postgres, migration
`2026-12-14-000000_notification_deliveries` adds the UID and key table without
overwriting accumulated notifications. In-memory storage is intended for demos and
tests: its keys do not survive a restart.

## Email Queue Upgrade

Before upgrading, stop accepting events that create `notifications.email` and let
old workers process jobs without the `card` field or with `card: null`. In the
Postgres queue, find them as follows:

```sql
SELECT id, attempts, locked_at, last_error
FROM jobs
WHERE CASE WHEN kind = 'notifications.email'
    THEN convert_from(payload, 'UTF8')::jsonb ->> 'card' IS NULL
    ELSE false
END;
```

Resolve permanently failed jobs before switching: check the reason and
retry them with the old worker after fixing the issue. Do not delete jobs for the upgrade.
When no such jobs remain, stop the old workers and start the new
version with `EmailNotificationsPlugin`. The new version reads jobs with a card,
including those created before the upgrade; old workers cannot read the new format.

## License

Licensed under the [Apache License 2.0](LICENSE). See [NOTICE](NOTICE) for attribution.

Applications built on SVOD may optionally include the attribution **Powered by SVOD**.
