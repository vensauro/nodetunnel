-- Anonymous device identities. The ID is derived from the public key.
CREATE TABLE devices (
    id            TEXT PRIMARY KEY,           -- hex(sha256(public_key))[..32]
    public_key    BLOB NOT NULL,              -- Ed25519, 32 bytes
    created_at    INTEGER NOT NULL,           -- unix seconds
    last_login_at INTEGER NOT NULL
);

-- Login sessions. Only a hash of the bearer token is stored.
CREATE TABLE sessions (
    token_hash TEXT PRIMARY KEY,
    player_id  TEXT NOT NULL,                 -- provider:subject
    app        TEXT NOT NULL,
    trust      TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL
);

CREATE INDEX sessions_expires_at ON sessions (expires_at);
CREATE INDEX sessions_player ON sessions (player_id);
