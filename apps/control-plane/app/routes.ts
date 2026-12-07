import { index, route, type RouteConfig } from "@react-router/dev/routes";

export default [
  index("routes/dashboard.tsx"),
  route("login", "routes/login.tsx"),
  route("signup", "routes/signup.tsx"),
  route("logout", "routes/logout.ts"),
  route("api/auth/*", "routes/api.auth.ts"),
  route("api/apps", "routes/api.apps.ts"),
  route("internal/apps/:appId/validate", "routes/internal.apps.$appId.validate.ts"),
] satisfies RouteConfig;
