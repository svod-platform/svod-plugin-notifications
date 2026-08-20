//! Таблицы плагина: он привозит их с собой.
//!
//! Раньше DDL лежал в общем каталоге миграций продукта — плагин был
//! несамодостаточен, и новый проект на платформе вынужден был копировать чужие
//! миграции целиком, вместе с таблицами, которые ему не нужны.
//!
//! **Существующие установки не трогаются.** Первая миграция помечена
//! отметкой-признаком: если таблица уже есть (её создали общие миграции), она
//! отмечается как применённая и НЕ выполняется. В новом проекте, где таблиц
//! нет, плагин создаёт их сам — ради этого перенос и делается.
use svod_kernel::migrations::Migration;

/// Уведомления пользователей.
pub const MIGRATIONS: &[Migration] = &[
    Migration::baseline(
    "2026-07-26-000000_notifications_tables",
    "notifications",
    "CREATE TABLE notifications (
    id uuid NOT NULL,
    recipient text NOT NULL,
    code text NOT NULL,
    object_id uuid NOT NULL,
    message text NOT NULL,
    occurred_at text NOT NULL,
    read boolean DEFAULT false NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);
ALTER TABLE ONLY notifications
    ADD CONSTRAINT notifications_pkey PRIMARY KEY (id);
CREATE INDEX idx_notifications_recipient ON notifications USING btree (recipient, created_at DESC);",
    ),
    // Якорь: что именно произошло внутри объекта. Пусто у всех прежних записей —
    // они и раньше вели в контейнер, хуже не станет.
    Migration::new(
        "2026-08-18-000000_notifications_anchor",
        "ALTER TABLE notifications ADD COLUMN IF NOT EXISTS anchor uuid;",
    ),
    // Подписки браузеров на push. Ключ — адрес подписки (endpoint): его выдаёт
    // push-служба браузера, он же и отзывается, когда подписка протухла.
    // p256dh и auth храним, хотя сейчас не используем: они понадобятся, если
    // когда-нибудь начнём слать текст внутри push (см. push.rs, почему не шлём).
    Migration::new(
        "2026-08-20-000001_push_subscriptions",
        "CREATE TABLE IF NOT EXISTS push_subscriptions (
    endpoint text NOT NULL,
    uid text NOT NULL,
    p256dh text NOT NULL DEFAULT '',
    auth text NOT NULL DEFAULT '',
    created_at timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT push_subscriptions_pkey PRIMARY KEY (endpoint)
);
CREATE INDEX IF NOT EXISTS idx_push_subscriptions_uid ON push_subscriptions USING btree (uid);",
    ),
];
