import type { LoaderFunctionArgs } from "react-router";
import { findActiveApp } from "../services/db.server";

export async function loader({ request, params }: LoaderFunctionArgs) {
  const expected = process.env.CONTROL_PLANE_RELAY_TOKEN;
  if (!expected || request.headers.get("X-Relay-Token") !== expected) return new Response(null, { status: 401 });
  return findActiveApp(params.appId ?? "") ? new Response(null, { status: 200 }) : new Response(null, { status: 404 });
}
