import { Form, Link, useActionData } from "react-router";
import type { ActionFunctionArgs } from "react-router";
import { auth, authRedirect } from "../lib/auth.server";

export async function action({ request }: ActionFunctionArgs) {
  const form = await request.formData();
  const email = String(form.get("email") ?? "").trim();
  const password = String(form.get("password") ?? "");
  const response = await auth.handler(new Request(new URL("/api/auth/sign-in/email", request.url), {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ email, password }),
  }));
  if (!response.ok) return { error: "Invalid email or password." };
  return authRedirect(response, "/");
}

export default function Login() {
  const data = useActionData<typeof action>();
  return <main className="shell"><p className="eyebrow">Godot Relay</p><h1>Control Plane</h1><div className="card"><h2>Sign in</h2><Form method="post"><label>Email<input name="email" type="email" autoComplete="email" required /></label><label>Password<input name="password" type="password" autoComplete="current-password" required /></label>{data?.error && <p className="error">{data.error}</p>}<button type="submit">Sign in</button></Form><p className="muted">New developer? <Link to="/signup">Create an account</Link>.</p></div></main>;
}
