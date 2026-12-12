import { redirect } from "react-router";
import type { LoaderFunctionArgs } from "react-router";
import { auth } from "../lib/auth.server";

export async function loader({ request }: LoaderFunctionArgs) {
  const response = await auth.handler(new Request(new URL("/api/auth/sign-out", request.url), {
    method: "POST",
    headers: { Cookie: request.headers.get("Cookie") ?? "" },
  }));
  const headers = new Headers({ Location: "/login" });
  for (const cookie of response.headers.getSetCookie?.() ?? []) headers.append("Set-Cookie", cookie);
  return redirect("/login", { headers });
}
