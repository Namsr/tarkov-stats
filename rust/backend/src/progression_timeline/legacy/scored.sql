WITH ranked AS (
      SELECT i.aid, i.id AS point_id, i.local_date, i.ended_at AS observed_at,
             i.__SCORE__ AS value, i.ended_at AS freshness_at,
             i.confidence, s.pmc_raids, s.level AS level,
             ((s.pmc_raids - 1) / 10 + 1) * 10 AS raid_bucket, s.series_id,
             i.score_sample_n, from_s.profile_updated_at AS period_start_at,
             i.elapsed_days, i.experience AS delta_experience, i.pmc_raids AS delta_pmc_raids,
             ROW_NUMBER() OVER (
               PARTITION BY i.aid, ((s.pmc_raids - 1) / 10 + 1)
               ORDER BY i.ended_at DESC, i.id DESC
             ) AS rank
      FROM progression_intervals i
      JOIN progression_snapshots s ON s.id = i.to_snapshot_id
      JOIN progression_snapshots from_s ON from_s.id = i.from_snapshot_id
      WHERE i.mode = ? AND i.cycle_id = ? AND i.status = 'valid'
        AND i.__SCORE__ IS NOT NULL AND i.pmc_raids > 0 AND s.pmc_raids > 0
    )
    SELECT r.aid, r.point_id, r.local_date, r.observed_at, r.value, r.pmc_raids, r.raid_bucket,
           p.lifetime_pvp_hours AS lifetime_hours, p.confirmed_banned,
           r.freshness_at, r.confidence, r.series_id, r.score_sample_n,
           r.period_start_at, r.elapsed_days, r.delta_experience, r.delta_pmc_raids, r.level
    FROM ranked r
    JOIN player_profiles p ON p.mode = ? AND p.cycle_id = ? AND p.aid = r.aid
    WHERE (r.rank = 1 AND p.confirmed_banned = 0) OR r.aid = ?
    ORDER BY r.pmc_raids, r.freshness_at, r.aid
