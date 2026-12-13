WITH ranked AS (
        SELECT s.aid, s.id AS point_id, s.local_date, s.profile_updated_at AS observed_at,
               s.experience AS value, s.pmc_raids, s.level AS level,
               ((s.pmc_raids - 1) / 10 + 1) * 10 AS raid_bucket, s.series_id,
               s.profile_updated_at AS freshness_at, 1.0 AS confidence, NULL AS score_sample_n,
               NULL AS period_start_at, NULL AS elapsed_days,
               NULL AS delta_experience, NULL AS delta_pmc_raids,
               ROW_NUMBER() OVER (
                 PARTITION BY s.aid, ((s.pmc_raids - 1) / 10 + 1)
                 ORDER BY s.profile_updated_at DESC, s.id DESC
               ) AS rank
        FROM progression_snapshots s
        WHERE s.mode = ? AND s.cycle_id = ? AND s.pmc_raids > 0
      )
      SELECT r.aid, r.point_id, r.local_date, r.observed_at, r.value, r.pmc_raids, r.raid_bucket,
             p.lifetime_pvp_hours AS lifetime_hours, p.confirmed_banned,
             r.freshness_at, r.confidence, r.series_id, r.score_sample_n,
             r.period_start_at, r.elapsed_days, r.delta_experience, r.delta_pmc_raids, r.level
      FROM ranked r
      JOIN player_profiles p ON p.mode = ? AND p.cycle_id = ? AND p.aid = r.aid
      WHERE (r.rank = 1 AND p.confirmed_banned = 0) OR r.aid = ?
      ORDER BY r.pmc_raids, r.freshness_at, r.aid
