//! Persists personal notifications and forwards them to connected channels.
use std::collections::BTreeSet;

use uuid::Uuid;

use crate::{DeliveryChannels, EmailNotificationsPlugin, store::Notification};
#[cfg(feature = "static-channels")]
use crate::{WebPushNotificationsPlugin, telegram::TelegramDelivery};
use svod_kernel::events::Event;

/// Expand event recipients into recipient logins: roles → users (via the user directory) ∪ direct
/// logins, minus the initiator.
async fn resolve_recipients(
    state: &svod_kernel::AppState,
    ev: &Event,
    actor_sub: &str,
) -> Vec<String> {
    let mut set: BTreeSet<String> = BTreeSet::new();
    if !ev.audience_roles.is_empty() {
        for u in svod_kernel::directory::entries_of(state).await {
            if ev.audience_roles.contains(&u.role) {
                set.insert(u.username);
            }
        }
    }
    set.extend(ev.audience_users.iter().cloned());
    set.remove(actor_sub);
    set.into_iter().collect()
}

/// Persists notifications and sends them to recipients. Events with no recipients do not produce
/// notifications.
pub async fn record(state: &svod_kernel::AppState, ev: &Event, actor_sub: &str) {
    let recipients = resolve_recipients(state, ev, actor_sub).await;
    if recipients.is_empty() {
        return;
    }
    let rows: Vec<Notification> = recipients
        .iter()
        .map(|recipient| Notification {
            id: Uuid::new_v4(),
            recipient: recipient.clone(),
            code: ev.code.clone(),
            object_id: ev.object_id,
            message: ev.message.clone(),
            occurred_at: ev.occurred_at.clone(),
            read: false,
            anchor: ev.anchor,
        })
        .collect();
    if let Err(e) = state
        .require::<dyn crate::store::NotificationRepo>()
        .insert_notifications(rows)
        .await
    {
        tracing::warn!("failed to store notifications: {e}");
    }

    // Live channel: the same notification is sent to the bus with its recipient explicitly
    // addressed, so the subscriber learns “you were invited,” not “something changed.” Without
    // this, the listener would have to reread their list on every system change—polling disguised
    // as push.
    let mut live = Event::broadcast(
        "notification",
        ev.object_id,
        ev.code.clone(),
        ev.message.clone(),
        actor_sub.to_string(),
        ev.occurred_at.clone(),
    );
    live.audience_users = recipients.clone();
    live.version_id = ev.version_id;
    live.anchor = ev.anchor;
    svod_kernel::events::publish(state, live);

    deliver(state, ev, &recipients).await;
}

/// Forward an already persisted notification to the resolved recipients only.
pub async fn deliver(state: &svod_kernel::AppState, ev: &Event, recipients: &[String]) {
    if let Some(channels) = state.get::<dyn DeliveryChannels>() {
        channels.notify(state, recipients, &ev.message).await;
    }
    #[cfg(feature = "static-channels")]
    if state.get::<WebPushNotificationsPlugin>().is_some() {
        crate::push::notify_subscribers(state, recipients).await;
    }
    if state.get::<EmailNotificationsPlugin>().is_some() {
        crate::email::notify(state, ev, recipients).await;
    }
    #[cfg(feature = "static-channels")]
    if let Some(telegram) = state.get::<TelegramDelivery>() {
        telegram.notify(state, &ev.message, recipients).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{NotificationsPlugin, email::EMAIL_JOB, store::NotificationRepo};
    #[cfg(feature = "static-channels")]
    use crate::{TelegramNotificationsPlugin, email::Letter};
    #[cfg(feature = "static-channels")]
    use axum::{ServiceExt, body::Body, extract::Request, http::StatusCode, response::Response};
    use diesel_async::AsyncPgConnection;
    #[cfg(feature = "static-channels")]
    use std::convert::Infallible;
    use std::{
        collections::BTreeMap,
        sync::{Arc, Mutex, PoisonError},
    };
    use svod_kernel::{
        AppState,
        directory::{Directory, DirectoryEntry},
        domain::settings::Settings,
        error::{ApiResult, AppError},
        events::{
            EventBus, EventDefinition, EventModule, EventRouter, Notifier, NotifyFuture,
            Publication,
        },
        jobs::{JobHandler, JobQueue},
        mailer::Mailer,
        platform::Platform,
        plugin::PluginRegistry,
        settings_snapshot::SettingsSnapshot,
        storage::Storage,
    };

    /// The installation's user directory is behind the platform seam; provide its implementation
    /// here.
    struct FakeDirectory(Vec<DirectoryEntry>);

    #[async_trait::async_trait]
    impl Directory for FakeDirectory {
        async fn entries(&self) -> Vec<DirectoryEntry> {
            self.0.clone()
        }
    }

    fn person(username: &str, role: &str) -> DirectoryEntry {
        DirectoryEntry {
            uid: username.into(),
            username: username.into(),
            name: username.into(),
            email: Some(format!("{username}@example.org")),
            role: role.into(),
            avatar_url: None,
            timezone: None,
        }
    }

    fn app(people: Vec<DirectoryEntry>) -> svod_kernel::AppState {
        let mut p = svod_kernel::platform::Platform::new();
        p.provide::<dyn Directory>(std::sync::Arc::new(FakeDirectory(people)));
        std::sync::Arc::new(p)
    }

    fn event(roles: &[&str], users: &[&str]) -> Event {
        let mut ev = Event::admin("test", "code".into(), "actor".into(), "2026-07-26".into());
        ev.audience_roles = roles.iter().map(|s| s.to_string()).collect();
        ev.audience_users = users.iter().map(|s| s.to_string()).collect();
        ev
    }

    #[tokio::test]
    async fn roles_expand_to_people_and_actor_is_excluded() {
        let state = app(vec![
            person("admin1", "admin"),
            person("admin2", "admin"),
            person("reader", "reader"),
        ]);

        // Expand a role into users: look up recipients in the installation's user directory.
        let to = resolve_recipients(&state, &event(&["admin"], &[]), "").await;
        assert_eq!(to, vec!["admin1".to_string(), "admin2".to_string()]);

        // The initiator does not receive their own notification; otherwise, everyone sees an echo
        // of their own actions.
        let to = resolve_recipients(&state, &event(&["admin"], &[]), "admin1").await;
        assert_eq!(to, vec!["admin2".to_string()]);
    }

    #[tokio::test]
    async fn direct_addressees_join_roles_without_duplicates() {
        let state = app(vec![person("admin1", "admin"), person("author", "author")]);
        let to = resolve_recipients(&state, &event(&["admin"], &["author", "admin1"]), "").await;
        assert_eq!(
            to,
            vec!["admin1".to_string(), "author".to_string()],
            "combine roles and direct recipients without duplicates"
        );
    }

    #[tokio::test]
    async fn broadcast_event_has_no_personal_addressees() {
        let state = app(vec![person("admin1", "admin")]);
        assert!(
            resolve_recipients(&state, &event(&[], &[]), "")
                .await
                .is_empty(),
            "broadcast event does not generate personal notifications"
        );
    }

    #[derive(Default)]
    struct CaptureBus {
        notifier: Mutex<Option<Notifier>>,
        published: Mutex<Vec<Event>>,
    }

    impl EventBus for CaptureBus {
        fn router(&self) -> &dyn EventRouter {
            self
        }

        fn publish(&self, event: Event) {
            self.published
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(event);
        }

        fn subscribe(&self) -> tokio::sync::broadcast::Receiver<Event> {
            tokio::sync::broadcast::channel(1).1
        }

        fn set_notifier(&self, notifier: Notifier) {
            let previous = self
                .notifier
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .replace(notifier);
            assert!(previous.is_none(), "dispatcher is installed once");
        }

        fn notify<'a>(&'a self, event: &'a Event, actor: &'a str) -> NotifyFuture<'a> {
            let notifier = self.notifier.lock().unwrap_or_else(PoisonError::into_inner);
            match notifier.as_ref() {
                Some(notify) => notify(event, actor),
                None => panic!("dispatcher not connected"),
            }
        }
    }

    #[async_trait::async_trait]
    impl EventRouter for CaptureBus {
        fn declare(&self, _: EventDefinition) {
            unreachable!("this test bus handles only public events");
        }

        fn register(&self, _: Arc<dyn EventModule>) {
            unreachable!("this test bus handles only public events");
        }

        fn definitions(&self, _: &AppState) -> Vec<EventDefinition> {
            Vec::new()
        }

        async fn publish(&self, _: &AppState, _: Publication) -> ApiResult<(Uuid, bool)> {
            Err(AppError::NotConfigured(
                "this test bus handles only public events".into(),
            ))
        }
    }

    #[derive(Default)]
    struct CaptureQueue {
        pending: Mutex<Vec<(String, Vec<u8>)>>,
        handlers: Mutex<BTreeMap<&'static str, JobHandler>>,
    }

    #[async_trait::async_trait]
    impl JobQueue for CaptureQueue {
        async fn enqueue(&self, kind: &str, payload: Vec<u8>) -> ApiResult<()> {
            assert!(
                self.handlers
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .contains_key(kind)
            );
            self.pending
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((kind.into(), payload));
            Ok(())
        }

        async fn enqueue_in_transaction(
            &self,
            _: &mut AsyncPgConnection,
            _: &str,
            _: Vec<u8>,
        ) -> ApiResult<()> {
            Err(AppError::NotConfigured(
                "the capture queue does not support transactions".into(),
            ))
        }

        fn wake_after_commit(&self) {}

        fn register(&self, kind: &'static str, handler: JobHandler) {
            let previous = self
                .handlers
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(kind, handler);
            assert!(previous.is_none(), "duplicate job registration {kind}");
        }
    }

    #[derive(Default)]
    struct CaptureMailer {
        sent: Mutex<Vec<(String, String, String, String)>>,
    }

    svod_kernel::port!(CaptureMailer, "CaptureMailer");

    #[async_trait::async_trait]
    impl Mailer for CaptureMailer {
        async fn send(
            &self,
            settings: &Settings,
            to: &str,
            subject: &str,
            body: &str,
        ) -> anyhow::Result<()> {
            self.sent
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((
                    settings.smtp_from.clone(),
                    to.into(),
                    subject.into(),
                    body.into(),
                ));
            Ok(())
        }
    }

    async fn setup(
        registry: &PluginRegistry,
    ) -> anyhow::Result<(AppState, Arc<CaptureBus>, Arc<CaptureQueue>)> {
        let queue = Arc::new(CaptureQueue::default());
        let bus = Arc::new(CaptureBus::default());
        let mut platform = Platform::new();
        platform.provide(Arc::new(Storage::Memory { seed_demo: false }));
        platform.provide::<dyn EventBus>(bus.clone());
        platform.provide::<dyn JobQueue>(queue.clone());
        let mailer = Arc::new(CaptureMailer::default());
        platform.provide::<dyn Mailer>(mailer.clone());
        platform.provide(mailer);
        platform.provide::<dyn Directory>(Arc::new(FakeDirectory(vec![person("alex", "admin")])));
        platform.provide(Arc::new(SettingsSnapshot::new(Settings {
            email_enabled: true,
            smtp_host: "invalid.example".into(),
            smtp_from: "svod@example.invalid".into(),
            ..Settings::default()
        })));
        registry.provide_ports_all(&mut platform).await?;
        let state = Arc::new(platform);
        registry.wire_all(&state);
        Ok((state, bus, queue))
    }

    #[tokio::test]
    async fn core_stores_and_publishes_in_app_without_disabled_channels() -> anyhow::Result<()> {
        let mut registry = PluginRegistry::new(["notifications-email".into()]);
        registry.register(Box::new(NotificationsPlugin::core()));
        registry.register(Box::new(EmailNotificationsPlugin));
        let (state, bus, queue) = setup(&registry).await?;
        let ev = event(&["admin"], &["alex", "actor"]);
        bus.notify(&ev, "actor").await;

        let repo = state.require::<dyn NotificationRepo>();
        let rows = repo.list_notifications_for("alex", "alex").await?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].code, ev.code);
        assert!(
            repo.list_notifications_for("actor", "actor")
                .await?
                .is_empty()
        );
        let live = bus.published.lock().unwrap_or_else(PoisonError::into_inner);
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].kind, "notification");
        assert_eq!(live[0].audience_users, ["alex"]);
        assert!(
            queue
                .pending
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_empty()
        );
        assert!(
            !queue
                .handlers
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains_key(EMAIL_JOB)
        );
        Ok(())
    }

    #[cfg(feature = "static-channels")]
    #[tokio::test]
    async fn email_and_telegram_enqueue_only_their_own_recipients() -> anyhow::Result<()> {
        let mut registry = PluginRegistry::new([]);
        registry.register(Box::new(NotificationsPlugin::core()));
        registry.register(Box::new(EmailNotificationsPlugin));
        registry.register(Box::new(TelegramNotificationsPlugin::new(
            "123:fake_secret",
            BTreeMap::from([
                ("alex".into(), 800),
                ("actor".into(), 801),
                ("stranger".into(), 802),
            ]),
        )?));
        let (_state, bus, queue) = setup(&registry).await?;
        let mut ev = event(&["admin"], &["alex", "actor", "unmapped"]);
        ev.message = "New version".into();
        bus.notify(&ev, "actor").await;
        bus.notify(&event(&[], &[]), "actor").await;
        let queue = queue.pending.lock().unwrap_or_else(PoisonError::into_inner);
        assert_eq!(queue.len(), 2);
        let letter: Letter = serde_json::from_slice(&queue[0].1)?;
        assert_eq!(queue[0].0, EMAIL_JOB);
        assert_eq!(letter.to, "alex@example.org");
        assert_eq!(letter.card.title, "New version");
        assert_eq!(queue[1].0, "notifications.telegram");
        let telegram: serde_json::Value = serde_json::from_slice(&queue[1].1)?;
        assert_eq!(
            telegram,
            serde_json::json!({"recipient":"alex", "chat_id":800, "text":"New version"})
        );
        assert_eq!(
            bus.published
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .len(),
            1
        );
        Ok(())
    }

    #[tokio::test]
    async fn email_job_requires_a_card_and_uses_current_settings() -> anyhow::Result<()> {
        let mut registry = PluginRegistry::new([]);
        registry.register(Box::new(NotificationsPlugin::core()));
        registry.register(Box::new(EmailNotificationsPlugin));
        let (state, bus, queue) = setup(&registry).await?;
        let mut ev = event(&[], &["alex"]);
        ev.message = "New version".into();
        bus.notify(&ev, "").await;
        let (_, payload) = queue
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop()
            .ok_or_else(|| anyhow::anyhow!("email not queued"))?;
        let handler = queue
            .handlers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(EMAIL_JOB)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("email handling not connected"))?;
        let snapshot = state.require::<SettingsSnapshot>();
        let mut settings = snapshot.get();
        settings.smtp_from = "new-address@example.invalid".into();
        snapshot.set(settings);
        assert!(
            handler(br#"{"to":"alex@example.invalid","subject":"title","body":"text"}"#.to_vec())
                .await
                .is_err()
        );
        handler(payload).await?;
        let mailer = state.require::<CaptureMailer>();
        let sent = mailer.sent.lock().unwrap_or_else(PoisonError::into_inner);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].0, "new-address@example.invalid");
        assert_eq!(sent[0].1, "alex@example.org");
        assert_eq!(sent[0].2, "New version");
        assert!(sent[0].3.contains("Action by: actor"));
        Ok(())
    }

    #[cfg(feature = "static-channels")]
    async fn get_status(
        mut router: impl ServiceExt<Request, Response = Response, Error = Infallible>,
        path: &str,
    ) -> anyhow::Result<StatusCode> {
        let request = axum::http::Request::builder()
            .uri(path)
            .body(Body::empty())?;
        Ok(router.call(request).await?.status())
    }

    #[cfg(feature = "static-channels")]
    #[tokio::test]
    async fn push_http_and_openapi_follow_plugin_selection() -> anyhow::Result<()> {
        for (enable_push, disabled, expected) in [
            (false, false, false),
            (true, true, false),
            (true, false, true),
        ] {
            let mut registry =
                PluginRegistry::new(disabled.then_some("notifications-web-push".into()));
            registry.register(Box::new(NotificationsPlugin::core()));
            if enable_push {
                registry.register(Box::new(WebPushNotificationsPlugin));
            }
            let api = registry.enabled_openapi();
            assert!(api.paths.paths.contains_key("/api/v1/notifications"));
            for path in ["key", "devices", "subscribe", "unsubscribe"] {
                assert_eq!(
                    api.paths
                        .paths
                        .contains_key(&format!("/api/v1/push/{path}")),
                    expected
                );
            }
            let router = registry
                .router()
                .with_state::<()>(Arc::new(Platform::new()));
            assert_eq!(
                get_status(router, "/push/key").await?,
                if expected {
                    StatusCode::OK
                } else {
                    StatusCode::NOT_FOUND
                }
            );
        }
        Ok(())
    }
}
