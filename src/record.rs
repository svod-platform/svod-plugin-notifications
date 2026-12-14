//! Материализация уведомлений по событиям жизненного цикла (`record`).
//!
//! HTTP-маршруты чтения (`/notifications*`) вынесены в плагин-крейт
//! `svod-plugin-notifications`. Здесь остаётся кросс-каттинг-часть: раскрытие
//! адресатов события и рассылка (in-app + email) — она завязана на справочник
//! аккаунтов (`api::auth`), настройки и email, поэтому живёт в продукте.
use std::collections::BTreeSet;

use uuid::Uuid;

use crate::store::Notification;
use svod_kernel::events::Event;

/// Раскрытие адресатов события в логины получателей: роли → пользователи
/// (через справочник учёток) ∪ прямые логины, минус сам инициатор.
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

/// Сохранить уведомления по адресатам события (best-effort: ошибка логируется,
/// но не валит уже выполненное действие). Для широковещательных событий —
/// без адресатов — ничего не пишет.
/// Состояние приходит ПАРАМЕТРОМ: раньше оно доставалось из глобального
/// `platform::current()` — плагин ходил в реестр служб мимо реестра, через
/// статику процесса, и второе приложение в том же процессе получило бы чужие
/// порты. Теперь ссылку захватывает регистрация в `Plugin::wire`.
/// Вид работы: отправка одного письма.
pub const EMAIL_JOB: &str = "notifications.email";

/// Письмо в очереди. Настройки почты сюда НЕ кладём: они могут смениться, пока
/// письмо ждёт, и брать их надо на момент отправки, а не постановки.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Letter {
    pub to: String,
    pub subject: String,
    pub body: String,
    /// Письмо-карточка (HTML + текст). Письма, поставленные в очередь прежней
    /// версией, его не содержат — они уходят текстом, как раньше.
    #[serde(default)]
    pub card: Option<svod_kernel::mailer::Letter>,
}

/// Слать ли письмо: исключённому из почты в настройках — только то, что
/// адресовано ему лично (он автор), а не всей роли («новая версия на проверку»).
fn wants_email(exclude: &[String], ev: &Event, recipient: &str) -> bool {
    !exclude.iter().any(|x| x == recipient) || ev.audience_users.iter().any(|u| u == recipient)
}

/// Ссылка на объект события по шаблону из `NOTIFY_LINK_TEMPLATE`
/// (`https://host/objects/{id}`): маршрут интерфейса знает продукт, не плагин.
/// Без шаблона или без объекта ссылки нет.
fn object_link(template: Option<&str>, id: Uuid) -> Option<String> {
    let t = template?.trim();
    (!t.is_empty() && !id.is_nil()).then(|| t.replace("{id}", &id.to_string()))
}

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

    // Живой канал: то же уведомление уходит в шину АДРЕСНО, чтобы подписчик
    // узнал «позвали тебя», а не «что-то изменилось». Без этого слушателю
    // приходилось на каждое изменение в системе перечитывать свой список —
    // опрос, только замаскированный под push.
    let mut live = Event::broadcast(
        "notification",
        ev.object_id,
        ev.code.clone(),
        ev.message.clone(),
        actor_sub.to_string(),
        ev.occurred_at.clone(),
    );
    live.audience_users = recipients.clone();
    live.anchor = ev.anchor;
    svod_kernel::events::publish(state, live);

    // Push: пустое уведомление в браузер, чтобы оно дошло при закрытой вкладке.
    // Best-effort и НЕ блокирует ответ: доставка не должна влиять на результат
    // действия, ради которого уведомление возникло.
    crate::push::notify_subscribers(state, &recipients).await;

    // Email-канал (БД + env-переопределения). Отправка асинхронная — не блокирует
    // ответ на действие; ошибки доставки логируются.
    // Настройки берём из снимка в реестре: почте не нужно знать, кто и как их
    // собирает, — только что они есть.
    let settings = svod_kernel::settings_snapshot::current(state);
    if settings.email_configured() {
        let template = std::env::var("NOTIFY_LINK_TEMPLATE").ok();
        let card = svod_kernel::mailer::Letter {
            product: settings.org_name.clone(),
            title: ev.message.clone(),
            lead: if ev.actor.trim().is_empty() {
                String::new()
            } else {
                format!("Автор действия: {}", ev.actor.trim())
            },
            action: object_link(template.as_deref(), ev.object_id)
                .map(|url| ("Открыть в реестре".to_string(), url)),
            footnote: "Письмо отправлено автоматически, отвечать на него не нужно. \
                       Все уведомления собраны в разделе «Уведомления»."
                .into(),
        };
        let subject = card.title.clone();
        for recipient in recipients
            .iter()
            .filter(|r| wants_email(&settings.notify_email_exclude, ev, r))
        {
            // Адрес — из справочника людей платформы: он и объединяет источники
            // (встроенные учётки, локальные пользователи, директория MDM).
            let Some(addr) = svod_kernel::directory::email_of(state, recipient).await else {
                continue;
            };
            let s = settings.clone();
            // В очередь, а не в spawn. Раньше неудачная отправка превращалась в
            // строчку журнала: человек не получил напоминание, и узнать об этом
            // было неоткуда. Теперь письмо переживает перезапуск и получает
            // повторы. Нет плагина очереди — отправляем сразу, как раньше.
            let app = state.clone();
            let letter = Letter {
                to: addr.clone(),
                subject: subject.clone(),
                body: card.text(),
                card: Some(card.clone()),
            };
            let payload = serde_json::to_vec(&letter).unwrap_or_default();
            let card = card.clone();
            svod_kernel::jobs::enqueue(state, EMAIL_JOB, payload, move || async move {
                svod_kernel::mailer::send_letter(&app, &s, &addr, &card).await
            })
            .await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excluded_user_receives_direct_email_but_not_role_email() {
        let mut ev = event(&["admin"], &[]);
        let ex = vec!["salekh".to_string()];
        assert!(
            !wants_email(&ex, &ev, "salekh"),
            "письмо всем администраторам"
        );
        assert!(wants_email(&ex, &ev, "ivanov"));
        ev.audience_users = vec!["salekh".into()];
        assert!(wants_email(&ex, &ev, "salekh"), "письмо ему как автору");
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
        assert_eq!(
            object_link(t, Uuid::nil()),
            None,
            "у события без объекта ссылки нет"
        );
    }
    use svod_kernel::directory::{Directory, DirectoryEntry};

    /// Справочник людей установки — за швом платформы; здесь подставляем свой.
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
            email: Some(format!("{username}@hse.ru")),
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

        // Роль раскрывается в людей: адресатов ищем в справочнике установки.
        let to = resolve_recipients(&state, &event(&["admin"], &[]), "").await;
        assert_eq!(to, vec!["admin1".to_string(), "admin2".to_string()]);

        // Инициатор себе уведомление не получает — иначе каждый видит эхо своих
        // же действий.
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
            "объединение ролей и прямых адресатов без повторов"
        );
    }

    #[tokio::test]
    async fn broadcast_event_has_no_personal_addressees() {
        let state = app(vec![person("admin1", "admin")]);
        assert!(
            resolve_recipients(&state, &event(&[], &[]), "")
                .await
                .is_empty(),
            "широковещательное событие не порождает персональных уведомлений"
        );
    }
}
