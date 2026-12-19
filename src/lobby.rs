use std::fmt;

use chrono::Utc;
use serde_json::{Value, json};

pub(crate) const FOOTER_PREFIX: &str = "PULSAR ";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Region {
    Australia,
    Europe,
    UnitedStates,
}

impl Region {
    pub(crate) const ALL: [Self; 3] = [Self::Australia, Self::Europe, Self::UnitedStates];

    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::Australia => "au",
            Self::Europe => "eu",
            Self::UnitedStates => "us",
        }
    }

    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::Australia => "🇦🇺 Australia",
            Self::Europe => "🇪🇺 Europe",
            Self::UnitedStates => "🇺🇸 United States",
        }
    }
}

impl fmt::Display for Region {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Snapshot {
    pub(crate) region: Region,
    pub(crate) rooms: Option<Vec<Room>>,
}

#[derive(Default)]
pub struct Lobby {
    australia: Option<Vec<Room>>,
    europe: Option<Vec<Room>>,
    united_states: Option<Vec<Room>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Room {
    pub(crate) name: String,
    pub(crate) humans: Option<u32>,
    pub(crate) max: Option<u32>,
    pub(crate) occupancy: Option<u32>,
    pub(crate) ship: Option<String>,
    pub(crate) private: Option<bool>,
    pub(crate) steam: bool,
}

impl Lobby {
    fn slot_mut(&mut self, region: Region) -> &mut Option<Vec<Room>> {
        match region {
            Region::Australia => &mut self.australia,
            Region::Europe => &mut self.europe,
            Region::UnitedStates => &mut self.united_states,
        }
    }

    pub(crate) fn slot(&self, region: Region) -> Option<&Vec<Room>> {
        match region {
            Region::Australia => self.australia.as_ref(),
            Region::Europe => self.europe.as_ref(),
            Region::UnitedStates => self.united_states.as_ref(),
        }
    }

    pub fn update(&mut self, snapshot: Snapshot) -> bool {
        let slot = self.slot_mut(snapshot.region);
        if *slot == snapshot.rooms {
            return false;
        }
        *slot = snapshot.rooms;
        true
    }

    pub fn render(&self, version: &str) -> Value {
        let footer = format!(
            "{FOOTER_PREFIX}{version} · Updated {} UTC",
            Utc::now().format("%Y-%m-%d %H:%M")
        );

        let embeds = Region::ALL.map(|region| {
            let title = region.title();
            let budget = 6000 / Region::ALL.len() - units(title) - units(&footer);
            let description = match self.slot(region) {
                None => "Region data unavailable.".to_owned(),
                Some(rooms) => listing(rooms, budget),
            };
            json!({"title": title, "color": 0x0034_98db, "description": description, "footer": {"text": footer}})
        });

        json!({"embeds": embeds, "allowed_mentions": {"parse": []}})
    }
}

fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

fn count(value: Option<impl ToString>) -> String {
    value.map_or_else(|| "?".into(), |n| n.to_string())
}

impl Room {
    pub(crate) fn humans(&self) -> Option<u32> {
        self.humans.filter(|&h| self.max.is_none_or(|m| h <= m))
    }

    pub(crate) fn occupied(&self) -> Option<u32> {
        self.occupancy
            .filter(|&n| self.max.is_none_or(|m| n <= m) && self.humans.is_none_or(|h| h <= n))
    }

    fn line(&self) -> String {
        let lock = if self.private == Some(true) {
            "🔒 "
        } else {
            ""
        };
        let steam = if self.steam { "S" } else { "·" };

        let mut line = format!(
            "**{}/{}** — **{}** — {lock}{steam} ",
            count(self.occupied()),
            count(self.max),
            ship_label(self.ship.as_deref())
        );

        let mut width = 0;
        for c in self.name.chars() {
            let escape = "\\*_~`|><[]()".contains(c);
            width += c.len_utf16() + usize::from(escape);

            if width > 256 {
                line.push('…');
                break;
            }

            if escape {
                line.push('\\');
            }
            line.push(if c.is_control() { ' ' } else { c });
        }
        line
    }
}

fn listing(rooms: &[Room], budget: usize) -> String {
    let humans: Option<u64> = rooms.iter().map(|r| r.humans().map(u64::from)).sum();
    let bots: Option<u64> = rooms
        .iter()
        .map(|r| Some(u64::from(r.occupied()? - r.humans()?)))
        .sum();

    let total = rooms.len();

    let summary = |shown| {
        format!(
            "Shown {shown}/{total} games · Humans {} · Bots {}",
            count(humans),
            count(bots)
        )
    };

    let mut used = units(&summary(total)) + 1;
    let mut lines = Vec::new();

    for room in rooms {
        let line = room.line();
        used += units(&line) + 1;
        if used > budget {
            break;
        }
        lines.push(line);
    }

    let header = summary(lines.len());
    if rooms.is_empty() {
        lines.push("No games listed.".to_owned());
    }

    format!("{header}\n\n{}", lines.join("\n"))
}

fn ship_label(ship: Option<&str>) -> &'static str {
    match ship {
        Some("E_INTREPID") => "Intrepid",
        Some("E_INTREPID_SC") => "Intrepid SC",
        Some("E_ROLAND") => "Roland",
        Some("E_DESTROYER") => "W.D. Destroyer",
        Some("E_ANNIHILATOR") => "W.D. Annihilator",
        Some("E_CARRIER") => "Carrier",
        Some("E_WDCRUISER") => "W.D. Cruiser",
        Some("E_STARGAZER") => "Stargazer",
        Some("E_OUTRIDER") => "Outrider",
        Some("E_ALCHEMIST") => "Alchemist",
        Some("E_FLUFFY_DELIVERY") => "Fluffy One",
        Some("E_FLUFFY_TWO") => "Fluffy Two",
        Some("E_ABYSS_PLAYERSHIP") => "URV-500",
        Some("E_CIVILIAN_STARTING_SHIP") => "SunCircler Nomad 5",
        Some("OLDWARS_HUMAN") => "Interceptor",
        Some("OLDWARS_SYLVASSI") => "Sylvassi Swordship",
        Some("E_POLYTECH_SHIP") => "Paladin",
        _ => "N/A",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn room(name: &str) -> Room {
        Room {
            name: name.to_owned(),
            humans: Some(1),
            max: Some(4),
            occupancy: Some(2),
            ship: Some("E_INTREPID".to_owned()),
            private: Some(false),
            steam: true,
        }
    }

    #[test]
    fn updates_are_per_region_and_unavailable_clears() {
        let mut lobby = Lobby::default();
        assert!(!lobby.update(Snapshot {
            region: Region::Australia,
            rooms: None,
        }));
        let rooms = vec![room("Alpha")];
        assert!(lobby.update(Snapshot {
            region: Region::Australia,
            rooms: Some(rooms.clone()),
        }));
        assert!(lobby.update(Snapshot {
            region: Region::Europe,
            rooms: Some(vec![room("Beta")]),
        }));
        assert!(!lobby.update(Snapshot {
            region: Region::Australia,
            rooms: Some(rooms),
        }));

        let payload = lobby.render("v1.2.10_1.104");
        let embeds = payload["embeds"].as_array().unwrap();
        assert_eq!(embeds.len(), 3);
        let au = embeds[0]["description"].as_str().unwrap();
        let eu = embeds[1]["description"].as_str().unwrap();
        let us = embeds[2]["description"].as_str().unwrap();
        assert!(au.contains("Alpha"));
        assert!(eu.contains("Beta"));
        assert_eq!(us, "Region data unavailable.");

        assert!(lobby.update(Snapshot {
            region: Region::Australia,
            rooms: None,
        }));
        let payload = lobby.render("v1.2.10_1.104");
        assert_eq!(
            payload["embeds"][0]["description"],
            "Region data unavailable."
        );
        assert!(
            payload["embeds"][1]["description"]
                .as_str()
                .unwrap()
                .contains("Beta")
        );
    }
}
