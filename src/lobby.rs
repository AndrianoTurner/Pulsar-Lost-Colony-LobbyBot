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

        json!({
            "embeds": embeds,
            "allowed_mentions": {"parse": []}
        })
    }

    pub fn presence_activity(&self) -> String {
        let mut games: u64 = 0;
        let mut players: Option<u64> = Some(0);
        let mut unavailable = 0usize;

        for region in Region::ALL {
            match self.slot(region) {
                None => unavailable += 1,
                Some(rooms) => {
                    for room in rooms {
                        games = games.saturating_add(1);
                        match (players, room.humans()) {
                            (Some(total), Some(humans)) => {
                                players = total.checked_add(u64::from(humans));
                            }
                            _ => players = None,
                        }
                    }
                }
            }
        }

        if unavailable == Region::ALL.len() {
            return "PULSAR: Lost Colony · lobby data unavailable".to_owned();
        }

        let game_label = if games == 1 { "game" } else { "games" };
        let players_text = match players {
            Some(1) => "1 player".to_owned(),
            Some(count) => format!("{count} players"),
            None => "? players".to_owned(),
        };
        let unavailable_text = match unavailable {
            0 => String::new(),
            1 => " · 1 region unavailable".to_owned(),
            count => format!(" · {count} regions unavailable"),
        };

        format!("{games} {game_label} · {players_text}{unavailable_text}")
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
        let steam = if self.steam { "🇸 " } else { "🔘 " };
        let lock = if self.private == Some(true) {
            "🔒 "
        } else {
            ""
        };

        let mut line = format!(
            "{steam}{lock}**{}/{} — {}** — ",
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
            "ℹ️ Showing {shown} of {total} games · {} players and {} bots online.",
            count(humans),
            count(bots)
        )
    };

    let mut used = units(&summary(total)) + 1;
    let mut lines = Vec::new();
    let mut shown = 0;

    for room in rooms {
        let line = room.line();
        used += units(&line) + 1;
        if used > budget {
            break;
        }
        lines.push(line);
        shown += 1;
    }

    if rooms.is_empty() {
        lines.push("No games listed.".to_owned());
    }

    format!("{}\n\n{}", lines.join("\n"), summary(shown))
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

    fn saturated_lobby() -> Lobby {
        let mut lobby = Lobby::default();
        for region in Region::ALL {
            let rooms = (0..200)
                .map(|i| Room {
                    name: format!("Game {i} {}", "x".repeat(240)),
                    ..room("unused")
                })
                .collect();
            assert!(lobby.update(Snapshot {
                region,
                rooms: Some(rooms),
            }));
        }
        lobby
    }

    #[test]
    fn render_has_blue_embeds_and_disabled_mentions() {
        let payload = Lobby::default().render("v1.2.10_1.104");
        assert_eq!(payload.as_object().unwrap().len(), 2);
        assert!(payload.get("content").is_none());
        assert_eq!(payload["allowed_mentions"], json!({"parse": []}));

        let embeds = payload["embeds"].as_array().unwrap();
        assert_eq!(embeds.len(), 3);
        let expected_titles = ["🇦🇺 Australia", "🇪🇺 Europe", "🇺🇸 United States"];
        for (embed, title) in embeds.iter().zip(expected_titles) {
            assert_eq!(embed["title"], title);
            assert_eq!(embed["color"].as_u64(), Some(0x0034_98db));
            let footer = embed["footer"]["text"].as_str().unwrap();
            assert!(footer.starts_with("PULSAR v1.2.10_1.104 · Updated "));
            assert!(footer.ends_with(" UTC"));
            assert!(units(footer) <= 2048);
            assert_eq!(embed["description"], "Region data unavailable.");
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

    #[test]
    fn room_icons_apply_steam_or_radio_button_then_lock() {
        let both = Room {
            name: "Soulless".to_owned(),
            max: Some(5),
            ship: Some("E_STARGAZER".to_owned()),
            private: Some(true),
            steam: true,
            ..room("unused")
        };
        assert_eq!(both.line(), "🇸 🔒 **2/5 — Stargazer** — Soulless");

        let steam_only = Room {
            private: Some(false),
            steam: true,
            ..room("Steam")
        };
        assert_eq!(steam_only.line(), "🇸 **2/4 — Intrepid** — Steam");

        let lock_only = Room {
            private: Some(true),
            steam: false,
            ..room("Lock")
        };
        assert_eq!(lock_only.line(), "🔘 🔒 **2/4 — Intrepid** — Lock");

        let no_flags = Room {
            private: Some(false),
            steam: false,
            ..room("Plain")
        };
        assert_eq!(no_flags.line(), "🔘 **2/4 — Intrepid** — Plain");

        let unknown_lock = Room {
            private: None,
            steam: false,
            ..room("Unknown")
        };
        assert_eq!(unknown_lock.line(), "🔘 **2/4 — Intrepid** — Unknown");

        let unknown_vis = Room {
            private: None,
            steam: true,
            ..room("SteamUnknown")
        };
        assert_eq!(unknown_vis.line(), "🇸 **2/4 — Intrepid** — SteamUnknown");

        let mut lobby = Lobby::default();
        assert!(lobby.update(Snapshot {
            region: Region::Australia,
            rooms: Some(vec![lock_only.clone(), no_flags.clone()]),
        }));
        let description = lobby.render("v1.2.10_1.104")["embeds"][0]["description"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(description.contains("🔘 🔒 **2/4 — Intrepid** — Lock"));
        assert!(description.contains("🔘 **2/4 — Intrepid** — Plain"));

        for entry in [
            both,
            steam_only,
            lock_only,
            no_flags,
            unknown_lock,
            unknown_vis,
        ] {
            assert!(!entry.line().contains('·'));
        }
    }

    #[test]
    fn room_name_escaping_multilingual_and_control_chars() {
        let escaped = room(r"A\*_~`|><[]() B");
        assert_eq!(
            escaped.line(),
            r"🇸 **2/4 — Intrepid** — A\\\*\_\~\`\|\>\<\[\]\(\) B"
        );

        let multilingual = room("Игра 日本語 🚀");
        assert_eq!(multilingual.line(), "🇸 **2/4 — Intrepid** — Игра 日本語 🚀");

        let control = room("Line\nBreak\u{0007}Tab\tEnd");
        assert_eq!(control.line(), "🇸 **2/4 — Intrepid** — Line Break Tab End");
    }

    #[test]
    fn room_name_truncation_counts_escapes() {
        let long = Room {
            name: "a".repeat(300),
            ..room("unused")
        };
        let line = long.line();
        assert!(line.ends_with(&format!("{}…", "a".repeat(256))));
        assert_eq!(line.matches('a').count(), 256);

        let escaped = Room {
            name: "*".repeat(200),
            ..room("unused")
        };
        let line = escaped.line();
        assert!(line.ends_with(&format!("{}…", "\\*".repeat(128))));
        assert_eq!(line.matches("\\*").count(), 128);
    }

    #[test]
    fn unknown_and_inconsistent_counts_stay_unknown() {
        let missing = Room {
            humans: None,
            max: None,
            occupancy: None,
            ship: None,
            ..room("Missing")
        };
        assert_eq!(missing.humans(), None);
        assert_eq!(missing.occupied(), None);
        assert_eq!(missing.line(), "🇸 **?/? — N/A** — Missing");

        let bad_humans = Room {
            humans: Some(5),
            occupancy: Some(2),
            max: Some(4),
            ..room("BadHumans")
        };
        assert_eq!(bad_humans.humans(), None);
        assert_eq!(bad_humans.occupied(), None);
        assert_eq!(bad_humans.line(), "🇸 **?/4 — Intrepid** — BadHumans");

        let bad_occupancy = Room {
            humans: Some(3),
            occupancy: Some(2),
            max: Some(4),
            ..room("BadOccupancy")
        };
        assert_eq!(bad_occupancy.humans(), Some(3));
        assert_eq!(bad_occupancy.occupied(), None);
        assert_eq!(bad_occupancy.line(), "🇸 **?/4 — Intrepid** — BadOccupancy");

        let mut lobby = Lobby::default();
        assert!(lobby.update(Snapshot {
            region: Region::Europe,
            rooms: Some(vec![missing, bad_humans]),
        }));
        let payload = lobby.render("v1.2.10_1.104");
        let description = payload["embeds"][1]["description"].as_str().unwrap();
        assert!(description.ends_with("ℹ️ Showing 2 of 2 games · ? players and ? bots online."));

        assert!(lobby.update(Snapshot {
            region: Region::Europe,
            rooms: Some(vec![bad_occupancy]),
        }));
        let payload = lobby.render("v1.2.10_1.104");
        let description = payload["embeds"][1]["description"].as_str().unwrap();
        assert!(description.ends_with("ℹ️ Showing 1 of 1 games · 3 players and ? bots online."));
    }

    #[test]
    fn summary_is_at_bottom_and_counts_all_rooms_before_truncation() {
        let mut lobby = Lobby::default();
        let rooms = vec![room("Alpha"), room("Beta")];
        assert!(lobby.update(Snapshot {
            region: Region::Australia,
            rooms: Some(rooms),
        }));
        let payload = lobby.render("v1.2.10_1.104");
        let description = payload["embeds"][0]["description"].as_str().unwrap();
        assert_eq!(
            description,
            "🇸 **2/4 — Intrepid** — Alpha\n🇸 **2/4 — Intrepid** — Beta\n\nℹ️ Showing 2 of 2 games · 2 players and 2 bots online."
        );
        assert_eq!(description.matches("ℹ️").count(), 1);

        let many: Vec<Room> = (0..100)
            .map(|i| Room {
                name: format!("Game {i} {}", "x".repeat(200)),
                ..room("unused")
            })
            .collect();
        assert!(lobby.update(Snapshot {
            region: Region::Australia,
            rooms: Some(many),
        }));
        let payload = lobby.render("v1.2.10_1.104");
        let description = payload["embeds"][0]["description"].as_str().unwrap();
        let shown = description
            .lines()
            .filter(|line| line.starts_with("🇸 "))
            .count();
        assert!(shown > 0 && shown < 100);
        assert!(description.ends_with(&format!(
            "ℹ️ Showing {shown} of 100 games · 100 players and 100 bots online."
        )));
    }

    #[test]
    fn empty_region_is_distinct_from_unavailable() {
        let mut lobby = Lobby::default();
        assert!(lobby.update(Snapshot {
            region: Region::Australia,
            rooms: Some(Vec::new()),
        }));
        let payload = lobby.render("v1.2.10_1.104");
        let embeds = payload["embeds"].as_array().unwrap();
        assert_eq!(
            embeds[0]["description"],
            "No games listed.\n\nℹ️ Showing 0 of 0 games · 0 players and 0 bots online."
        );
        assert_eq!(embeds[1]["description"], "Region data unavailable.");
        assert_eq!(embeds[2]["description"], "Region data unavailable.");
        assert_ne!(embeds[0]["description"], embeds[1]["description"]);
    }

    #[test]
    fn rendered_payload_fits_discord_limits() {
        let payload = saturated_lobby().render("v1.2.10_1.104");
        assert_eq!(payload.as_object().unwrap().len(), 2);
        assert!(payload.get("content").is_none());
        assert_eq!(payload["allowed_mentions"], json!({"parse": []}));

        let embeds = payload["embeds"].as_array().unwrap();
        assert_eq!(embeds.len(), 3);
        let mut total = 0;
        for embed in embeds {
            let title = embed["title"].as_str().unwrap();
            let description = embed["description"].as_str().unwrap();
            let footer = embed["footer"]["text"].as_str().unwrap();
            assert!(units(title) <= 256);
            assert!(units(description) <= 4096);
            assert!(units(footer) <= 2048);
            assert!(description.contains("ℹ️ Showing "));
            assert!(description.contains("of 200 games · 200 players and 200 bots online."));
            total += units(title) + units(description) + units(footer);
        }
        assert!(total <= 6000);
    }

    fn set_regions(lobby: &mut Lobby, regions: [Option<Vec<Room>>; 3]) {
        for (region, rooms) in Region::ALL.into_iter().zip(regions) {
            lobby.update(Snapshot { region, rooms });
        }
    }

    #[test]
    fn presence_activity_reports_unavailable_when_all_regions_missing() {
        let activity = Lobby::default().presence_activity();
        assert_eq!(activity, "PULSAR: Lost Colony · lobby data unavailable");
        assert!(activity.chars().count() < 128);
    }

    #[test]
    fn presence_activity_counts_games_and_players_without_bots() {
        let mut lobby = Lobby::default();
        set_regions(
            &mut lobby,
            [
                Some(vec![room("Alpha")]),
                Some(vec![
                    Room {
                        humans: Some(3),
                        occupancy: Some(4),
                        max: Some(4),
                        ..room("Beta")
                    },
                    Room {
                        humans: Some(4),
                        occupancy: Some(4),
                        max: Some(4),
                        ..room("Gamma")
                    },
                ]),
                Some(vec![]),
            ],
        );
        assert_eq!(lobby.presence_activity(), "3 games · 8 players");

        let mut bots = Lobby::default();
        set_regions(
            &mut bots,
            [
                Some(vec![Room {
                    humans: Some(1),
                    occupancy: Some(4),
                    max: Some(4),
                    ..room("Humans")
                }]),
                Some(vec![Room {
                    humans: Some(0),
                    occupancy: Some(3),
                    max: Some(4),
                    ..room("Bots")
                }]),
                Some(vec![]),
            ],
        );
        assert_eq!(bots.presence_activity(), "2 games · 1 player");
    }

    #[test]
    fn presence_activity_uses_singular_and_plural_labels() {
        let mut lobby = Lobby::default();
        set_regions(
            &mut lobby,
            [
                Some(vec![Room {
                    humans: Some(1),
                    occupancy: Some(4),
                    max: Some(4),
                    ..room("Solo")
                }]),
                Some(vec![]),
                Some(vec![]),
            ],
        );
        assert_eq!(lobby.presence_activity(), "1 game · 1 player");

        let mut empty = Lobby::default();
        set_regions(&mut empty, [Some(vec![]), Some(vec![]), Some(vec![])]);
        assert_eq!(empty.presence_activity(), "0 games · 0 players");
    }

    #[test]
    fn presence_activity_marks_unknown_or_inconsistent_players_unknown() {
        let mut missing = Lobby::default();
        set_regions(
            &mut missing,
            [
                Some(vec![
                    room("Known"),
                    Room {
                        humans: None,
                        max: Some(4),
                        occupancy: Some(2),
                        ..room("Missing")
                    },
                ]),
                Some(vec![]),
                Some(vec![]),
            ],
        );
        assert_eq!(missing.presence_activity(), "2 games · ? players");

        let mut inconsistent = Lobby::default();
        set_regions(
            &mut inconsistent,
            [
                Some(vec![Room {
                    humans: Some(5),
                    max: Some(4),
                    occupancy: Some(2),
                    ..room("Inconsistent")
                }]),
                Some(vec![]),
                Some(vec![]),
            ],
        );
        assert_eq!(inconsistent.presence_activity(), "1 game · ? players");
    }

    #[test]
    fn presence_activity_reports_unavailable_regions() {
        let mut one = Lobby::default();
        set_regions(
            &mut one,
            [
                Some(vec![
                    room("Alpha"),
                    Room {
                        humans: Some(3),
                        max: Some(4),
                        occupancy: Some(3),
                        ..room("Beta")
                    },
                ]),
                None,
                Some(vec![]),
            ],
        );
        assert_eq!(
            one.presence_activity(),
            "2 games · 4 players · 1 region unavailable"
        );

        let mut two = Lobby::default();
        set_regions(
            &mut two,
            [
                Some(vec![Room {
                    humans: Some(1),
                    max: Some(4),
                    occupancy: Some(1),
                    ..room("Alpha")
                }]),
                None,
                None,
            ],
        );
        assert_eq!(
            two.presence_activity(),
            "1 game · 1 player · 2 regions unavailable"
        );

        let mut unknown = Lobby::default();
        set_regions(
            &mut unknown,
            [
                Some(vec![Room {
                    humans: None,
                    max: Some(4),
                    occupancy: Some(2),
                    ..room("Unknown")
                }]),
                None,
                Some(vec![]),
            ],
        );
        assert_eq!(
            unknown.presence_activity(),
            "1 game · ? players · 1 region unavailable"
        );
    }

    #[test]
    fn presence_activity_omits_room_names_and_sensitive_data() {
        let mut lobby = Lobby::default();
        let secret = Room {
            name: "SecretRoom steam:76561198000000000".to_owned(),
            ..room("unused")
        };
        set_regions(&mut lobby, [Some(vec![secret]), Some(vec![]), Some(vec![])]);
        let activity = lobby.presence_activity();
        assert_eq!(activity, "1 game · 1 player");
        assert!(!activity.contains("SecretRoom"));
        assert!(!activity.contains("76561198000000000"));
        assert!(activity.chars().count() < 128);
    }
}
