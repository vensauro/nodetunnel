import { Link, useLoaderData, useNavigation } from "react-router";
import type { LoaderFunctionArgs } from "react-router";
import { BarList, DailyChart } from "../components/charts";
import type { Series } from "../components/charts";
import { requireUser } from "../lib/auth.server";
import { findOwnedApp } from "../services/db.server";
import { fetchAppStats } from "../services/lobby.server";
import type { AppStats, DayStats } from "../services/lobby.server";

const RANGES = [7, 30, 90];

export async function loader({ request, params }: LoaderFunctionArgs) {
  const user = await requireUser(request);
  const app = findOwnedApp(params.appId ?? "", user.email);
  if (!app) throw new Response("Application not found", { status: 404 });

  const requested = Number(new URL(request.url).searchParams.get("days"));
  const days = RANGES.includes(requested) ? requested : 30;
  return { app: { id: app.id, name: app.name }, days, result: await fetchAppStats(app.id, days) };
}

// A provider keeps its color whichever others are on the page.
const PROVIDERS: Series[] = [
  { key: "device", label: "Anonymous device", color: "var(--series-1)" },
  { key: "steam", label: "Steam", color: "var(--series-2)" },
  { key: "epic", label: "Epic", color: "var(--series-3)" },
  { key: "account", label: "Account", color: "var(--series-4)" },
  { key: "other", label: "Other", color: "var(--series-5)" },
];

const LABELS: Record<string, string> = {
  // Disconnects
  left: "Left",
  host_left: "Host left the room",
  kicked: "Kicked by host",
  room_ban: "Banned by host",
  lobby_ban: "Banned",
  timeout: "Timed out",
  session_limit: "Session limit reached",
  bad_packet: "Malformed packet",
  // Rejected connections
  banned: "Banned",
  version: "Unsupported version",
  full: "Relay full",
  busy: "Relay busy",
  app_not_allowed: "App not allowed",
  ticket_required: "Connected without a ticket",
  ticket_reused: "Ticket already used",
  // Limits
  session: "Session traffic or time",
  join_attempts: "Failed join attempts",
  rooms_per_hour: "Rooms per hour",
  tickets_per_minute: "Tickets per minute",
};

const count = (n: number) => n.toLocaleString("en", { notation: n >= 10_000 ? "compact" : "standard", maximumFractionDigits: 1 });

function bytes(n: number) {
  const units = ["B", "KB", "MB", "GB", "TB", "PB"];
  let i = 0;
  while (n >= 1024 && i < units.length - 1) { n /= 1024; i += 1; }
  return `${n.toLocaleString("en", { maximumFractionDigits: n < 10 ? 1 : 0 })} ${units[i]}`;
}

const sum = (counts: Record<string, number>) => Object.values(counts).reduce((a, b) => a + b, 0);

function byProvider(players: Record<string, number>) {
  const out: Record<string, number> = {};
  for (const [provider, n] of Object.entries(players)) {
    const key = PROVIDERS.some((p) => p.key === provider) ? provider : "other";
    out[key] = (out[key] ?? 0) + n;
  }
  return out;
}

function totals(days: DayStats[], metric: "disconnects" | "rejected" | "limit_hits") {
  const out: Record<string, number> = {};
  for (const day of days) for (const [label, n] of Object.entries(day[metric])) out[label] = (out[label] ?? 0) + n;
  return Object.entries(out).map(([label, value]) => ({ label: LABELS[label] ?? label, value }));
}

export default function AppPage() {
  const { app, days, result } = useLoaderData<typeof loader>();
  const loading = useNavigation().state === "loading";
  return (
    <main className="shell">
      <div className="topbar">
        <div><p className="eyebrow"><Link to="/">Applications</Link></p><h1>{app.name}</h1></div>
        <a href="/logout">Sign out</a>
      </div>
      <p className="app-id">{app.id}</p>
      {result.state === "not_configured" && <div className="card"><h2>Statistics are not set up</h2><p className="muted">Set LOBBY_URL and LOBBY_ADMIN_TOKEN on the control plane, and ANALYTICS=true on the lobby.</p></div>}
      {result.state === "unavailable" && <div className="card"><h2>Statistics are unavailable</h2><p className="error">The lobby did not answer. Reload the page to try again.</p></div>}
      {result.state === "ok" && (
        <>
          <nav className="actions ranges" aria-label="Date range">
            {RANGES.map((n) => <Link key={n} to={`?days=${n}`} aria-current={n === days ? "page" : undefined} preventScrollReset>Last {n} days</Link>)}
          </nav>
          {!result.stats.enabled && <p className="card">The lobby is not collecting statistics. Set ANALYTICS=true on it to start.</p>}
          <div className={loading ? "stale" : undefined}><Stats stats={result.stats} /></div>
        </>
      )}
    </main>
  );
}

function Stats({ stats }: { stats: AppStats }) {
  const { days } = stats;
  const players = days.map((d) => ({ day: d.day, values: byProvider(d.players) }));
  const seen = PROVIDERS.filter((p) => players.some((d) => d.values[p.key] > 0));
  const tiles = [
    ["Players now", count(stats.players_now)],
    ["Most players at once", count(Math.max(0, ...days.map((d) => d.peak_players)))],
    ["Rooms created", count(days.reduce((n, d) => n + d.rooms, 0))],
    ["Game data sent", bytes(days.reduce((n, d) => n + d.bytes, 0))],
  ];
  const single = (color: string): Series[] => [{ key: "value", label: "", color }];

  return (
    <>
      <dl className="tiles">{tiles.map(([label, value]) => <div className="card" key={label}><dt>{label}</dt><dd>{value}</dd></div>)}</dl>
      <DailyChart
        title="Daily players"
        note={`Distinct players who used the lobby${seen.length === 1 ? `. All signed in with: ${seen[0].label}` : ", by sign-in method"}. Days are UTC.`}
        points={players}
        series={seen.length > 0 ? seen : PROVIDERS.slice(0, 1)}
        format={count}
      />
      <DailyChart title="Most players at once" points={days.map((d) => ({ day: d.day, values: { value: d.peak_players } }))} series={single("var(--series-1)")} format={count} />
      <DailyChart title="Game data sent" note="Sent by relays to players. Acknowledgements and resends are not included." points={days.map((d) => ({ day: d.day, values: { value: d.bytes } }))} series={single("var(--series-1)")} format={bytes} base={1024} />
      <div className="grid">
        <BarList title="Disconnects" items={totals(days, "disconnects")} empty="No disconnects." />
        <BarList title="Rejected connections" items={totals(days, "rejected")} empty="No rejected connections." />
        <BarList title="Limits hit" items={totals(days, "limit_hits")} empty="No limits hit." />
      </div>
      <section className="card">
        <h2>Players who hit limits most</h2>
        <p className="muted chart-note">Covers at most the last 30 days. Player IDs are deleted after that.</p>
        {stats.limited_players.length === 0 ? <p className="muted">No player hit a limit.</p> : (
          <div className="table-scroll"><table>
            <thead><tr><th>Player</th><th className="number">Limits hit</th></tr></thead>
            <tbody>{stats.limited_players.map((p) => <tr key={p.player}><td className="mono">{p.player}</td><td className="number">{p.hits.toLocaleString("en")}</td></tr>)}</tbody>
          </table></div>
        )}
      </section>
      <details className="card">
        <summary>Show daily numbers as a table</summary>
        <div className="table-scroll"><table>
          <thead><tr><th>Day</th>{seen.length > 1 && seen.map((p) => <th className="number" key={p.key}>{p.label}</th>)}{["Players", "Most at once", "Rooms", "Data sent", "Logins", "Tickets", "Bans"].map((h) => <th className="number" key={h}>{h}</th>)}</tr></thead>
          <tbody>{[...days].reverse().map((d) => (
            <tr key={d.day}>
              <td>{d.day}</td>
              {seen.length > 1 && seen.map((p) => <td className="number" key={p.key}>{count(byProvider(d.players)[p.key] ?? 0)}</td>)}
              {[count(sum(d.players)), count(d.peak_players), count(d.rooms), bytes(d.bytes), count(sum(d.logins)), count(sum(d.tickets)), count(d.bans)].map((v, i) => <td className="number" key={i}>{v}</td>)}
            </tr>
          ))}</tbody>
        </table></div>
      </details>
    </>
  );
}
