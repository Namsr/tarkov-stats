// Fixed-width, little-endian f64 IPC: header then [aid, active, raids, kills, deaths, hours].
// NaN encodes missing values. Output: [score, primary, score rank, K/D, kills/raid, kills, hours].
// Ordinal zero means the row has no place. Rank by metric descending then account ID ascending.
use std::io::{self, Read, Write};

const MAX_ROWS: usize = 200_000;
const WIDTH: usize = 6;
const SORTS: usize = 6;

fn metric(value: f64) -> bool {
    value.is_finite() && value >= 0.0
}

struct Formula {
    weights: [f64; 3],
    smoothing: f64,
    prior_kills: f64,
    prior_deaths: f64,
    bases: [f64; 3],
}

impl Formula {
    fn new(f: &[f64]) -> Option<Self> {
        let [kw, dw, rw, m, t0, k0, d0] = f else {
            return None;
        };
        if !f.iter().copied().all(metric)
            || (kw + dw + rw - 1.0).abs() > 4.0 * f64::EPSILON
            || *m <= 0.0
            || *t0 <= 0.0
            || *k0 <= 0.0
            || *d0 <= 0.0
        {
            return None;
        }
        Some(Self {
            weights: [*kw, *dw, *rw],
            smoothing: *m,
            prior_kills: m * k0,
            prior_deaths: m * d0,
            bases: [t0.ln_1p(), (k0 / d0).ln_1p(), k0.ln_1p()],
        })
    }

    fn score(&self, raids: f64, kills: f64, deaths: f64, hours: f64) -> f64 {
        if !metric(deaths) || !metric(hours) {
            return f64::NAN;
        }
        let [kw, dw, rw] = self.weights;
        let [t0, kd0, k0] = self.bases;
        let adjusted = kills + self.prior_kills;
        let base = 100.0
            * (kw * kills.ln_1p() / t0
                + dw * (adjusted / (deaths + self.prior_deaths)).ln_1p() / kd0
                + rw * (adjusted / (raids + self.smoothing)).ln_1p() / k0);
        let result = base * (hours / (hours + 10.0));
        if metric(result) { result } else { f64::NAN }
    }
}

fn read(value: &[u8]) -> f64 {
    f64::from_le_bytes(value.try_into().expect("fixed-width f64"))
}

fn run(input: &[u8]) -> io::Result<Vec<u8>> {
    const HEADER: usize = 10 * 8; // version, min raids, assign ranks, formula
    if input.len() < HEADER
        || !(input.len() - HEADER).is_multiple_of(WIDTH * 8)
        || (input.len() - HEADER) / (WIDTH * 8) > MAX_ROWS
        || read(&input[..8]) != 1.0
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid leaderboard batch",
        ));
    }
    let header: Vec<_> = input[..HEADER]
        .as_chunks::<8>()
        .0
        .iter()
        .copied()
        .map(f64::from_le_bytes)
        .collect();
    let formula = Formula::new(&header[3..]);
    let mut scores = Vec::with_capacity((input.len() - HEADER) / (WIDTH * 8));
    let mut sorts: [Vec<(f64, u64, usize)>; SORTS] = Default::default();
    for row in input[HEADER..].as_chunks::<{ WIDTH * 8 }>().0 {
        let [aid, active, raids, kills, deaths, hours] =
            std::array::from_fn(|i| read(&row[i * 8..i * 8 + 8]));
        let index = scores.len();
        let sample = active == 1.0 && metric(raids) && raids >= header[1] && metric(kills);
        let value = if sample {
            formula
                .as_ref()
                .map_or(f64::NAN, |f| f.score(raids, kills, deaths, hours))
        } else {
            f64::NAN
        };
        scores.push((value, [0u32; SORTS]));
        if header[2] == 0.0 || active != 1.0 {
            continue;
        }
        let kd = if sample && deaths > 0.0 {
            kills / deaths
        } else if sample && deaths == 0.0 && kills > 0.0 {
            kills
        } else {
            f64::NAN
        };
        let keys = [
            value,
            f64::NAN, // Regular PvP primary and score share the same order.
            kd,
            if sample && raids > 0.0 {
                kills / raids
            } else {
                f64::NAN
            },
            if sample { kills } else { f64::NAN },
            hours,
        ];
        for (sort, key) in keys.into_iter().enumerate() {
            if metric(key) {
                sorts[sort].push((key, aid as u64, index));
            }
        }
    }
    for (sort, entries) in sorts.iter_mut().enumerate() {
        entries.sort_unstable_by(|a, b| {
            b.0.partial_cmp(&a.0)
                .expect("finite keys")
                .then(a.1.cmp(&b.1))
        });
        for (position, &(_, _, index)) in entries.iter().enumerate() {
            scores[index].1[sort] = (position + 1) as u32;
            if sort == 0 {
                scores[index].1[1] = (position + 1) as u32;
            }
        }
    }
    let mut output = Vec::with_capacity(scores.len() * (8 + 4 * SORTS));
    for (value, positions) in scores {
        output.extend(value.to_le_bytes());
        for position in positions {
            output.extend(position.to_le_bytes());
        }
    }
    Ok(output)
}

fn main() -> io::Result<()> {
    let mut input = Vec::new();
    io::stdin()
        .take((MAX_ROWS * WIDTH * 8 + 81) as u64)
        .read_to_end(&mut input)?;
    io::stdout().write_all(&run(&input)?)
}
