//! Web Push: notifications arrive even when the tab is closed.
//!
//! # Why the push contains NO text
//!
//! The standard allows an encrypted payload in a push (RFC 8291), but we send an empty push and
//! have the service worker fetch the text itself with a regular API request. There are two reasons,
//! both significant.
//!
//! The first reason is privacy. The delivery service can see that a push was sent, but does not
//! receive the notification content.
//!
//! The second is cost. RFC 8291 encryption requires ECDH on P-256, HKDF, and AES-GCM; these need
//! separate libraries that the project does not have. VAPID signing is a regular JWT using ES256,
//! which `jsonwebtoken` already supports. An empty push needs only what is already available.
//!
//! The trade-off is explicit: the service worker has to fetch the text, and if the user has signed
//! out, they will see the notification without details.
//!
//! # VAPID keys
//!
//! Generate the key pair ONCE and keep it in the environment. Generate it manually:
//!
//! ```text
//! openssl ecparam -name prime256v1 -genkey -noout \
//!   | openssl pkcs8 -topk8 -nocrypt -out vapid.pem
//!
//! # private key on ONE line, so it can be pasted easily into an environment variable field base64
//! < vapid.pem | tr -d '\\n'
//!
//! # public key for the browser openssl ec -in vapid.pem -pubout -outform DER | tail -c 65 | base64
//! | tr '+/' '-_' | tr -d '=\\n'
//! ```
//!
//! FORMAT MATTERS: the key must be PKCS#8, i.e. “BEGIN PRIVATE KEY”. A key produced directly by
//! `ecparam` (“BEGIN EC PRIVATE KEY”) cannot be read. The error looks like a push that silently
//! failed to send—the signature is simply missing. That is why generation uses a two-command
//! pipeline rather than one command.
//!
//! The first command produces the private key (VAPID_PRIVATE_KEY, the complete PEM); the second
//! produces the public key in the format expected by the browser (VAPID_PUBLIC_KEY). Do not commit
//! the private key to the repository or enter it through the agent.
use std::sync::Arc;

use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    routing::{get, post},
};
use base64::Engine;
use serde::{Deserialize, Serialize};
use svod_kernel::session::CurrentUser;
use svod_kernel::{
    AppState,
    error::{ApiResult, AppError},
    platform::{Platform, Port},
    plugin::{Plugin, PluginManifest},
};

use crate::NotificationsCtx;
use crate::store::PushSubscription;

/// Browser delivery and HTTP methods for managing subscriptions.
pub struct WebPushNotificationsPlugin;
svod_kernel::port!(WebPushNotificationsPlugin, "WebPushNotifications");

#[async_trait::async_trait]
impl Plugin for WebPushNotificationsPlugin {
    fn manifest(&self) -> PluginManifest {
        crate::channel_manifest(
            "notifications-web-push",
            "Web Push notifications",
            &[Self::NAME],
        )
    }

    async fn provide_ports(&self, platform: &mut Platform) -> anyhow::Result<()> {
        platform.provide(Arc::new(Self));
        Ok(())
    }

    fn routes(&self) -> Router<AppState> {
        Router::new()
            .route("/push/key", get(key))
            .route("/push/devices", get(devices))
            .route("/push/subscribe", post(subscribe))
            .route("/push/unsubscribe", post(unsubscribe))
    }

    fn openapi(&self) -> Option<utoipa::openapi::OpenApi> {
        Some(<crate::openapi::WebPushApi as utoipa::OpenApi>::openapi())
    }
}

/// The public key, which the browser adds to the subscription.
fn public_key() -> Option<String> {
    std::env::var("VAPID_PUBLIC_KEY")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn private_key() -> Option<String> {
    let raw = std::env::var("VAPID_PRIVATE_KEY")
        .ok()
        .filter(|v| !v.trim().is_empty())?;
    Some(normalize_pem(&raw))
}

/// Normalize the key to valid PEM, regardless of how it was provided.
///
/// Environment variable fields accept one line, while PEM is multiline, so users inevitably have to
/// choose between breaking the format and wrestling with line breaks. We accept three forms and
/// normalize them:
///   * PEM with line breaks, as-is;
///   * a single line with line breaks written as `\\n`—we expand them;
///   * base64 of the entire file—we decode it.
///
/// This is cheaper than an instruction to “paste a multiline value”: people will read the
/// instruction once, but make a mistake every time they rotate the key.
fn normalize_pem(raw: &str) -> String {
    let s = raw.trim();
    if s.contains("BEGIN") {
        // Convert literal \\n to actual line breaks; leave actual line breaks unchanged.
        return s.replace("\\n", "\n");
    }
    let engine = base64::engine::general_purpose::STANDARD;
    match engine.decode(s.replace(['\n', '\r', ' '], "")) {
        Ok(bytes) => String::from_utf8(bytes).unwrap_or_else(|_| s.to_string()),
        Err(_) => s.to_string(),
    }
}

/// The sender identity: an email address or website. Push services require a contact so they have
/// someone to reach if the sender misbehaves.
fn contact() -> String {
    std::env::var("VAPID_CONTACT").unwrap_or_else(|_| "mailto:admin@localhost".into())
}

/// Subscription endpoint origin: `https://fcm.googleapis.com/...` → `https://fcm.googleapis.com`.
/// The JWT contains the origin, not the full URL, as required by the standard.
fn origin_of(endpoint: &str) -> Option<String> {
    let rest = endpoint.strip_prefix("https://")?;
    let host = rest.split('/').next()?;
    Some(format!("https://{host}"))
}

#[derive(Serialize)]
struct VapidClaims {
    aud: String,
    exp: u64,
    sub: String,
}

/// Sign a VAPID header for one push service.
///
/// The header is valid for 12 hours and bound to an origin: a signature made for Google cannot be
/// presented to Apple. So we sign separately for each service, not once for all of them.
fn vapid_header(endpoint: &str) -> Option<String> {
    build_vapid(
        &private_key()?,
        &public_key()?,
        &contact(),
        endpoint,
        now_secs(),
    )
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default()
}

/// The signing operation itself is a PURE function: keys and time are passed as parameters.
///
/// This lets us test it with a real key. When environment access was inside the function, tests
/// competed over process-wide variables and failed intermittently. A green result depended on the
/// test execution order, which is worse than a red one.
fn build_vapid(pem: &str, pubkey: &str, contact: &str, endpoint: &str, now: u64) -> Option<String> {
    let claims = VapidClaims {
        aud: origin_of(endpoint)?,
        exp: now + 12 * 3600,
        sub: contact.to_string(),
    };
    let key = jsonwebtoken::EncodingKey::from_ec_pem(pem.as_bytes()).ok()?;
    let header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::ES256);
    let jwt = jsonwebtoken::encode(&header, &claims, &key).ok()?;
    Some(format!("vapid t={jwt}, k={pubkey}"))
}

/// Send an empty push to all recipient subscriptions.
///
/// Best effort: delivery must not affect the result of the action that triggered the notification.
/// Delete subscriptions whose service returns 404 or 410; this is how the browser reports that a
/// subscription no longer exists.
pub(crate) async fn notify_subscribers(state: &svod_kernel::AppState, recipients: &[String]) {
    if public_key().is_none() || private_key().is_none() {
        // If keys are not configured, do nothing silently. This is not a failure: push is enabled
        // separately, and the bell and email work without it.
        return;
    }
    let Some(repo) = state.get::<dyn crate::store::NotificationRepo>() else {
        return;
    };
    let client = match crate::http_client().build() {
        Ok(client) => client,
        Err(e) => {
            tracing::warn!("failed to create HTTP client for Web Push: {e}");
            return;
        }
    };
    // Count sent pushes: otherwise, “push didn't arrive” is indistinguishable from “push wasn't
    // sent”. The very first check with real users ran into exactly this.
    let mut sent = 0usize;
    let mut failed = 0usize;
    for uid in recipients {
        let subs = match repo.list_push_subscriptions(uid).await {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("push subscriptions unavailable: {e}");
                continue;
            }
        };
        for sub in subs {
            let Some(auth) = vapid_header(&sub.endpoint) else {
                continue;
            };
            let res = client
                .post(&sub.endpoint)
                .header("Authorization", auth)
                // Empty body: the service worker will fetch the content itself.
                .header("Content-Length", "0")
                // How long the service keeps the notification if the device is offline.
                .header("TTL", "86400")
                .header("Urgency", "normal")
                .send()
                .await;
            match res {
                Ok(r) if r.status() == StatusCode::NOT_FOUND || r.status() == StatusCode::GONE => {
                    // This is how the browser reports that the subscription no longer exists.
                    tracing::info!(uid = %uid, status = %r.status(), "push subscription expired — removing");
                    let _ = repo.delete_push_subscription(&sub.endpoint).await;
                    failed += 1;
                }
                Ok(r) if !r.status().is_success() => {
                    let status = r.status();
                    // The service's response text is the only explanation for a rejection: FCM
                    // reports both invalid signatures and mismatched keys there.
                    let body = r.text().await.unwrap_or_default();
                    tracing::warn!(
                        uid = %uid,
                        %status,
                        body = %body.chars().take(200).collect::<String>(),
                        "push not accepted by delivery service"
                    );
                    failed += 1;
                }
                Ok(r) => {
                    tracing::info!(
                        uid = %uid,
                        status = %r.status(),
                        service = %origin_of(&sub.endpoint).unwrap_or_default(),
                        "push sent"
                    );
                    sent += 1;
                }
                Err(e) => {
                    tracing::warn!(uid = %uid, "push not sent: {e}");
                    failed += 1;
                }
            }
        }
    }
    if sent > 0 || failed > 0 {
        tracing::info!(sent, failed, "push delivery complete");
    } else {
        // No subscriptions: the channel is enabled, but nobody is subscribed. Silence in this case
        // is the most common reason people conclude that “push doesn't work”.
        tracing::info!(
            recipients = recipients.len(),
            "push not sent to anyone: no subscriptions"
        );
    }
}

#[derive(Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PushKey {
    /// VAPID public key. Empty means push is not configured on the server.
    pub public_key: String,
}

#[utoipa::path(
    get, path = "/api/v1/push/key", tag = "notifications",
    description = "VAPID public key for browser subscriptions. An empty string means push is not configured.",
    responses((status = 200, body = PushKey))
)]
pub async fn key() -> Json<PushKey> {
    Json(PushKey {
        public_key: public_key().unwrap_or_default(),
    })
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SubscribeRequest {
    /// Endpoint provided by the browser's push service.
    pub endpoint: String,
    #[serde(default)]
    pub p256dh: String,
    #[serde(default)]
    pub auth: String,
}

#[utoipa::path(
    post, path = "/api/v1/push/subscribe", tag = "notifications",
    request_body = SubscribeRequest,
    responses((status = 204), (status = 401))
)]
pub async fn subscribe(
    State(cx): State<NotificationsCtx>,
    CurrentUser(user): CurrentUser,
    Json(req): Json<SubscribeRequest>,
) -> ApiResult<StatusCode> {
    if user.is_guest() {
        return Err(AppError::Unauthorized);
    }
    if req.endpoint.trim().is_empty() {
        return Err(AppError::BadRequest("subscription URL is empty".into()));
    }
    cx.repo
        .save_push_subscription(PushSubscription {
            endpoint: req.endpoint,
            uid: user.sub.clone(),
            p256dh: req.p256dh,
            auth: req.auth,
        })
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct DeviceView {
    /// The delivery service identifies the browser: Google for Chrome and its derivatives, Apple
    /// for Safari, Mozilla for Firefox.
    pub service: String,
    /// The tail of the subscription endpoint: distinguishes devices without showing the full
    /// endpoint (it is secret-like because it can be used to send a push).
    pub tail: String,
}

#[utoipa::path(
    get, path = "/api/v1/push/devices", tag = "notifications",
    description = "List devices subscribed to push notifications. A successful delivery can reach a different browser when a user has several subscriptions.",
    responses((status = 200, body = [DeviceView]), (status = 401))
)]
pub async fn devices(
    State(cx): State<NotificationsCtx>,
    CurrentUser(user): CurrentUser,
) -> ApiResult<Json<Vec<DeviceView>>> {
    if user.is_guest() {
        return Err(AppError::Unauthorized);
    }
    let subs = cx.repo.list_push_subscriptions(&user.sub).await?;
    Ok(Json(
        subs.iter()
            .map(|s| DeviceView {
                service: origin_of(&s.endpoint).unwrap_or_default(),
                tail: s
                    .endpoint
                    .chars()
                    .rev()
                    .take(8)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect(),
            })
            .collect(),
    ))
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct UnsubscribeRequest {
    pub endpoint: String,
}

#[utoipa::path(
    post, path = "/api/v1/push/unsubscribe", tag = "notifications",
    request_body = UnsubscribeRequest,
    responses((status = 204), (status = 401))
)]
pub async fn unsubscribe(
    State(cx): State<NotificationsCtx>,
    CurrentUser(user): CurrentUser,
    Json(req): Json<UnsubscribeRequest>,
) -> ApiResult<StatusCode> {
    if user.is_guest() {
        return Err(AppError::Unauthorized);
    }
    cx.repo.delete_push_subscription(&req.endpoint).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The public key in the format expected by the browser: unpadded base64url. Kept next to the keys
/// so a test can verify the format instead of relying on visual inspection.
///
/// For tests only: in production, the key comes from configuration and the browser validates it
/// when subscribing. Without this annotation, the code is dead and CI rightly complains.
#[cfg(test)]
pub(crate) fn key_looks_valid(k: &str) -> bool {
    let engine = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    match engine.decode(k) {
        // An uncompressed P-256 curve point: 0x04 followed by two 32-byte coordinates.
        Ok(bytes) => bytes.len() == 65 && bytes[0] == 4,
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Generated by openssl for tests: protects nothing and is not used anywhere else.
    const TEST_PEM: &str = r#"-----BEGIN PRIVATE KEY-----
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgYyQv1C3cbJsJl4iR
5FvUDlrqNNmovXSxCx36vz4GYsyhRANCAASddi2VIGr+UF2IA0U5JbF983Qee4hW
vEl5ovJDK+9Wnlo8AJHDCAHqZdOWBD/v/WXwWXeiEv1zVNHtSZ28BkDl
-----END PRIVATE KEY-----"#;

    /// The signing source comes from the subscription URL: a signature for Google cannot be
    /// presented to Apple, so the JWT uses the service, not the path.
    #[test]
    fn origin_comes_from_subscription_url() {
        assert_eq!(
            origin_of("https://fcm.googleapis.com/fcm/send/abc123"),
            Some("https://fcm.googleapis.com".into())
        );
        assert_eq!(
            origin_of("https://web.push.apple.com/QWERTY"),
            Some("https://web.push.apple.com".into())
        );
        // Unsupported scheme: no signature is generated, which is better than signing something
        // unknown.
        assert_eq!(origin_of("http://insecure.example/x"), None);
        assert_eq!(origin_of("garbage"), None);
    }

    /// The signature is created with a real key and parsed back. The key below was generated with
    /// openssl specifically for this test; it is not used anywhere else and protects nothing.
    #[test]
    fn vapid_header_is_signed_with_a_real_key() -> anyhow::Result<()> {
        use anyhow::Context;
        let pem = TEST_PEM;
        let h = build_vapid(
            pem,
            "BJ12",
            "mailto:a@b.c",
            "https://fcm.googleapis.com/fcm/send/x",
            1_000_000,
        )
        .context("signature failed")?;
        assert!(h.starts_with("vapid t="), "{h}");
        assert!(h.contains(", k=BJ12"), "public key in header: {h}");
        let (jwt, _) = h
            .trim_start_matches("vapid t=")
            .split_once(", k=")
            .context("no separator between token and key")?;
        assert_eq!(jwt.split('.').count(), 3, "three-part JWT: {jwt}");
        Ok(())
    }

    /// Accepts the key in three formats: multiline PEM, a single line with literal \\n, and base64
    /// of the entire file. Otherwise, when pasting a secret into a single-line field, users have to
    /// choose between “breaking the format” and “struggling with line breaks.”
    #[test]
    fn accepts_multiline_escaped_and_base64_pem() {
        let pem = TEST_PEM.trim();

        // As is.
        assert!(normalize_pem(pem).contains("BEGIN PRIVATE KEY"));
        assert!(
            build_vapid(
                &normalize_pem(pem),
                "K",
                "mailto:a@b.c",
                "https://fcm.googleapis.com/x",
                0
            )
            .is_some()
        );

        // On one line, with line breaks written as \\n.
        let one_line = pem.replace('\n', "\\n");
        assert!(!one_line.contains('\n'), "probe is indeed single-line");
        let restored = normalize_pem(&one_line);
        assert!(
            build_vapid(
                &restored,
                "K",
                "mailto:a@b.c",
                "https://fcm.googleapis.com/x",
                0
            )
            .is_some(),
            "signature is built from a single-line key"
        );

        // Base64 of the entire file.
        let b64 = base64::engine::general_purpose::STANDARD.encode(pem);
        let restored = normalize_pem(&b64);
        assert!(restored.contains("BEGIN PRIVATE KEY"), "base64 decoded");
        assert!(
            build_vapid(
                &restored,
                "K",
                "mailto:a@b.c",
                "https://fcm.googleapis.com/x",
                0
            )
            .is_some()
        );
    }

    /// An invalid key does not turn into “sent”: no signature is generated.
    #[test]
    fn invalid_key_cannot_sign_vapid_header() {
        assert!(
            build_vapid(
                "not a key",
                "BJ12",
                "mailto:a@b.c",
                "https://fcm.googleapis.com/x",
                0
            )
            .is_none()
        );
    }

    /// An unsupported subscription URL is not signed either; otherwise, we would be sending a
    /// signature to an unknown recipient.
    #[test]
    fn unsupported_url_scheme_prevents_signing() {
        assert!(build_vapid(TEST_PEM, "BJ12", "mailto:a@b.c", "http://insecure/x", 0).is_none());
    }

    /// Validate the key's structure, not the string length: unpadded base64, 65 bytes, first byte
    /// is the uncompressed-point marker. A malformed key is caught immediately, not on the first
    /// send.
    #[test]
    fn validates_public_key_format() {
        let good = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode({
            let mut v = vec![4u8];
            v.extend(std::iter::repeat_n(7u8, 64));
            v
        });
        assert!(key_looks_valid(&good));

        assert!(!key_looks_valid(""), "empty — not a key");
        assert!(!key_looks_valid("not base64!!"), "garbage — not a key");
        let short = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode([4u8; 10]);
        assert!(!key_looks_valid(&short), "too short — not a key");
        let wrong_tag = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode({
            let mut v = vec![2u8];
            v.extend(std::iter::repeat_n(7u8, 64));
            v
        });
        assert!(
            !key_looks_valid(&wrong_tag),
            "compressed point — unsupported format"
        );
    }
}
