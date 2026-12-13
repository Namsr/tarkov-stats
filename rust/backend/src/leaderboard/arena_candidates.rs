//! Saved Arena source candidates and era tab counts for native publication.
use super::source::arena_source::{self, MODES};
use std::io::{self, Write};

pub(crate) fn run() -> i32 {
    let mut args = std::env::args_os().skip(2);
    let mode = args.next().and_then(|v| v.into_string().ok());
    let period = args.next().and_then(|v| match v.to_str()? {
        "before-pve" => Some("before-pve"),
        "after-pve" => Some("after-pve"),
        _ => None,
    });
    let players = args.next();
    let cutoff = args
        .next()
        .and_then(|v| v.to_str()?.parse::<i64>().ok())
        .filter(|n| (0..=9_007_199_254_740_991).contains(n));
    let raw = args.next();
    let aid = raw
        .as_ref()
        .and_then(|v| v.to_str()?.parse::<i64>().ok())
        .filter(|n| (1..=9_007_199_254_740_991).contains(n));
    let (Some(mode), Some(period), Some(players), Some(cutoff), None) =
        (mode, period, players, cutoff, args.next())
    else {
        eprintln!(
            "read-leaderboard-arena-source MODE_OR_TABS PERIOD PLAYERS_SQLITE SCAN_CUTOFF_MS [AID]"
        );
        return 2;
    };
    if (mode == "tabs" && raw.is_some())
        || (mode != "tabs" && !MODES.contains(&mode.as_str()))
        || (raw.is_some() && aid.is_none())
    {
        eprintln!("invalid Arena leaderboard source selection");
        return 2;
    }
    let result = (|| -> Result<(), arena_source::Failure> {
        let db = arena_source::open(std::path::Path::new(&players))?;
        let mut output = io::BufWriter::new(io::stdout().lock());
        if mode == "tabs" {
            serde_json::to_writer(&mut output, &arena_source::tabs(&db, period, cutoff)?)?;
            output.write_all(b"\n")?;
        } else {
            arena_source::each(&db, &mode, period, cutoff, aid, |row| {
                serde_json::to_writer(&mut output, &row)?;
                output.write_all(b"\n")?;
                Ok(())
            })?;
        }
        output.flush()?;
        Ok(())
    })();
    match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("Arena leaderboard source unavailable: {e}");
            1
        }
    }
}
