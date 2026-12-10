-- Steam login per app. The key can do more than check logins, so it is stored
-- encrypted with SECRETS_KEY.
CREATE TABLE steam_apps (
    app           TEXT PRIMARY KEY,
    steam_app_id  INTEGER NOT NULL,
    encrypted_key TEXT NOT NULL,
    updated_at    INTEGER NOT NULL,
    updated_by    TEXT NOT NULL
);
