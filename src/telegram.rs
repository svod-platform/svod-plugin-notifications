//! Deliver notifications to explicitly linked chats via the Telegram Bot API.
use std::{
    collections::BTreeMap,
    sync::{Arc, LazyLock},
    time::Duration,
};

use axum::Router;
use serde::{Deserialize, Serialize};
use svod_kernel::{
    AppState,
    jobs::{self, JobQueue},
    platform::{Platform, Port},
    plugin::{Plugin, PluginManifest},
};

const TELEGRAM_JOB: &str = "notifications.telegram";

/// Telegram delivery. The product defines the mapping between logins and chats.
pub struct TelegramNotificationsPlugin(Arc<TelegramDelivery>);

impl TelegramNotificationsPlugin {
    pub fn new(token: &str, chat_ids: BTreeMap<String, i64>) -> anyhow::Result<Self> {
        let endpoint = send_message_endpoint(token)?;
        anyhow::ensure!(
            !chat_ids.is_empty()
                && chat_ids
                    .iter()
                    .all(|(user, id)| !user.trim().is_empty() && *id != 0),
            "Telegram requires a non-empty login mapping and non-zero chat IDs"
        );
        Ok(Self(Arc::new(TelegramDelivery {
            // The host selects the TLS crypto provider at startup, after building plugins.
            client: LazyLock::new(build_client),
            endpoint,
            chat_ids,
        })))
    }
}

#[async_trait::async_trait]
impl Plugin for TelegramNotificationsPlugin {
    fn manifest(&self) -> PluginManifest {
        crate::channel_manifest(
            "notifications-telegram",
            "Telegram notifications",
            &[TelegramDelivery::NAME],
        )
    }

    async fn provide_ports(&self, platform: &mut Platform) -> anyhow::Result<()> {
        platform.provide(self.0.clone());
        Ok(())
    }

    fn routes(&self) -> Router<AppState> {
        Router::new()
    }

    fn wire(&self, state: &AppState) {
        if let Some(queue) = state.get::<dyn JobQueue>() {
            let delivery = self.0.clone();
            queue.register(
                TELEGRAM_JOB,
                Arc::new(move |payload| {
                    let delivery = delivery.clone();
                    Box::pin(async move {
                        let job: TelegramJob = serde_json::from_slice(&payload)?;
                        delivery.deliver(&job).await
                    })
                }),
            );
        }
    }
}

pub(crate) struct TelegramDelivery {
    client: LazyLock<Result<reqwest::Client, reqwest::Error>>,
    endpoint: reqwest::Url,
    chat_ids: BTreeMap<String, i64>,
}
svod_kernel::port!(TelegramDelivery, "TelegramNotifications");

#[derive(Serialize, Deserialize)]
struct TelegramJob {
    recipient: String,
    chat_id: i64,
    text: String,
}

#[derive(Serialize)]
struct SendMessage<'a> {
    chat_id: i64,
    text: &'a str,
}

#[derive(Deserialize)]
struct BotResponse {
    ok: bool,
}

impl TelegramDelivery {
    pub(crate) async fn notify(&self, state: &AppState, message: &str, recipients: &[String]) {
        let text = message_text(message);
        for recipient in recipients {
            let Some(&chat_id) = self.chat_ids.get(recipient) else {
                continue;
            };
            let job = TelegramJob {
                recipient: recipient.clone(),
                chat_id,
                text: text.to_owned(),
            };
            match serde_json::to_vec(&job) {
                Ok(payload) => {
                    jobs::enqueue(state, TELEGRAM_JOB, payload, || self.deliver(&job)).await
                }
                Err(_) => tracing::warn!("failed to prepare Telegram notification"),
            }
        }
    }

    async fn deliver(&self, job: &TelegramJob) -> anyhow::Result<()> {
        // After a chat is relinked, the old job must not be sent to either chat.
        if self.chat_ids.get(&job.recipient) != Some(&job.chat_id) {
            return Ok(());
        }
        let client = self
            .client
            .as_ref()
            .map_err(|_| anyhow::anyhow!("failed to create HTTP client for Telegram"))?;
        let body = SendMessage {
            chat_id: job.chat_id,
            text: &job.text,
        };
        // The URL contains a token: do not expose reqwest errors or the response body.
        let response = client
            .post(self.endpoint.clone())
            .json(&body)
            .send()
            .await
            .map_err(|_| anyhow::anyhow!("failed to send request to Telegram Bot API"))?;
        let status = response.status();
        anyhow::ensure!(
            status.is_success(),
            "Telegram Bot API returned HTTP {status}"
        );
        let response: BotResponse = response
            .json()
            .await
            .map_err(|_| anyhow::anyhow!("failed to read Telegram Bot API response"))?;
        anyhow::ensure!(response.ok, "Telegram Bot API rejected the message");
        Ok(())
    }
}

fn build_client() -> Result<reqwest::Client, reqwest::Error> {
    crate::http_client()
        .https_only(true)
        .http1_only()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
}

fn send_message_endpoint(token: &str) -> anyhow::Result<reqwest::Url> {
    let token = token.trim();
    let valid = token.split_once(':').is_some_and(|(id, secret)| {
        !id.is_empty()
            && id.bytes().all(|b| b.is_ascii_digit())
            && !secret.is_empty()
            && secret
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    });
    anyhow::ensure!(valid, "invalid Telegram bot token format");
    reqwest::Url::parse(&format!("https://api.telegram.org/bot{token}/sendMessage"))
        .map_err(|_| anyhow::anyhow!("failed to build Telegram Bot API URL"))
}

fn message_text(message: &str) -> &str {
    let message = message.trim();
    if message.is_empty() {
        return "New notification in SVOD";
    }
    let mut units = 0;
    for (index, ch) in message.char_indices() {
        units += ch.len_utf16();
        if units > 4096 {
            return &message[..index];
        }
    }
    message
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_stays_on_bot_api_and_invalid_token_is_not_disclosed() -> anyhow::Result<()> {
        let endpoint = send_message_endpoint("123:fake_secret-test")?;
        assert_eq!(endpoint.scheme(), "https");
        assert_eq!(endpoint.host_str(), Some("api.telegram.org"));
        assert_eq!(endpoint.path(), "/bot123:fake_secret-test/sendMessage");
        let token = "123:fake_secret/../";
        let Err(error) = send_message_endpoint(token) else {
            anyhow::bail!("token with path separators was accepted");
        };
        assert!(!format!("{error:?}").contains("fake_secret"));
        Ok(())
    }

    #[test]
    fn telegram_text_is_nonempty_and_preserves_unicode_at_the_limit() {
        let long = format!("{}x", "🧪".repeat(2048));
        let text = message_text(&long);
        assert_eq!(text.encode_utf16().count(), 4096);
        assert!(text.ends_with('🧪'));
        assert_eq!(message_text(" \n "), "New notification in SVOD");
    }
}
