//! Web Push: уведомление доходит, когда вкладка закрыта.
//!
//! # Почему push БЕЗ текста внутри
//!
//! Стандарт разрешает класть в push зашифрованное тело (RFC 8291), но мы шлём
//! пустой push, а текст service worker забирает сам обычным запросом к API.
//! Две причины, обе весомые.
//!
//! Первая — приватность. Тело push проходит через чужую службу доставки (Google
//! для Chrome, Apple для Safari, Mozilla для Firefox). Даже зашифрованное, оно
//! лежит у них до доставки. Пустой push не несёт ничего: посредник узнаёт лишь
//! то, что кому-то что-то пришло. Для трекера задач ВШЭ это правильный
//! умолчальный выбор.
//!
//! Вторая — цена. Шифрование по RFC 8291 требует ECDH на P-256, HKDF и AES-GCM;
//! это отдельные библиотеки, которых в проекте нет. Подпись VAPID — обычный JWT
//! на ES256, и его уже умеет `jsonwebtoken`. Пустой push обходится тем, что есть.
//!
//! Цена решения названа честно: service worker должен сходить за текстом, и если
//! человек вышел из системы, он увидит уведомление без подробностей.
//!
//! # Ключи VAPID
//!
//! Пара ключей делается ОДИН раз и живёт в окружении. Генерация — руками:
//!
//! ```text
//! openssl ecparam -name prime256v1 -genkey -noout \
//!   | openssl pkcs8 -topk8 -nocrypt -out vapid.pem
//!
//! # закрытый ключ ОДНОЙ строкой — так его удобно вставить в поле окружения
//! base64 < vapid.pem | tr -d '\\n'
//!
//! # открытый ключ для браузера
//! openssl ec -in vapid.pem -pubout -outform DER | tail -c 65 | base64 | tr '+/' '-_' | tr -d '=\n'
//! ```
//!
//! ФОРМАТ ВАЖЕН: нужен PKCS#8, то есть «BEGIN PRIVATE KEY». Ключ прямо от
//! `ecparam` («BEGIN EC PRIVATE KEY») не читается, и ошибка при этом выглядит
//! как молчаливо неотправленный push — подписи просто нет. Отсюда конвейер из
//! двух команд, а не одна.
//!
//! Первая команда даёт закрытый ключ (VAPID_PRIVATE_KEY, целиком в PEM), вторая
//! — открытый в том виде, в каком его ждёт браузер (VAPID_PUBLIC_KEY).
//! Закрытый ключ в репозиторий не кладётся и агентом не вводится.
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

/// Доставка в браузер и HTTP-методы управления подписками.
pub struct WebPushNotificationsPlugin;
svod_kernel::port!(WebPushNotificationsPlugin, "WebPushNotifications");

#[async_trait::async_trait]
impl Plugin for WebPushNotificationsPlugin {
    fn manifest(&self) -> PluginManifest {
        crate::channel_manifest(
            "notifications-web-push",
            "Уведомления Web Push",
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

/// Открытый ключ — его браузер подмешивает в подписку.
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

/// Привести ключ к настоящему PEM, как бы его ни вставили.
///
/// Поля переменных окружения однострочные, а PEM — многострочный, и человек
/// неизбежно оказывается перед выбором: ломать формат или мучиться с переносами.
/// Поэтому принимаем три вида и сами приводим к нужному:
///   * настоящий PEM с переносами — как есть;
///   * одну строку, где переносы записаны как `\n` — разворачиваем;
///   * base64 от всего файла — раскодируем.
///
/// Это дешевле, чем инструкция «вставьте многострочное значение»: инструкцию
/// прочитают один раз, а ошибутся при каждом обновлении ключа.
fn normalize_pem(raw: &str) -> String {
    let s = raw.trim();
    if s.contains("BEGIN") {
        // Литеральные \n превращаем в настоящие переносы; настоящие не трогаем.
        return s.replace("\\n", "\n");
    }
    let engine = base64::engine::general_purpose::STANDARD;
    match engine.decode(s.replace(['\n', '\r', ' '], "")) {
        Ok(bytes) => String::from_utf8(bytes).unwrap_or_else(|_| s.to_string()),
        Err(_) => s.to_string(),
    }
}

/// Кто отправитель: адрес почты или сайта. Push-службы требуют контакт, чтобы
/// было кому написать, если отправитель ведёт себя плохо.
fn contact() -> String {
    std::env::var("VAPID_CONTACT").unwrap_or_else(|_| "mailto:admin@localhost".into())
}

/// Источник адреса подписки: `https://fcm.googleapis.com/...` → `https://fcm.googleapis.com`.
/// В JWT кладётся именно он, а не полный адрес: так требует стандарт.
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

/// Подписать VAPID-заголовок для одной push-службы.
///
/// Заголовок живёт 12 часов и привязан к источнику: подпись, сделанную для
/// Google, нельзя предъявить Apple. Поэтому подписываем на каждую службу
/// отдельно, а не один раз на всех.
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

/// Собственно подпись — ЧИСТАЯ функция: ключи и время приходят параметрами.
///
/// Так она проверяется тестом на настоящем ключе. Пока чтение окружения было
/// внутри, тесты дрались за общие на процесс переменные и падали через раз —
/// зелёный результат зависел от порядка запуска, а это хуже красного.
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

/// Разослать пустой push всем подпискам адресатов.
///
/// Best-effort: доставка не должна влиять на результат действия, ради которого
/// уведомление и возникло. Подписка, на которую служба ответила 404 или 410,
/// удаляется — так браузер сообщает, что её больше нет.
pub(crate) async fn notify_subscribers(state: &svod_kernel::AppState, recipients: &[String]) {
    if public_key().is_none() || private_key().is_none() {
        // Ключи не настроены — молча ничего не делаем. Это не поломка: push
        // включается отдельно, а колокольчик и почта работают и без него.
        return;
    }
    let Some(repo) = state.get::<dyn crate::store::NotificationRepo>() else {
        return;
    };
    let client = match crate::http_client().build() {
        Ok(client) => client,
        Err(e) => {
            tracing::warn!("не удалось создать HTTP-клиент для Web Push: {e}");
            return;
        }
    };
    // Считаем отправленное: без этого «push не пришёл» неотличимо от «push не
    // отправляли». Первая же проверка на живых людях уткнулась ровно в это.
    let mut sent = 0usize;
    let mut failed = 0usize;
    for uid in recipients {
        let subs = match repo.list_push_subscriptions(uid).await {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("подписки push недоступны: {e}");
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
                // Пустое тело: содержимое service worker заберёт сам.
                .header("Content-Length", "0")
                // Сколько служба хранит уведомление, если устройство офлайн.
                .header("TTL", "86400")
                .header("Urgency", "normal")
                .send()
                .await;
            match res {
                Ok(r) if r.status() == StatusCode::NOT_FOUND || r.status() == StatusCode::GONE => {
                    // Так браузер сообщает, что подписки больше нет.
                    tracing::info!(uid = %uid, status = %r.status(), "подписка устарела — убираю");
                    let _ = repo.delete_push_subscription(&sub.endpoint).await;
                    failed += 1;
                }
                Ok(r) if !r.status().is_success() => {
                    let status = r.status();
                    // Текст ответа службы — единственное, что объясняет отказ:
                    // FCM пишет туда и про негодную подпись, и про чужой ключ.
                    let body = r.text().await.unwrap_or_default();
                    tracing::warn!(
                        uid = %uid,
                        %status,
                        body = %body.chars().take(200).collect::<String>(),
                        "push не принят службой доставки"
                    );
                    failed += 1;
                }
                Ok(r) => {
                    tracing::info!(
                        uid = %uid,
                        status = %r.status(),
                        service = %origin_of(&sub.endpoint).unwrap_or_default(),
                        "push отправлен"
                    );
                    sent += 1;
                }
                Err(e) => {
                    tracing::warn!(uid = %uid, "push не отправлен: {e}");
                    failed += 1;
                }
            }
        }
    }
    if sent > 0 || failed > 0 {
        tracing::info!(sent, failed, "рассылка push завершена");
    } else {
        // Ни одной подписки: канал включён, но никто не подписан. Молчание в
        // этом случае — самый частый повод решить, что «push не работает».
        tracing::info!(
            recipients = recipients.len(),
            "push никому не ушёл: подписок нет"
        );
    }
}

#[derive(Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PushKey {
    /// Открытый ключ VAPID. Пусто — push на сервере не настроен.
    pub public_key: String,
}

#[utoipa::path(
    get, path = "/api/v1/push/key", tag = "notifications",
    description = "Открытый ключ VAPID для подписки браузера. Пустая строка — push не настроен.",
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
    /// Адрес, выданный push-службой браузера.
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
        return Err(AppError::BadRequest("адрес подписки пуст".into()));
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
    /// Служба доставки — по ней узнаётся браузер: Google для Chrome и
    /// производных, Apple для Safari, Mozilla для Firefox.
    pub service: String,
    /// Хвост адреса подписки: по нему можно отличить одно устройство от другого,
    /// не показывая адрес целиком (он secret-like: по нему шлют push).
    pub tail: String,
}

#[utoipa::path(
    get, path = "/api/v1/push/devices", tag = "notifications",
    description = "Устройства, подписанные на push. Нужен, чтобы понимать, куда \
уходят уведомления: подписок бывает несколько, и успешная отправка могла уйти \
в браузер, в который человек сейчас не смотрит.",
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

/// Открытый ключ в том виде, в каком его ждёт браузер: base64url без набивки.
/// Оставлено рядом с ключами, чтобы проверять формат тестом, а не глазами.
///
/// Только для тестов: в боевом пути ключ приходит из настроек и проверяется
/// самим браузером при подписке. Без пометки это мёртвый код, на который CI
/// справедливо ругается.
#[cfg(test)]
pub(crate) fn key_looks_valid(k: &str) -> bool {
    let engine = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    match engine.decode(k) {
        // Несжатая точка кривой P-256: 0x04 и две координаты по 32 байта.
        Ok(bytes) => bytes.len() == 65 && bytes[0] == 4,
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ключ сгенерирован openssl для тестов: ничего не защищает и нигде
    /// больше не используется.
    const TEST_PEM: &str = r#"-----BEGIN PRIVATE KEY-----
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgYyQv1C3cbJsJl4iR
5FvUDlrqNNmovXSxCx36vz4GYsyhRANCAASddi2VIGr+UF2IA0U5JbF983Qee4hW
vEl5ovJDK+9Wnlo8AJHDCAHqZdOWBD/v/WXwWXeiEv1zVNHtSZ28BkDl
-----END PRIVATE KEY-----"#;

    /// Источник для подписи берётся из адреса подписки: подпись для Google
    /// нельзя предъявить Apple, поэтому в JWT идёт именно служба, а не путь.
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
        // Неподдерживаемая схема: подписи не будет, и это лучше, чем подписать
        // неизвестно что.
        assert_eq!(origin_of("http://insecure.example/x"), None);
        assert_eq!(origin_of("мусор"), None);
    }

    /// Подпись собирается настоящим ключом и разбирается обратно. Ключ ниже
    /// сделан openssl специально для теста, больше нигде не используется и
    /// ничего не защищает.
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
        .context("подпись не получилась")?;
        assert!(h.starts_with("vapid t="), "{h}");
        assert!(h.contains(", k=BJ12"), "открытый ключ в заголовке: {h}");
        let (jwt, _) = h
            .trim_start_matches("vapid t=")
            .split_once(", k=")
            .context("нет разделителя токена и ключа")?;
        assert_eq!(jwt.split('.').count(), 3, "JWT из трёх частей: {jwt}");
        Ok(())
    }

    /// Ключ принимается в трёх видах: многострочный PEM, одна строка с
    /// литеральными \n и base64 от всего файла. Иначе человек, вставляя секрет
    /// в однострочное поле, каждый раз выбирает между «сломать формат» и
    /// «мучиться с переносами».
    #[test]
    fn accepts_multiline_escaped_and_base64_pem() {
        let pem = TEST_PEM.trim();

        // Как есть.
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

        // Одной строкой, переносы записаны как \n.
        let one_line = pem.replace('\n', "\\n");
        assert!(!one_line.contains('\n'), "проба действительно однострочная");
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
            "подпись собирается из однострочного ключа"
        );

        // base64 от всего файла.
        let b64 = base64::engine::general_purpose::STANDARD.encode(pem);
        let restored = normalize_pem(&b64);
        assert!(
            restored.contains("BEGIN PRIVATE KEY"),
            "base64 раскодирован"
        );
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

    /// Негодный ключ не превращается в «отправлено»: подписи просто нет.
    #[test]
    fn invalid_key_cannot_sign_vapid_header() {
        assert!(
            build_vapid(
                "не ключ",
                "BJ12",
                "mailto:a@b.c",
                "https://fcm.googleapis.com/x",
                0
            )
            .is_none()
        );
    }

    /// Неподдерживаемый адрес подписки тоже не подписывается — иначе мы бы
    /// отправляли подпись неизвестно кому.
    #[test]
    fn unsupported_url_scheme_prevents_signing() {
        assert!(build_vapid(TEST_PEM, "BJ12", "mailto:a@b.c", "http://insecure/x", 0).is_none());
    }

    /// Ключ проверяем по форме, а не по длине строки: base64 без набивки, 65
    /// байт, первый — признак несжатой точки. Кривой ключ виден сразу, а не
    /// при первой отправке.
    #[test]
    fn validates_public_key_format() {
        let good = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode({
            let mut v = vec![4u8];
            v.extend(std::iter::repeat_n(7u8, 64));
            v
        });
        assert!(key_looks_valid(&good));

        assert!(!key_looks_valid(""), "пусто — не ключ");
        assert!(!key_looks_valid("не base64!!"), "мусор — не ключ");
        let short = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode([4u8; 10]);
        assert!(!key_looks_valid(&short), "короткий — не ключ");
        let wrong_tag = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode({
            let mut v = vec![2u8];
            v.extend(std::iter::repeat_n(7u8, 64));
            v
        });
        assert!(!key_looks_valid(&wrong_tag), "сжатая точка — не наш формат");
    }
}
