# Godot Relay Control Plane

React Router Framework application that provides the first web interface and API for creating and validating Godot Relay application IDs.

## Development

```sh
cp .env.example .env
npm install
npm run auth:migrate
npm run dev
```

The default local URL is `http://localhost:5173`.

`BETTER_AUTH_SECRET` must be a random value with at least 32 characters outside local development. The SQLite file is configured by `CONTROL_PLANE_DB_FILE` and is ignored by Git. `npm run auth:migrate` is safe to run before every start and is also used by the Docker image.

## Routes

- `/signup` and `/login`: Better Auth email/password authentication.
- `/`: authenticated application dashboard.
- `/apps/:appId`: statistics of one of your apps, read from the lobby. Needs `LOBBY_URL` and `LOBBY_ADMIN_TOKEN` here and `ANALYTICS=true` on the lobby.
- `GET /api/apps`: list the current user's apps.
- `POST /api/apps`: create an app for the current user.
- `GET /internal/apps/:appId`: relay-only validation using `X-Relay-Token`. Point the relay at it with `REMOTE_WHITELIST_ENDPOINT=https://<control-plane>/internal/apps` and `REMOTE_WHITELIST_TOKEN` set to `CONTROL_PLANE_RELAY_TOKEN`.

The internal validation endpoint returns `200` for an active app, `404` for an unknown or revoked app, and `401` when the relay token is missing or invalid.
