//! Plugin tables: the plugin brings them along.
//!
//! Previously, the DDL lived in the product's shared migrations directory, making the plugin
//! non-self-contained. A new platform project had to copy all the unrelated migrations, including
//! tables it did not need.
//!
//! **Existing installations are untouched.** The first migration uses a marker: if the table
//! already exists (created by shared migrations), it is marked as applied and NOT run. In a new
//! project with no tables, the plugin creates them itself—that is the reason for this move.
use svod_kernel::migrations::Migration;

/// User notifications.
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
    // Anchor: what exactly happened inside the object. Empty for all existing records; they already
    // linked to the container, so this is no worse.
    Migration::new(
        "2026-08-18-000000_notifications_anchor",
        "ALTER TABLE notifications ADD COLUMN IF NOT EXISTS anchor uuid;",
    ),
    // Browser push subscriptions. The key is the subscription address (endpoint): it is provided by
    // the browser's push service and is also revoked when the subscription expires. Store p256dh
    // and auth, though they are not currently used: they will be needed if we ever start sending
    // text in the push payload (see push.rs for why we do not).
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
    Migration::new(
        "2026-12-14-000000_notification_deliveries",
        "ALTER TABLE notifications ADD COLUMN recipient_uid text;
CREATE INDEX idx_notifications_recipient_uid ON notifications (recipient_uid) WHERE recipient_uid IS NOT NULL;
CREATE TABLE notification_deliveries (
    delivery_id uuid NOT NULL,
    recipient_uid text NOT NULL,
    PRIMARY KEY (delivery_id, recipient_uid)
);",
    ),
];
