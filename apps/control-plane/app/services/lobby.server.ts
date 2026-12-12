// Reads statistics from the lobby's admin API. The admin token covers every
// app, so it stays on the server and callers check app ownership first.

type Counts = Record<string, number>;

export type DayStats = {
  day: string;
  players: Counts;
  peak_players: number;
  bytes: number;
  rooms: number;
  bans: number;
  logins: Counts;
  tickets: Counts;
  disconnects: Counts;
  rejected: Counts;
  limit_hits: Counts;
};

export type AppStats = {
  enabled: boolean;
  players_now: number;
  days: DayStats[];
  limited_players: { player: string; hits: number }[];
};

export type StatsResult =
  | { state: "ok"; stats: AppStats }
  | { state: "not_configured" }
  | { state: "unavailable" };

const TIMEOUT_MS = 5000;

export async function fetchAppStats(appId: string, days: number): Promise<StatsResult> {
  const base = process.env.LOBBY_URL?.replace(/\/+$/, "");
  const token = process.env.LOBBY_ADMIN_TOKEN;
  if (!base || !token) return { state: "not_configured" };

  try {
    const res = await fetch(`${base}/v1/admin/apps/${encodeURIComponent(appId)}/stats?days=${days}`, {
      headers: { "X-Admin-Token": token },
      signal: AbortSignal.timeout(TIMEOUT_MS),
    });
    if (!res.ok) {
      console.error(`lobby statistics: HTTP ${res.status}`);
      return { state: "unavailable" };
    }
    return { state: "ok", stats: (await res.json()) as AppStats };
  } catch (error) {
    console.error("lobby statistics:", error);
    return { state: "unavailable" };
  }
}
