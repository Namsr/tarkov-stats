INSERT INTO progression_snapshots (
          id, mode, cycle_id, aid, profile_updated_at, upstream_updated_at, captured_at,
          local_date, series_id, nickname, side, prestige, level, experience, hours,
          total_raids, pmc_raids, scav_raids, survived, pmc_survived, deaths, pmc_deaths,
          pmc_kills, total_kills, killed_pmc, run_through, longest_win_streak, achv_count,
          achievements, common_skills, weapon_mastery, stats_json
        )
        SELECT id, 'regular', 'persistent', aid, upstream_updated_at, upstream_updated_at,
          captured_at, strftime('%Y-%m-%d', upstream_updated_at / 1000, 'unixepoch', '+3 hours'), series_id,
          nickname, side, prestige, level, experience, hours, total_raids, pmc_raids,
          scav_raids, survived, COALESCE(json_extract(stats_json, '$.pmcSurvived'), survived),
          deaths, pmc_deaths, COALESCE(json_extract(stats_json, '$.pmcKills'), total_kills), total_kills,
          killed_pmc, run_through, longest_win_streak, achv_count, achievements, NULL, NULL, stats_json
        FROM progression_snapshots_legacy;
