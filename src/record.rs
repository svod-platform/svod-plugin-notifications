//! Материализация уведомлений по событиям жизненного цикла (`record`).
//!
//! HTTP-маршруты чтения (`/notifications*`) вынесены в плагин-крейт
//! `airegistry-plugin-notifications`. Здесь остаётся кросс-каттинг-часть: раскрытие
//! адресатов события и рассылка (in-app + email) — она завязана на справочник
//! аккаунтов (`api::auth`), настройки и email, поэтому живёт в продукте.
use std::collections::BTreeSet;

use uuid::Uuid;

use crate::store::Notification;
use airegistry_kernel::events::Event;

/// Раскрытие адресатов события в логины получателей: роли → пользователи
/// (через справочник учёток) ∪ прямые логины, минус сам инициатор.
async fn resolve_recipients(
    state: &airegistry_kernel::AppState,
    ev: &Event,
    actor_sub: &str,
) -> Vec<String> {
    let mut set: BTreeSet<String> = BTreeSet::new();
    if !ev.audience_roles.is_empty() {
        for u in airegistry_kernel::directory::entries_of(state).await {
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
pub async fn record(state: &airegistry_kernel::AppState, ev: &Event, actor_sub: &str) {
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
        })
        .collect();
    if let Err(e) = state
        .require::<dyn crate::store::NotificationRepo>()
        .insert_notifications(rows)
        .await
    {
        tracing::warn!("failed to store notifications: {e}");
    }

    // Email-канал (БД + env-переопределения). Отправка асинхронная — не блокирует
    // ответ на действие; ошибки доставки логируются.
    // Настройки берём из снимка в реестре: почте не нужно знать, кто и как их
    // собирает, — только что они есть.
    let settings = airegistry_kernel::settings_snapshot::current(state);
    if settings.email_configured() {
        let subject = format!("{}: уведомление", settings.org_name);
        for recipient in &recipients {
            // Адрес — из справочника людей платформы: он и объединяет источники
            // (встроенные учётки, локальные пользователи, директория MDM).
            let Some(addr) = airegistry_kernel::directory::email_of(state, recipient).await else {
                continue;
            };
            let s = settings.clone();
            let body = ev.message.clone();
            let subj = subject.clone();
            // Канал почты — порт приложения; ссылку на реестр служб уносим в
            // фоновую задачу вместе с письмом.
            let app = state.clone();
            tokio::spawn(async move {
                if let Err(e) = airegistry_kernel::mailer::send(&app, &s, &addr, &subj, &body).await
                {
                    tracing::warn!("email not sent ({addr}): {e}");
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use airegistry_kernel::directory::{Directory, DirectoryEntry};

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
            username: username.into(),
            name: username.into(),
            email: Some(format!("{username}@hse.ru")),
            role: role.into(),
        }
    }

    fn app(people: Vec<DirectoryEntry>) -> airegistry_kernel::AppState {
        let mut p = airegistry_kernel::platform::Platform::new();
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
