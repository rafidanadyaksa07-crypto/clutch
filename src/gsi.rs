//! Counter-Strike 2 kills through Valve's Game State Integration: the game itself posts its state
//! to this address on the same PC.
use crate::{clip::Event, config::{Config, GSI_PORT}, games, util::{self, Result}};
use serde_json::Value;
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    path::PathBuf,
    time::Duration,
};

const FILE: &str = "gamestate_integration_clutch.cfg";

#[derive(Default)]
pub struct Tracker { over: bool, map: String, kills: Option<i64>, deaths: i64, aced: bool }

impl Tracker {
    pub fn update(&mut self, v: &Value) -> Vec<Event> {
        let mut out = self.player(v);
        let s = |p: &str| v.pointer(p).and_then(Value::as_str).unwrap_or("");
        let over = s("/round/phase") == "over";
        if over && !self.over {
            let me = s("/provider/steamid") == s("/player/steamid");
            let won = me && !s("/round/win_team").is_empty() && s("/round/win_team") == s("/player/team");
            out.push(if won { Event::RoundWon } else { Event::RoundLost });
        }
        self.over = over;
        out
    }

    fn player(&mut self, v: &Value) -> Vec<Event> {
        let s = |p: &str| v.pointer(p).and_then(Value::as_str).unwrap_or("");
        let n = |p: &str| v.pointer(p).and_then(Value::as_i64);
        // While spectating, "player" is somebody else.
        if s("/provider/steamid").is_empty() || s("/provider/steamid") != s("/player/steamid") { return vec![] }
        let (Some(kills), Some(deaths)) = (n("/player/match_stats/kills"), n("/player/match_stats/deaths")) else {
            self.kills = None;
            return vec![];
        };
        let round = n("/player/state/round_kills").unwrap_or(0);
        let mut out = Vec::new();
        if let Some(prev) = self.kills && self.map == s("/map/name") {
            out.extend((prev..kills).map(|_| Event::Kill));
            if round >= 5 && !self.aced && kills > prev { out.push(Event::Ace) }
            if deaths > self.deaths { out.push(Event::Death) }
        }
        self.aced = round >= 5;
        self.map = s("/map/name").into();
        self.kills = Some(kills);
        self.deaths = deaths;
        out
    }
}

fn read_body(stream: &TcpStream) -> Result<Vec<u8>> {
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    let mut r = BufReader::new(stream.take(1 << 20));
    let mut len = 0;
    loop {
        let mut line = String::new();
        if r.read_line(&mut line)? == 0 { return Err("closed".into()) }
        if line.trim().is_empty() { break }
        if let Some((k, v)) = line.split_once(':') && k.eq_ignore_ascii_case("content-length") { len = v.trim().parse()? }
    }
    if len > 1 << 20 { return Err("too large".into()) }
    let mut body = vec![0; len];
    r.read_exact(&mut body)?;
    Ok(body)
}

/// Waits for the game; uses no CPU while nothing arrives. Only reachable from this PC.
pub fn serve(token: String, on_event: impl Fn(Event)) {
    let listener = match TcpListener::bind((Ipv4Addr::LOCALHOST, GSI_PORT)) {
        Ok(l) => l,
        Err(e) => return util::log(&format!("Counter-Strike events unavailable, port {GSI_PORT}: {e}")),
    };
    let mut tracker = Tracker::default();
    for mut stream in listener.incoming().flatten() {
        let body = read_body(&stream);
        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        let Some(v) = body.ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) else { continue };
        if v.pointer("/auth/token").and_then(Value::as_str) != Some(&token) { continue }
        tracker.update(&v).into_iter().for_each(&on_event);
    }
}

pub fn cs2_cfg_dir() -> Option<PathBuf> {
    games::steam_libraries().into_iter()
        .map(|l| l.join(r"steamapps\common\Counter-Strike Global Offensive\game\csgo\cfg")).find(|p| p.is_dir())
}
/// An older file without round results counts as missing, so it gets offered again.
pub fn installed() -> bool {
    cs2_cfg_dir().and_then(|d| fs::read_to_string(d.join(FILE)).ok()).is_some_and(|t| t.contains("\"round\""))
}

/// Adds the settings file that tells Counter-Strike 2 to report its state.
pub fn install(cfg: &Config) -> Result<()> {
    let dir = cs2_cfg_dir().ok_or("Counter-Strike 2 was not found in your Steam libraries.")?;
    fs::write(dir.join(FILE), format!(r#""Clutch"
{{
    "uri" "http://127.0.0.1:{GSI_PORT}"
    "timeout" "2.0"
    "buffer" "0.1"
    "throttle" "0.2"
    "heartbeat" "30.0"
    "auth" {{ "token" "{}" }}
    "data"
    {{
        "provider" "1"
        "map" "1"
        "round" "1"
        "player_id" "1"
        "player_state" "1"
        "player_match_stats" "1"
    }}
}}
"#, cfg.gsi_token))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn state(player: &str, map: &str, kills: i64, deaths: i64, round: i64) -> Value {
        json!({"provider": {"steamid": "me"}, "map": {"name": map}, "player": {"steamid": player,
            "match_stats": {"kills": kills, "deaths": deaths}, "state": {"round_kills": round}}})
    }

    #[test]
    fn counts_only_my_new_kills() {
        let mut t = Tracker::default();
        assert_eq!(t.update(&state("me", "de_dust2", 7, 1, 0)), []); // joined mid-match
        assert_eq!(t.update(&state("me", "de_dust2", 8, 1, 1)), [Event::Kill]);
        assert_eq!(t.update(&state("mate", "de_dust2", 20, 9, 3)), []);
        assert_eq!(t.update(&state("me", "de_dust2", 10, 2, 3)), [Event::Kill, Event::Kill, Event::Death]);
        assert_eq!(t.update(&state("me", "de_mirage", 12, 0, 0)), []); // new match
        assert_eq!(t.update(&json!({})), []);
    }

    #[test]
    fn ace_is_reported_once() {
        let mut t = Tracker::default();
        t.update(&state("me", "a", 4, 0, 4));
        assert_eq!(t.update(&state("me", "a", 5, 0, 5)), [Event::Kill, Event::Ace]);
        assert_eq!(t.update(&state("me", "a", 6, 0, 6)), [Event::Kill]);
    }

    #[test]
    fn round_end() {
        let mut t = Tracker::default();
        let end = |player: &str, winner: &str, kills: i64| {
            let mut v = state(player, "a", kills, 0, 1);
            v["round"] = json!({"phase": "over", "win_team": winner});
            v["player"]["team"] = json!("CT");
            v
        };
        t.update(&state("me", "a", 1, 0, 0));
        assert_eq!(t.update(&end("me", "CT", 2)), [Event::Kill, Event::RoundWon]);
        assert_eq!(t.update(&end("me", "CT", 2)), []); // still the same round end
        t.update(&state("me", "a", 2, 0, 0));
        assert_eq!(t.update(&end("me", "T", 2)), [Event::RoundLost]);
        t.update(&state("me", "a", 2, 0, 0));
        assert_eq!(t.update(&end("mate", "CT", 9)), [Event::RoundLost]); // dead and spectating
    }
}
