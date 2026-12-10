import Database from "better-sqlite3";
import { randomUUID } from "node:crypto";
import { mkdirSync } from "node:fs";
import { dirname, resolve } from "node:path";
import appSchema from "../db/migrations/001_apps.sql?raw";

const file = resolve(process.env.CONTROL_PLANE_DB_FILE ?? "./data/godot-relay.sqlite");
mkdirSync(dirname(file), { recursive: true });

export const db = new Database(file);
db.pragma("journal_mode = WAL");
db.pragma("foreign_keys = ON");
db.exec(appSchema);

export type App = {
  id: string;
  name: string;
  description: string;
  owner_email: string;
  status: "active" | "revoked";
  created_at: string;
  updated_at: string;
};

export function listApps(ownerEmail: string): App[] {
  return db.prepare("SELECT * FROM apps WHERE owner_email = ? ORDER BY created_at DESC").all(ownerEmail) as App[];
}

export function createApp(input: { name: string; description: string; ownerEmail: string }): App {
  const now = new Date().toISOString();
  const app: App = {
    id: randomUUID(),
    name: input.name,
    description: input.description,
    owner_email: input.ownerEmail,
    status: "active",
    created_at: now,
    updated_at: now,
  };
  db.prepare("INSERT INTO apps (id, name, description, owner_email, status, created_at, updated_at) VALUES (@id, @name, @description, @owner_email, @status, @created_at, @updated_at)").run(app);
  return app;
}

export function findOwnedApp(id: string, ownerEmail: string): App | undefined {
  return db.prepare("SELECT * FROM apps WHERE id = ? AND owner_email = ?").get(id, ownerEmail) as App | undefined;
}

export function findActiveApp(id: string): App | undefined {
  return db.prepare("SELECT * FROM apps WHERE id = ? AND status = 'active'").get(id) as App | undefined;
}
