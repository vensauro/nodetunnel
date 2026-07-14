import { betterAuth } from "better-auth";
import { redirect } from "react-router";
import { db } from "../services/db.server";

export const auth = betterAuth({
  database: db,
  baseURL: process.env.BETTER_AUTH_URL ?? "http://localhost:5173",
  secret: process.env.BETTER_AUTH_SECRET ?? "local-development-secret-change-me",
  emailAndPassword: {
    enabled: true,
  },
  advanced: {
    useSecureCookies: process.env.NODE_ENV === "production",
  },
});

export async function currentUser(request: Request) {
  const session = await auth.api.getSession({ headers: request.headers });
  return session?.user ?? null;
}

export async function requireUser(request: Request) {
  const user = await currentUser(request);
  if (!user) throw redirect("/login");
  return user;
}

export async function requireApiUser(request: Request) {
  const user = await currentUser(request);
  if (!user) throw new Response(null, { status: 401 });
  return user;
}

export async function authRedirect(response: Response, location: string) {
  const headers = new Headers({ Location: location });
  const cookies = response.headers.getSetCookie?.() ?? [];
  for (const cookie of cookies) headers.append("Set-Cookie", cookie);
  return new Response(null, { status: 302, headers });
}
