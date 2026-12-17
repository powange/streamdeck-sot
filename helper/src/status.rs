//! The status file read by the Stream Deck plugin: `<status dir>/status.json`, format version 1 (documented in the
//! plugin's README and src/server-status.ts). Written atomically, refreshed at least every 5 s.

use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Game {
    Closed,
    Launching,
    Menu,
    InGame,
}

impl Game {
    fn as_str(self) -> &'static str {
        match self {
            Game::Closed => "closed",
            Game::Launching => "launching",
            Game::Menu => "menu",
            Game::InGame => "in-game",
        }
    }
}

/// What the plugin is told, and since when the player is on the current server.
pub struct Published {
    pub game: Game,
    pub host: Option<String>,
    pub server: Option<(String, u16)>,
    pub region: Option<String>,
    /// Identity and the time it was first published: kept through a false exit to the menu, reset by a new server.
    identity_since: Option<((String, u16), SystemTime)>,
    /// Set when the capture cannot run at all (no administrator rights).
    pub error: Option<&'static str>,
}

impl Default for Published {
    fn default() -> Self {
        Self::new()
    }
}

impl Published {
    pub fn new() -> Self {
        Published { game: Game::Closed, host: None, server: None, region: None, identity_since: None, error: None }
    }

    pub fn closed(&mut self) {
        *self = Self::new();
    }

    pub fn launching(&mut self) {
        self.game = Game::Launching;
        self.host = None;
        self.server = None;
    }

    pub fn menu(&mut self) {
        self.game = Game::Menu;
        self.host = None;
        self.server = None;
    }

    /// In game on `host`, with the identity once resolved. `region_of` is only called for a new identity.
    pub fn in_game(&mut self, host: String, session: Option<(String, u16)>, now: SystemTime, region_of: impl Fn(&str) -> Option<String>) {
        self.game = Game::InGame;
        self.host = Some(host);
        self.set_server(session, now, region_of);
    }

    /// No host this window but within the grace: only complete a missing identity.
    pub fn holding(&mut self, session: Option<(String, u16)>, now: SystemTime, region_of: impl Fn(&str) -> Option<String>) {
        if self.game == Game::InGame && self.server.is_none() && session.is_some() {
            self.set_server(session, now, region_of);
        }
    }

    fn set_server(&mut self, session: Option<(String, u16)>, now: SystemTime, region_of: impl Fn(&str) -> Option<String>) {
        if let Some(key) = &session {
            let known = matches!(&self.identity_since, Some((known, _)) if known == key);
            if !known {
                self.identity_since = Some((key.clone(), now));
                self.region = region_of(&key.0);
            }
        }
        self.server = session;
    }

    pub fn to_json(&self, now: SystemTime) -> Value {
        let server = self.server.as_ref().map(|(ip, port)| {
            let since = self.identity_since.as_ref().map(|(_, at)| iso8601(*at));
            json!({ "ip": ip, "port": port, "since": since, "region": self.region })
        });
        let mut value = json!({
            "version": 1,
            "updatedAt": iso8601(now),
            "game": self.game.as_str(),
            "host": self.host,
            "server": server,
        });
        if let Some(error) = self.error {
            value["error"] = json!(error);
        }
        value
    }
}

/// Writes `status.json` in `dir` atomically: temporary file, then rename over the old one.
pub fn write_status(dir: &Path, value: &Value) -> std::io::Result<()> {
    fs::create_dir_all(dir)?;
    let tmp = dir.join("status.json.tmp");
    fs::write(&tmp, serde_json::to_vec_pretty(value).unwrap_or_default())?;
    let target = dir.join("status.json");
    // The plugin may be reading the file at that instant: retry once.
    fs::rename(&tmp, &target).or_else(|_| {
        std::thread::sleep(std::time::Duration::from_millis(50));
        fs::rename(&tmp, &target)
    })
}

/// "2026-12-17T20:00:00Z" (UTC, whole seconds).
pub fn iso8601(time: SystemTime) -> String {
    let secs = time.duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let (days, rem) = (secs / 86_400, secs % 86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3_600,
        rem % 3_600 / 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn iso8601_formats_utc() {
        assert_eq!(iso8601(UNIX_EPOCH), "1970-01-01T00:00:00Z");
        assert_eq!(iso8601(UNIX_EPOCH + Duration::from_secs(1_798_761_600)), "2027-01-01T00:00:00Z");
        assert_eq!(iso8601(UNIX_EPOCH + Duration::from_secs(951_782_400 + 3_723)), "2000-02-29T01:02:03Z");
    }

    #[test]
    fn since_survives_a_false_exit_and_resets_on_a_new_server() {
        let t0 = UNIX_EPOCH + Duration::from_secs(1_000_000);
        let region = |_: &str| Some("westeurope".to_string());
        let mut published = Published::new();
        published.in_game("1.1.1.1".into(), None, t0, region);
        assert!(published.server.is_none());
        published.in_game("1.1.1.1".into(), Some(("20.33.49.115".into(), 31260)), t0, region);
        published.menu();
        published.in_game("1.1.1.1".into(), Some(("20.33.49.115".into(), 31260)), t0 + Duration::from_secs(60), region);
        let json = published.to_json(t0 + Duration::from_secs(61));
        assert_eq!(json["server"]["since"], iso8601(t0));
        assert_eq!(json["server"]["region"], "westeurope");
        assert_eq!(json["game"], "in-game");

        published.in_game("2.2.2.2".into(), Some(("40.74.21.9".into(), 30418)), t0 + Duration::from_secs(120), region);
        let json = published.to_json(t0 + Duration::from_secs(121));
        assert_eq!(json["server"]["since"], iso8601(t0 + Duration::from_secs(120)));
    }

    #[test]
    fn closed_writes_nulls_and_no_error() {
        let json = Published::new().to_json(UNIX_EPOCH);
        assert_eq!(json["version"], 1);
        assert_eq!(json["game"], "closed");
        assert!(json["server"].is_null());
        assert!(json.get("error").is_none());
    }
}
