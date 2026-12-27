//! Deliver notifications by email through the queue and the platform's mail port.
use std::sync::Arc;

use axum::Router;
use svod_kernel::{
    AppState,
    events::Event,
    jobs::{self, JobQueue},
    mailer,
    platform::{Platform, Port},
    plugin::{Plugin, PluginManifest},
    settings_snapshot,
};
use uuid::Uuid;

/// Deliver notifications by email.
pub struct EmailNotificationsPlugin;
svod_kernel::port!(EmailNotificationsPlugin, "EmailNotifications");

#[async_trait::async_trait]
impl Plugin for EmailNotificationsPlugin {
    fn manifest(&self) -> PluginManifest {
        crate::channel_manifest("notifications-email", "Email notifications", &[Self::NAME])
    }

    async fn provide_ports(&self, platform: &mut Platform) -> anyhow::Result<()> {
        platform.provide(Arc::new(Self));
        Ok(())
    }

    fn routes(&self) -> Router<AppState> {
        Router::new()
    }

    fn wire(&self, state: &AppState) {
        if let Some(queue) = state.get::<dyn JobQueue>() {
            let state = Arc::downgrade(state);
            queue.register(
                EMAIL_JOB,
                Arc::new(move |payload| {
                    let state = state.upgrade();
                    Box::pin(async move {
                        let state = state.ok_or_else(|| anyhow::anyhow!("platform stopped"))?;
                        let letter: Letter = serde_json::from_slice(&payload)?;
                        // Settings can change while an email is waiting in the queue.
                        mailer::send_letter(
                            &state,
                            &settings_snapshot::current(&state),
                            &letter.to,
                            &letter.card,
                        )
                        .await
                    })
                }),
            );
        }
    }
}

/// Job type: send one email.
pub(crate) const EMAIL_JOB: &str = "notifications.email";

/// Email queued; mail settings are read at send time.
#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct Letter<C = mailer::Letter> {
    pub to: String,
    pub card: C,
}

fn wants_email(exclude: &[String], ev: &Event, recipient: &str) -> bool {
    !exclude.iter().any(|name| name == recipient)
        || ev.audience_users.iter().any(|u| u == recipient)
}

// The product sets the UI route in NOTIFY_LINK_TEMPLATE.
fn object_link(template: Option<&str>, id: Uuid) -> Option<String> {
    let t = template?.trim();
    (!t.is_empty() && !id.is_nil()).then(|| t.replace("{id}", &id.to_string()))
}

pub(crate) async fn notify(state: &AppState, ev: &Event, recipients: &[String]) {
    let settings = settings_snapshot::current(state);
    if !state
        .get::<dyn mailer::Mailer>()
        .is_some_and(|port| port.configured(&settings))
    {
        return;
    }
    let template = std::env::var("NOTIFY_LINK_TEMPLATE").ok();
    let actor = ev.actor.trim();
    let card = mailer::Letter {
        product: settings.org_name.clone(),
        title: ev.message.clone(),
        lead: if actor.is_empty() {
            String::new()
        } else {
            format!("Action by: {actor}")
        },
        action: object_link(template.as_deref(), ev.object_id)
            .map(|url| ("Open in registry".to_string(), url)),
        footnote: "This is an automated email. Please do not reply. You can find all your notifications under Notifications."
            .into(),
    };
    for recipient in recipients
        .iter()
        .filter(|r| wants_email(&settings.notify_email_exclude, ev, r))
    {
        let Some(to) = svod_kernel::directory::email_of(state, recipient).await else {
            continue;
        };
        let letter = Letter { to, card: &card };
        match serde_json::to_vec(&letter) {
            Ok(payload) => {
                jobs::enqueue(state, EMAIL_JOB, payload, || {
                    mailer::send_letter(state, &settings, &letter.to, &card)
                })
                .await;
            }
            Err(e) => tracing::warn!("failed to prepare email notification: {e}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excluded_user_receives_direct_email_but_not_role_email() {
        let mut ev = Event::admin("test", "code".into(), "actor".into(), "2026-07-26".into());
        let excluded = vec!["salekh".into()];
        assert!(!wants_email(&excluded, &ev, "salekh"));
        assert!(wants_email(&excluded, &ev, "ivanov"));
        ev.audience_users.push("salekh".into());
        assert!(wants_email(&excluded, &ev, "salekh"));
    }

    #[test]
    fn object_link_uses_template() {
        let id = Uuid::from_u128(1);
        let t = Some("https://r.example/objects/{id}");
        assert_eq!(
            object_link(t, id).as_deref(),
            Some("https://r.example/objects/00000000-0000-0000-0000-000000000001")
        );
        assert_eq!(object_link(None, id), None);
        assert_eq!(object_link(Some("  "), id), None);
        assert_eq!(object_link(t, Uuid::nil()), None);
    }
}
