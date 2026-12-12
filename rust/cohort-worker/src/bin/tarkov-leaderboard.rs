// Little-endian f64 IPC: v1 header then [aid, active, matches, kills, deaths, hours].
// v2 appends primary kind and ARP confirmation to the header, and current/best ARP to each row.
// Output (both versions): score f64 then u32 [primary, score, K/D, kills/match, kills, hours].
// NaN encodes missing metrics; ordinal zero means no place.
use std::io::{self, BufRead, BufReader, Read, Write};

#[path = "../../../shared/leaderboard_score.rs"]
mod leaderboard_score;
use leaderboard_score::{Formula, count, metric};

const MAX_ROWS: usize = 200_000;
const LEGACY_HEADER: usize = 10;
const LEGACY_WIDTH: usize = 6;
const ARENA_HEADER: usize = 12;
const ARENA_WIDTH: usize = 8;
const SORTS: usize = 6;

#[derive(PartialEq, Eq)]
enum Primary {
    Performance,
    Arp,
    KillsPerMatch,
}

fn version_error() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid leaderboard batch")
}

fn read(value: &[u8]) -> f64 {
    f64::from_le_bytes(value.try_into().expect("fixed-width f64"))
}

fn run(input: &[u8]) -> io::Result<Vec<u8>> {
    let (header_len, width) = match input.get(..8).map(read) {
        Some(1.0) => (LEGACY_HEADER * 8, LEGACY_WIDTH * 8),
        Some(2.0) => (ARENA_HEADER * 8, ARENA_WIDTH * 8),
        _ => return Err(version_error()),
    };
    if input.len() < header_len
        || !(input.len() - header_len).is_multiple_of(width)
        || (input.len() - header_len) / width > MAX_ROWS
    {
        return Err(version_error());
    }
    let header: Vec<_> = input[..header_len]
        .as_chunks::<8>()
        .0
        .iter()
        .copied()
        .map(f64::from_le_bytes)
        .collect();
    let arena = header[0] == 2.0;
    let primary = match header.get(10).copied() {
        None | Some(0.0) => Primary::Performance,
        Some(1.0) => Primary::Arp,
        Some(2.0) => Primary::KillsPerMatch,
        _ => return Err(version_error()),
    };
    let arp_confirmed = header.get(11) == Some(&1.0);
    if arena
        && (!count(header[1])
            || !matches!(header[2], 0.0 | 1.0)
            || !matches!(header[11], 0.0 | 1.0)
            || (arp_confirmed && primary != Primary::Arp))
    {
        return Err(version_error());
    }
    let formula = Formula::new(&header[3..10]);
    let mut scores = Vec::with_capacity((input.len() - header_len) / width);
    let mut sorts: [Vec<(f64, u64, usize)>; SORTS] = Default::default();
    // Only Blast Gang needs a composite key; keep scalar sorts compact.
    let mut arp_sort = Vec::new();
    for row in input[header_len..].chunks_exact(width) {
        let values = |i: usize| read(&row[i * 8..i * 8 + 8]);
        let [aid, active, matches, kills, deaths, hours] = std::array::from_fn(values);
        let (current_arp, best_arp) = if arena {
            (values(6), values(7))
        } else {
            (f64::NAN, f64::NAN)
        };
        if arena
            && (!count(aid)
                || aid == 0.0
                || !matches!(active, 0.0 | 1.0)
                || [matches, kills, deaths]
                    .into_iter()
                    .any(|value| !value.is_nan() && !count(value))
                || [hours, current_arp, best_arp]
                    .into_iter()
                    .any(|value| !value.is_nan() && !metric(value)))
        {
            return Err(version_error());
        }
        let index = scores.len();
        let sample = active == 1.0 && metric(matches) && matches >= header[1] && metric(kills);
        let value = if sample {
            formula
                .as_ref()
                .map_or(f64::NAN, |f| f.score(matches, kills, deaths, hours))
        } else {
            f64::NAN
        };
        scores.push((value, [0u32; SORTS]));
        if header[2] == 0.0 || active != 1.0 {
            continue;
        }
        let (kd_class, kd) = if metric(kills) && deaths > 0.0 {
            (1.0, kills / deaths)
        } else if metric(kills) && deaths == 0.0 && kills > 0.0 {
            (2.0, kills)
        } else {
            (0.0, f64::NAN)
        };
        let kills_per_match = if metric(kills) && matches > 0.0 {
            kills / matches
        } else {
            f64::NAN
        };
        let keys = [
            // Reuse a scalar's ordinal whenever the primary sort is identical.
            if primary == Primary::Performance {
                value
            } else {
                f64::NAN
            },
            if primary == Primary::Performance {
                f64::NAN
            } else {
                value
            },
            if sample { kd } else { f64::NAN },
            if sample { kills_per_match } else { f64::NAN },
            if sample { kills } else { f64::NAN },
            hours,
        ];
        for (sort, key) in keys.into_iter().enumerate() {
            if metric(key) {
                sorts[sort].push((key, aid as u64, index));
            }
        }
        if primary == Primary::Arp && arp_confirmed {
            let arp = if metric(current_arp) {
                current_arp
            } else {
                best_arp
            };
            if metric(arp) {
                arp_sort.push((
                    [
                        arp,
                        if metric(matches) { matches } else { -1.0 },
                        kd_class,
                        if metric(kd) { kd } else { 0.0 },
                        if metric(kills_per_match) {
                            kills_per_match
                        } else {
                            -1.0
                        },
                    ],
                    aid as u64,
                    index,
                ));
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
            let ordinal = (position + 1) as u32;
            scores[index].1[sort] = ordinal;
            if sort == 0 {
                scores[index].1[1] = ordinal;
            } else if sort == 3 && primary == Primary::KillsPerMatch {
                scores[index].1[0] = ordinal;
            }
        }
    }
    arp_sort.sort_unstable_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .expect("finite ARP keys")
            .then(a.1.cmp(&b.1))
    });
    for (position, &(_, _, index)) in arp_sort.iter().enumerate() {
        scores[index].1[0] = (position + 1) as u32;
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

fn median(values: &mut [f64]) -> f64 {
    if values.is_empty() {
        return f64::NAN;
    }
    let middle = values.len() / 2;
    let even = values.len().is_multiple_of(2);
    let (lower, pivot, _) = values.select_nth_unstable_by(middle, f64::total_cmp);
    if even {
        (lower.iter().copied().fold(f64::NEG_INFINITY, f64::max) + *pivot) / 2.0
    } else {
        *pivot
    }
}

// Stream [active, matches, kills, deaths] as f64 little-endian. Return the
// three reference medians, or three NaNs when there is no valid reference.
fn reference_medians(mut reader: impl BufRead) -> io::Result<[f64; 3]> {
    let mut row = [0; 32];
    let mut metrics = [Vec::new(), Vec::new(), Vec::new()];
    while !reader.fill_buf()?.is_empty() {
        reader.read_exact(&mut row)?;
        let [active, matches, kills, deaths] =
            std::array::from_fn(|i| read(&row[i * 8..i * 8 + 8]));
        if active == 1.0 && matches >= 20.0 && [matches, kills, deaths].into_iter().all(count) {
            metrics[0].push(kills);
            metrics[1].push(kills / matches);
            metrics[2].push(deaths / matches);
        }
    }
    let result = metrics.each_mut().map(|items| median(items));
    Ok(if result.into_iter().all(|x| x > 0.0 && x.is_finite()) {
        result
    } else {
        [f64::NAN; 3]
    })
}

fn main() -> io::Result<()> {
    match std::env::args().nth(1).as_deref() {
        Some("--score-version") => return io::stdout().write_all(b"1\n"),
        Some("--reference-formula") => {
            let result = reference_medians(BufReader::new(io::stdin().lock()))?;
            let mut output = io::stdout().lock();
            for value in result {
                output.write_all(&value.to_le_bytes())?;
            }
            return Ok(());
        }
        None => {}
        Some(_) => return Err(version_error()),
    }
    let mut input = Vec::new();
    io::stdin()
        .take(((MAX_ROWS * ARENA_WIDTH + ARENA_HEADER) * 8 + 1) as u64)
        .read_to_end(&mut input)?;
    io::stdout().write_all(&run(&input)?)
}

#[cfg(test)]
mod reference_tests {
    use super::*;

    #[test]
    fn rejects_a_truncated_calibration_row() {
        let truncated = io::Cursor::new([0; 31]);
        assert_eq!(
            reference_medians(truncated).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
    }
}
