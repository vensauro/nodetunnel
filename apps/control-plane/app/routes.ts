import { index, route, type RouteConfig } from "@react-router/dev/routes";

export default [
  index("routes/dashboard.tsx"),
  route("apps/:appId", "routes/apps.$appId.tsx"),
  route("login", "routes/login.tsx"),
  route("signup", "routes/signup.tsx"),
  route("logout", "routes/logout.ts"),
  route("api/auth/*", "routes/api.auth.ts"),
  route("api/apps", "routes/api.apps.ts"),
  // The relay calls GET {REMOTE_WHITELIST_ENDPOINT}/{appId}, so set
  // REMOTE_WHITELIST_ENDPOINT=https://<control-plane>/internal/apps
  route("internal/apps/:appId", "routes/internal.apps.$appId.ts"),
] satisfies RouteConfig;
