# Email queue upgrade

[Back to README](../README.md)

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

