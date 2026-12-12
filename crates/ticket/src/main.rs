//! `nodetunnel-ticket keygen` / `nodetunnel-ticket sign …`
//!
//! A small tool for self-hosters and tests: make an issuer keypair and sign
//! tickets by hand. A real lobby uses the library directly.

use std::process::ExitCode;
use std::time::Duration;

use nodetunnel_ticket::{generate_keypair, Limits, RoomGrant, SigningKey, TicketRequest, Trust};

const USAGE: &str = "\
usage:
  nodetunnel-ticket keygen
  nodetunnel-ticket sign --key <k4.secret…|env:VAR> --issuer <name> --relay <RELAY_ID>
                         --app <app_id> [--player <id>] [--room create|<code>]
                         [--trust anonymous|account|attested|platform_owner] [--ttl <seconds>]
                         [--bandwidth <bytes/s>] [--room-size <n>] [--host true|false]
                         [--host-public true|false]";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("keygen") => keygen(),
        Some("sign") => sign(&args[1..]),
        _ => Err(USAGE.to_string()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn keygen() -> Result<(), String> {
    let (secret, public) = generate_keypair().map_err(|e| e.to_string())?;
    println!("# Keep the secret key in the lobby only. Give relays the public key:");
    println!("#   TICKET_ISSUERS=<issuer-name>:{public}");
    println!("secret={secret}");
    println!("public={public}");
    Ok(())
}

fn sign(args: &[String]) -> Result<(), String> {
    let mut key = None;
    let mut issuer = None;
    let mut relay = None;
    let mut app = None;
    let mut player = "anonymous:cli".to_string();
    let mut room = RoomGrant::Any;
    let mut trust = Trust::Anonymous;
    let mut ttl = 300u64;
    let mut limits = Limits::default();
    let flag_bool = |v: &str| v.parse::<bool>().map_err(|_| format!("expected true or false, got `{v}`"));

    let mut it = args.iter();
    while let Some(flag) = it.next() {
        let value = it.next().ok_or_else(|| format!("{flag} needs a value\n{USAGE}"))?.clone();
        match flag.as_str() {
            "--key" => key = Some(value),
            "--issuer" => issuer = Some(value),
            "--relay" => relay = Some(value),
            "--app" => app = Some(value),
            "--player" => player = value,
            "--room" => room = if value == "create" { RoomGrant::Create } else { RoomGrant::Join(value) },
            "--trust" => trust = Trust::parse(&value).ok_or_else(|| format!("unknown trust `{value}`"))?,
            "--ttl" => ttl = value.parse().map_err(|_| format!("bad --ttl `{value}`"))?,
            "--bandwidth" => limits.bandwidth_bytes_per_sec = Some(value.parse().map_err(|_| format!("bad --bandwidth `{value}`"))?),
            "--room-size" => limits.max_room_size = Some(value.parse().map_err(|_| format!("bad --room-size `{value}`"))?),
            "--host" => limits.can_host = Some(flag_bool(&value)?),
            "--host-public" => limits.can_host_public = Some(flag_bool(&value)?),
            _ => return Err(format!("unknown flag {flag}\n{USAGE}")),
        }
    }

    let missing = |name: &str| format!("missing {name}\n{USAGE}");
    let key = key.ok_or_else(|| missing("--key"))?;
    // Read the key from the environment so it stays out of shell history.
    let key = match key.strip_prefix("env:") {
        Some(var) => std::env::var(var).map_err(|_| format!("environment variable {var} is not set"))?,
        None => key,
    };
    let signer = SigningKey::new(&issuer.ok_or_else(|| missing("--issuer"))?, &key).map_err(|e| e.to_string())?;
    let token = signer
        .sign(&TicketRequest {
            audience: relay.ok_or_else(|| missing("--relay"))?,
            player,
            app: app.ok_or_else(|| missing("--app"))?,
            room,
            trust,
            limits,
            ttl: Duration::from_secs(ttl),
        })
        .map_err(|e| e.to_string())?;
    println!("{token}");
    Ok(())
}
