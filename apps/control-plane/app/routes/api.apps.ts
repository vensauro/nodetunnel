import type { ActionFunctionArgs, LoaderFunctionArgs } from "react-router";
import { createApp, listApps } from "../services/db.server";
import { requireApiUser } from "../lib/auth.server";

export async function loader({ request }: LoaderFunctionArgs) {
  const user = await requireApiUser(request);
  return Response.json(listApps(user.email));
}

export async function action({ request }: ActionFunctionArgs) {
  const user = await requireApiUser(request);
  const body = await request.json();
  const name = typeof body.name === "string" ? body.name.trim() : "";
  const description = typeof body.description === "string" ? body.description.trim() : "";
  if (!name || name.length > 120) return Response.json({ error: "Invalid name." }, { status: 400 });
  return Response.json(createApp({ name, description, ownerEmail: user.email }), { status: 201 });
}
