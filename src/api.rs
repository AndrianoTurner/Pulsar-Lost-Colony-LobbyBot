use std::io;

use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Serialize;
use tokio::{net::TcpListener, sync::watch};
use tracing::warn;

use crate::lobby::{Lobby, Region, Room};

#[derive(Serialize)]
struct RoomsResponse {
    version: String,
    regions: [RegionJson; 3],
}

#[derive(Serialize)]
struct RegionJson {
    region: &'static str,
    available: bool,
    rooms: Option<Vec<RoomJson>>,
}

#[derive(Serialize)]
struct RoomJson {
    name: String,
    occupancy: Option<u32>,
    max_players: Option<u32>,
    humans: Option<u32>,
    bots: Option<u32>,
    ship: Option<String>,
    private: Option<bool>,
    steam: bool,
}

impl RoomJson {
    fn new(room: &Room) -> Self {
        let humans = room.humans();
        let occupancy = room.occupied();
        let bots = match (occupancy, humans) {
            (Some(occupied), Some(humans)) => occupied.checked_sub(humans),
            _ => None,
        };

        Self {
            name: room.name.clone(),
            occupancy,
            max_players: room.max,
            humans,
            bots,
            ship: room.ship.clone(),
            private: room.private,
            steam: room.steam,
        }
    }
}

impl RoomsResponse {
    fn new(version: &str, lobby: &Lobby) -> Self {
        let regions = Region::ALL.map(|region| {
            let rooms = lobby
                .slot(region)
                .map(|rooms| rooms.iter().map(RoomJson::new).collect::<Vec<_>>());
            let available = rooms.is_some();
            RegionJson {
                region: region.code(),
                available,
                rooms,
            }
        });

        Self {
            version: version.to_owned(),
            regions,
        }
    }
}

#[derive(Clone)]
struct ApiState {
    version: String,
    lobby: watch::Receiver<Lobby>,
}

async fn rooms(State(state): State<ApiState>) -> Response {
    let payload = RoomsResponse::new(&state.version, &state.lobby.borrow());
    Json(payload).into_response()
}

async fn not_found() -> StatusCode {
    StatusCode::NOT_FOUND
}

fn router(state: ApiState) -> Router {
    Router::new()
        .route("/rooms", get(rooms))
        .fallback(not_found)
        .with_state(state)
}

pub(crate) async fn bind(address: &str) -> io::Result<TcpListener> {
    TcpListener::bind(address).await
}

pub(crate) fn spawn(listener: TcpListener, version: String, lobby: watch::Receiver<Lobby>) {
    let app = router(ApiState { version, lobby });

    drop(tokio::spawn(async move {
        if let Err(error) = axum::serve(listener, app).await {
            warn!(error = %error, "public rooms API server stopped");
        }
    }));
}

#[cfg(test)]
mod tests {
    use std::{net::SocketAddr, time::Duration};

    use reqwest::Client;
    use serde_json::{Value, json};
    use tokio::task::JoinHandle;

    use super::*;
    use crate::lobby::Snapshot;

    fn room(name: &str, humans: Option<u32>, max: Option<u32>, occupancy: Option<u32>) -> Room {
        Room {
            name: name.to_owned(),
            humans,
            max,
            occupancy,
            ship: Some("E_INTREPID".to_owned()),
            private: Some(false),
            steam: true,
        }
    }

    fn partial_room(
        name: &str,
        humans: Option<u32>,
        max: Option<u32>,
        occupancy: Option<u32>,
    ) -> Room {
        Room {
            name: name.to_owned(),
            humans,
            max,
            occupancy,
            ship: None,
            private: None,
            steam: false,
        }
    }

    fn json_room_keys(room: &Value) -> Vec<&str> {
        let mut keys = room
            .as_object()
            .expect("room must be an object")
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>();
        keys.sort_unstable();
        keys
    }

    fn client() -> Client {
        Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap()
    }

    async fn serve(
        version: &str,
        lobby: watch::Receiver<Lobby>,
    ) -> (SocketAddr, JoinHandle<io::Result<()>>) {
        let listener = bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = router(ApiState {
            version: version.to_owned(),
            lobby,
        });
        let handle = tokio::spawn(async move { axum::serve(listener, app).await });
        (addr, handle)
    }

    #[test]
    fn response_reports_regions_availability_empty_and_unavailable() {
        let mut lobby = Lobby::default();
        lobby.update(Snapshot {
            region: Region::Australia,
            rooms: Some(vec![room("Fresh Start", Some(1), Some(5), Some(2))]),
        });
        lobby.update(Snapshot {
            region: Region::Europe,
            rooms: Some(Vec::new()),
        });

        let value = serde_json::to_value(RoomsResponse::new("v1.2.10_1.104", &lobby)).unwrap();
        assert_eq!(value["version"], "v1.2.10_1.104");
        let regions = value["regions"].as_array().unwrap();
        assert_eq!(
            regions
                .iter()
                .map(|region| {
                    (
                        region["region"].as_str().unwrap(),
                        region["available"].as_bool().unwrap(),
                        region["rooms"].is_null(),
                    )
                })
                .collect::<Vec<_>>(),
            vec![
                ("au", true, false),
                ("eu", true, false),
                ("us", false, true),
            ]
        );
        assert_eq!(regions[0]["rooms"].as_array().unwrap().len(), 1);
        assert_eq!(regions[1]["rooms"], json!([]));
        assert_eq!(regions[2]["rooms"], Value::Null);
    }

    #[test]
    fn rooms_map_consistency_nulls_and_omit_steam_ids() {
        let mut lobby = Lobby::default();
        lobby.update(Snapshot {
            region: Region::Australia,
            rooms: Some(vec![
                room("Fresh Start", Some(1), Some(5), Some(2)),
                partial_room("Inconsistent", Some(6), Some(4), Some(3)),
                partial_room("Over capacity", Some(1), Some(4), Some(5)),
                Room {
                    ship: Some("E_CUSTOM".to_owned()),
                    private: Some(true),
                    ..partial_room("Unknown fields", None, None, None)
                },
            ]),
        });

        let value = serde_json::to_value(RoomsResponse::new("v1.2.10_1.104", &lobby)).unwrap();
        let rooms = value["regions"][0]["rooms"].as_array().unwrap();
        assert_eq!(
            rooms[0],
            json!({
                "name": "Fresh Start",
                "occupancy": 2,
                "max_players": 5,
                "humans": 1,
                "bots": 1,
                "ship": "E_INTREPID",
                "private": false,
                "steam": true
            })
        );
        assert_eq!(
            rooms[1],
            json!({
                "name": "Inconsistent",
                "occupancy": null,
                "max_players": 4,
                "humans": null,
                "bots": null,
                "ship": null,
                "private": null,
                "steam": false
            })
        );
        assert_eq!(
            rooms[2],
            json!({
                "name": "Over capacity",
                "occupancy": null,
                "max_players": 4,
                "humans": 1,
                "bots": null,
                "ship": null,
                "private": null,
                "steam": false
            })
        );
        assert_eq!(
            rooms[3],
            json!({
                "name": "Unknown fields",
                "occupancy": null,
                "max_players": null,
                "humans": null,
                "bots": null,
                "ship": "E_CUSTOM",
                "private": true,
                "steam": false
            })
        );

        let text = value.to_string();
        assert!(!text.contains("SteamServerID"));
        assert!(!text.contains("PlayerSteamIDs"));
        for room in rooms {
            assert_eq!(
                json_room_keys(room),
                [
                    "bots",
                    "humans",
                    "max_players",
                    "name",
                    "occupancy",
                    "private",
                    "ship",
                    "steam"
                ]
            );
        }
    }

    #[tokio::test]
    async fn routes_only_get_rooms_with_json_and_rejects_other_methods_and_paths() {
        let (_tx, rx) = watch::channel(Lobby::default());
        let (addr, handle) = serve("v1.2.10_1.104", rx).await;
        let client = client();
        let url = format!("http://{addr}/rooms");

        let response = client.get(&url).send().await.unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        assert_eq!(
            response.headers().get("content-type").unwrap(),
            "application/json"
        );
        let body: Value = response.json().await.unwrap();
        assert_eq!(body["version"], "v1.2.10_1.104");
        assert_eq!(
            body["regions"],
            json!([
                {"region": "au", "available": false, "rooms": null},
                {"region": "eu", "available": false, "rooms": null},
                {"region": "us", "available": false, "rooms": null}
            ])
        );

        for response in [
            client.post(&url).send().await.unwrap(),
            client.put(&url).send().await.unwrap(),
        ] {
            assert_eq!(response.status(), reqwest::StatusCode::METHOD_NOT_ALLOWED);
            assert!(
                response
                    .headers()
                    .get("access-control-allow-origin")
                    .is_none()
            );
        }

        for response in [
            client
                .get(format!("http://{addr}/other"))
                .send()
                .await
                .unwrap(),
            client.post(format!("http://{addr}/")).send().await.unwrap(),
        ] {
            assert_eq!(response.status(), reqwest::StatusCode::NOT_FOUND);
        }

        handle.abort();
    }

    #[tokio::test]
    async fn later_requests_reflect_updated_lobby_state() {
        let (tx, rx) = watch::channel(Lobby::default());
        let (addr, handle) = serve("v1.2.10_1.104", rx).await;
        let client = client();
        let url = format!("http://{addr}/rooms");

        let body: Value = client.get(&url).send().await.unwrap().json().await.unwrap();
        assert_eq!(
            body["regions"][0],
            json!({"region": "au", "available": false, "rooms": null})
        );

        let mut lobby = Lobby::default();
        lobby.update(Snapshot {
            region: Region::Australia,
            rooms: Some(vec![room("Alpha", Some(2), Some(5), Some(3))]),
        });
        tx.send(lobby).unwrap();

        let body: Value = client.get(&url).send().await.unwrap().json().await.unwrap();
        assert_eq!(body["regions"][0]["available"], true);
        assert_eq!(body["regions"][0]["rooms"][0]["name"], "Alpha");
        assert_eq!(body["regions"][0]["rooms"][0]["bots"], 1);
        assert_eq!(body["regions"][1]["rooms"], Value::Null);

        let mut lobby = Lobby::default();
        lobby.update(Snapshot {
            region: Region::Australia,
            rooms: Some(Vec::new()),
        });
        lobby.update(Snapshot {
            region: Region::Europe,
            rooms: Some(vec![room("Beta", None, None, None)]),
        });
        tx.send(lobby).unwrap();

        let body: Value = client.get(&url).send().await.unwrap().json().await.unwrap();
        assert_eq!(
            body["regions"][0],
            json!({"region": "au", "available": true, "rooms": []})
        );
        assert_eq!(body["regions"][1]["available"], true);
        assert_eq!(body["regions"][1]["rooms"][0]["name"], "Beta");
        assert_eq!(body["regions"][1]["rooms"][0]["bots"], Value::Null);
        assert_eq!(body["regions"][2]["rooms"], Value::Null);

        handle.abort();
    }
}
