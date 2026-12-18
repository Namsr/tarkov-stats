CREATE INDEX IF NOT EXISTS idx_player_profiles_seasonal_metrics
  ON player_profiles(mode, cycle_id, confirmed_banned, lifetime_pvp_hours, pmc_raids, aid,
    profile_updated_at, deaths, total_kills, pmc_deaths, killed_pmc, total_raids,
    pvp_stats_version, pmc_killed_pmc, pmc_survived, longest_win_streak, level)
  WHERE mode='seasonal' AND confirmed_banned=0 AND lifetime_pvp_hours>0 AND pmc_raids>0;
