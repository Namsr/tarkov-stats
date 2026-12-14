use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    cmp::Ordering,
    collections::{HashMap, HashSet},
    io::Read,
};

const MIN_PEER_GAMES: i64 = 10;
const MIN_MAP_GAMES: i64 = 5;
const MAX_INPUT: usize = 32 * 1024 * 1024;

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Identity {
    id: String,
    name: String,
    avatar_url: Option<String>,
    profile: Value,
}
#[derive(Clone, Deserialize, Serialize)]
struct Kda {
    kills: i64,
    deaths: i64,
    assists: i64,
}
#[derive(Deserialize)]
struct Member {
    id: String,
    name: String,
    #[serde(rename = "avatarUrl")]
    avatar: Option<String>,
    #[serde(default)]
    profile: Value,
    mmr: Option<f64>,
    change: Option<f64>,
    kda: Option<Kda>,
}
#[derive(Deserialize)]
struct Team {
    players: Vec<Member>,
}
#[derive(Deserialize)]
struct Game {
    number: i64,
    time: Option<i64>,
    winner: Option<i64>,
    teams: Vec<Team>,
    maps: Vec<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Standing {
    id: String,
    name: String,
    avatar_url: Option<String>,
    #[serde(default)]
    profile: Value,
    position: Option<i64>,
    mmr: Option<f64>,
    peak_mmr: Option<f64>,
    games: i64,
    wins: i64,
    losses: i64,
    winrate: Option<f64>,
    streak: i64,
    peak_streak: Option<i64>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Input {
    identity: Identity,
    matches: Vec<Game>,
    players: Vec<Standing>,
    current: bool,
    averages: Value,
    average_kda: Option<f64>,
    archive_complete: bool,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Win,
    Loss,
    Draw,
}
#[derive(Clone, Default, Serialize)]
struct Record {
    games: i64,
    wins: i64,
    losses: i64,
    draws: i64,
    winrate: Option<f64>,
}
impl Record {
    fn add(&mut self, result: Outcome) {
        self.games += 1;
        match result {
            Outcome::Win => self.wins += 1,
            Outcome::Loss => self.losses += 1,
            Outcome::Draw => self.draws += 1,
        }
        let plays = self.decisive();
        self.winrate = (plays > 0).then(|| self.wins as f64 / plays as f64);
    }
    fn decisive(&self) -> i64 {
        self.wins + self.losses
    }
    fn rate(&self) -> f64 {
        self.winrate.unwrap_or(0.0)
    }
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Peer {
    id: String,
    name: String,
    avatar_url: Option<String>,
    profile: Value,
    #[serde(flatten)]
    stats: Record,
}
#[derive(Serialize)]
struct Map {
    name: String,
    #[serde(flatten)]
    stats: Record,
}
#[derive(Clone, Copy)]
struct Revenge<'a> {
    id: &'a str,
    win: i64,
    losses: i64,
}
fn outcome(game: &Game, id: &str) -> Option<Outcome> {
    match game.winner? {
        -2 => Some(Outcome::Draw),
        n if n >= 0 => game.teams.get(n as usize).map(|p| {
            if p.players.iter().any(|entry| entry.id == id) {
                Outcome::Win
            } else {
                Outcome::Loss
            }
        }),
        _ => None,
    }
}
fn by_games(a: &Peer, b: &Peer) -> Ordering {
    b.stats.games.cmp(&a.stats.games).then(a.id.cmp(&b.id))
}
fn winrate_high(a: &Record, b: &Record) -> Ordering {
    b.rate().total_cmp(&a.rate())
}
fn stats(state: &Standing) -> Value {
    json!({"position":state.position,"mmr":state.mmr,"peakMmr":state.peak_mmr,"games":state.games,
        "wins":state.wins,"losses":state.losses,"winrate":state.winrate,"streak":state.streak,
        "peakStreak":state.peak_streak})
}
fn encounter<'a>(
    runs: &mut HashMap<&'a str, Revenge<'a>>,
    best: &mut Option<Revenge<'a>>,
    id: &'a str,
    number: i64,
    result: Outcome,
) {
    match result {
        Outcome::Win => {
            runs.insert(
                id,
                Revenge {
                    id,
                    win: number,
                    losses: 0,
                },
            );
        }
        Outcome::Draw => {
            runs.remove(id);
        }
        Outcome::Loss => {
            let Some(run) = runs.get_mut(id) else {
                return;
            };
            run.losses += 1;
            if run.losses >= 3
                && best.is_none_or(|old| {
                    run.win > old.win
                        || run.win == old.win
                            && (run.losses > old.losses || run.losses == old.losses && id < old.id)
                })
            {
                *best = Some(*run);
            }
        }
    }
}
fn streaks(wins: &[bool]) -> (i64, i64) {
    let (mut current, mut peak) = (0, 0);
    for win in wins.iter().rev() {
        current = if *win { current + 1 } else { 0 };
        peak = peak.max(current);
    }
    let signed = wins.first().map_or(0, |first| {
        wins.iter().take_while(|item| *item == first).count() as i64 * if *first { 1 } else { -1 }
    });
    (signed, peak)
}
pub(crate) fn build(input: &Input) -> Result<Value, String> {
    let collator = crate::search::collator()?;
    let league: HashMap<&str, &Standing> =
        input.players.iter().map(|p| (p.id.as_str(), p)).collect();
    let mut teammates: HashMap<&str, Peer> = HashMap::new();
    let mut opponents: HashMap<&str, Peer> = HashMap::new();
    let mut maps: Vec<Map> = Vec::new();
    let mut history = Record::default();
    let mut recent = Vec::new();
    let (mut kills, mut deaths, mut assists, mut total_kda) = (0i64, 0i64, 0i64, 0i64);
    let mut wins = Vec::new();
    let mut runs = HashMap::new();
    let mut revenge = None;
    let (mut mmr, mut peak_mmr): (Option<f64>, Option<f64>) = (None, None);
    for game in &input.matches {
        let own = game.teams.iter().enumerate().find_map(|(i, team)| {
            team.players
                .iter()
                .find(|p| p.id == input.identity.id)
                .map(|p| (i, p))
        });
        let Some((side, own)) = own else {
            continue;
        };
        let Some(result) = outcome(game, &input.identity.id) else {
            continue;
        };
        history.add(result);
        if let Some(value) = own.mmr {
            let after = value + own.change.unwrap_or(0.0);
            mmr.get_or_insert(after);
            peak_mmr = Some(peak_mmr.unwrap_or(value).max(value).max(after));
        }
        if result != Outcome::Draw {
            wins.push(result == Outcome::Win);
        }
        if let Some(kda) = &own.kda {
            kills = kills.saturating_add(kda.kills);
            deaths = deaths.saturating_add(kda.deaths);
            assists = assists.saturating_add(kda.assists);
            total_kda += 1;
        }
        if recent.len() < 10 {
            recent.push(json!({"number":game.number,"time":game.time,
                "won":(result!=Outcome::Draw).then_some(result==Outcome::Win),"kda":own.kda}));
        }
        let mut seen = HashSet::from([input.identity.id.as_str()]);
        for (index, team) in game.teams.iter().enumerate() {
            for p in &team.players {
                if !seen.insert(p.id.as_str()) {
                    continue;
                }
                let choose = if index == side {
                    &mut teammates
                } else {
                    &mut opponents
                };
                let entry = choose.entry(&p.id).or_insert_with(|| {
                    let latest = league.get(p.id.as_str());
                    Peer {
                        id: p.id.clone(),
                        name: latest.map_or_else(|| p.name.clone(), |s| s.name.clone()),
                        avatar_url: latest
                            .map_or_else(|| p.avatar.clone(), |s| s.avatar_url.clone()),
                        profile: if p.profile.is_null() {
                            latest.map_or(Value::Null, |s| s.profile.clone())
                        } else {
                            p.profile.clone()
                        },
                        stats: Record::default(),
                    }
                });
                entry.stats.add(result);
                if input.archive_complete && index != side {
                    encounter(&mut runs, &mut revenge, &p.id, game.number, result);
                }
            }
        }
        let mut unique = HashSet::new();
        let name = game
            .maps
            .iter()
            .filter(|name| unique.insert(name.as_str()))
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(" / ");
        if !name.is_empty() {
            if let Some(map) = maps.iter_mut().find(|map| map.name == name) {
                map.stats.add(result);
            } else {
                let mut stats = Record::default();
                stats.add(result);
                maps.push(Map { name, stats });
            }
        }
    }
    let (streak, peak_streak) = streaks(&wins);
    let mut with: Vec<_> = teammates.values().collect();
    let mut against: Vec<_> = opponents.values().collect();
    with.sort_by(|a, b| by_games(a, b));
    against.sort_by(|a, b| by_games(a, b));
    let best_teammate = with
        .iter()
        .copied()
        .filter(|p| p.stats.decisive() >= MIN_PEER_GAMES)
        .min_by(|a, b| {
            winrate_high(&a.stats, &b.stats)
                .then(b.stats.wins.cmp(&a.stats.wins))
                .then(by_games(a, b))
        });
    let nemesis = against
        .iter()
        .copied()
        .filter(|p| p.stats.losses > 0 && p.stats.losses >= p.stats.wins * 2)
        .min_by(|a, b| {
            b.stats
                .decisive()
                .cmp(&a.stats.decisive())
                .then(a.stats.rate().total_cmp(&b.stats.rate()))
                .then(a.id.cmp(&b.id))
        });
    let ally = with
        .iter()
        .copied()
        .filter_map(|peer| {
            let enemy = opponents.get(peer.id.as_str())?;
            (peer.stats.decisive() >= MIN_PEER_GAMES
                && enemy.stats.decisive() >= MIN_PEER_GAMES
                && peer.stats.rate() > enemy.stats.rate())
            .then_some((peer, enemy))
        })
        .min_by(|&(a, vs_a), &(b, vs_b)| {
            (b.stats.rate() - vs_b.stats.rate())
                .total_cmp(&(a.stats.rate() - vs_a.stats.rate()))
                .then(by_games(a, b))
        })
        .map(|(with, against)| json!({"with":with,"against":against}));
    let most_wins = with
        .iter()
        .copied()
        .filter(|p| p.stats.wins > 0)
        .min_by(|a, b| b.stats.wins.cmp(&a.stats.wins).then(by_games(a, b)));
    let revenge = revenge.and_then(|r| {
        opponents
            .get(r.id)
            .map(|peer| json!({"opponent":peer,"matchNumber":r.win,"losses":r.losses}))
    });
    let best_map = maps
        .iter()
        .filter(|m| m.stats.decisive() >= MIN_MAP_GAMES)
        .min_by(|a, b| {
            winrate_high(&a.stats, &b.stats)
                .then(b.stats.games.cmp(&a.stats.games))
                .then_with(|| collator.compare(&a.name, &b.name))
        });
    let stored = input
        .current
        .then(|| league.get(input.identity.id.as_str()).copied())
        .flatten();
    let stats = stored.map_or_else(
        || {
            let mut fresh = json!(history);
            fresh["position"] = Value::Null;
            fresh["mmr"] = json!(mmr);
            fresh["peakMmr"] = json!(peak_mmr);
            fresh["streak"] = json!(streak);
            fresh["peakStreak"] = json!(peak_streak);
            fresh
        },
        stats,
    );
    let combat = (total_kda > 0)
        .then(|| json!({"kills":kills,"deaths":deaths,"assists":assists,"matches":total_kda}));
    let story = json!({"mostWinsWith":most_wins,"revenge":revenge,"bestMap":best_map});
    maps.sort_by(|a, b| {
        b.stats
            .games
            .cmp(&a.stats.games)
            .then_with(|| collator.compare(&a.name, &b.name))
    });
    with.truncate(50);
    against.truncate(50);
    Ok(
        json!({"identity":input.identity,"stats":stats,"averages":input.averages,"combat":combat,
        "recent":recent,"averageKda":input.average_kda,"averageRecentKda":null,"archivedGames":history.games,
        "teammates":with,"opponents":against,"maps":maps,"highlights":{"teammate":best_teammate,"opponent":nemesis,"ally":ally},
        "story":story}),
    )
}

pub(crate) fn run(args: &[String]) -> Result<Value, Box<dyn std::error::Error>> {
    if !args.is_empty() {
        return Err("usage: summarize-axis-player < input.json".into());
    }
    let mut bytes = Vec::new();
    std::io::stdin()
        .take((MAX_INPUT + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_INPUT {
        return Err("AXIS player summary input exceeds size limit".into());
    }
    let input = serde_json::from_slice::<Input>(&bytes)?;
    Ok(build(&input)?)
}
