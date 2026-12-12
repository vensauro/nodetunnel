import { Link, redirect, useFetcher, useLoaderData } from "react-router";
import type { ActionFunctionArgs, LoaderFunctionArgs } from "react-router";
import { createApp, listApps } from "../services/db.server";
import { requireUser } from "../lib/auth.server";

export async function loader({ request }: LoaderFunctionArgs) {
  const user = await requireUser(request);
  return { user, apps: listApps(user.email) };
}

export async function action({ request }: ActionFunctionArgs) {
  const user = await requireUser(request);
  const form = await request.formData();
  const name = String(form.get("name") ?? "").trim();
  const description = String(form.get("description") ?? "").trim();
  if (!name || name.length > 120) return { error: "Name is required and must have at most 120 characters." };
  createApp({ name, description, ownerEmail: user.email });
  return redirect("/");
}

export default function Dashboard() {
  const { user, apps } = useLoaderData<typeof loader>();
  const fetcher = useFetcher<typeof action>();
  return <main className="shell"><div className="topbar"><div><p className="eyebrow">Godot Relay</p><h1>Applications</h1></div><a href="/logout">Sign out</a></div><p className="muted">Signed in as {user.email}. Create stable application IDs for your games.</p><div className="card"><h2>New application</h2><fetcher.Form method="post"><label>Name<input name="name" placeholder="My game" maxLength={120} required /></label><label>Description<input name="description" placeholder="Optional" maxLength={500} /></label>{fetcher.data?.error && <p className="error">{fetcher.data.error}</p>}<button type="submit">Create application</button></fetcher.Form></div><div className="card"><h2>Your applications</h2>{apps.length === 0 ? <p className="muted">No applications yet.</p> : <div className="grid">{apps.map((app) => <article className="card" key={app.id}><h3><Link to={`/apps/${app.id}`}>{app.name}</Link></h3><p className="muted">{app.description || "No description"}</p><p className="app-id">{app.id}</p><p className="muted">{app.status}</p></article>)}</div>}</div></main>;
}
