import { betterAuth } from "better-auth";
import { getMigrations } from "better-auth/db/migration";
import Database from "better-sqlite3";
import { mkdirSync, readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";

const file = resolve(process.env.CONTROL_PLANE_DB_FILE ?? "./data/godot-relay.sqlite");
mkdirSync(dirname(file), { recursive: true });
const db = new Database(file);
db.pragma("journal_mode = WAL");
db.pragma("foreign_keys = ON");

const auth = betterAuth({
  database: db,
  baseURL: process.env.BETTER_AUTH_URL ?? "http://localhost:5173",
  secret: process.env.BETTER_AUTH_SECRET ?? "local-development-secret-change-me",
  emailAndPassword: { enabled: true },
  advanced: { useSecureCookies: process.env.NODE_ENV === "production" },
});

const { runMigrations } = await getMigrations(auth.options);
await runMigrations();
db.exec(readFileSync(new URL("./app/db/migrations/001_apps.sql", import.meta.url), "utf8"));
db.close();
