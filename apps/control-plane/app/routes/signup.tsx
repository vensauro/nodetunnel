import { Form, Link, useActionData } from "react-router";
import type { ActionFunctionArgs } from "react-router";
import { auth, authRedirect } from "../lib/auth.server";

export async function action({ request }: ActionFunctionArgs) {
  const form = await request.formData();
  const name = String(form.get("name") ?? "").trim();
  const email = String(form.get("email") ?? "").trim();
  const password = String(form.get("password") ?? "");
  if (!name || password.length < 8) return { error: "Name is required and password must have at least 8 characters." };
  const response = await auth.handler(new Request(new URL("/api/auth/sign-up/email", request.url), {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ name, email, password }),
  }));
  if (!response.ok) return { error: "Could not create the account." };
  return authRedirect(response, "/");
}

export default function Signup() {
  const data = useActionData<typeof action>();
  return <main className="shell"><p className="eyebrow">Godot Relay</p><h1>Create account</h1><div className="card"><Form method="post"><label>Name<input name="name" autoComplete="name" required /></label><label>Email<input name="email" type="email" autoComplete="email" required /></label><label>Password<input name="password" type="password" minLength={8} autoComplete="new-password" required /></label>{data?.error && <p className="error">{data.error}</p>}<button type="submit">Create account</button></Form><p className="muted">Already registered? <Link to="/login">Sign in</Link>.</p></div></main>;
}
