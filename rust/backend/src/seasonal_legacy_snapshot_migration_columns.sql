ALTER TABLE player_profiles ADD COLUMN linked_pvp_achievement_count INTEGER;
UPDATE player_profiles SET linked_pvp_achievement_count = CASE
      WHEN linked_pvp_profile_updated_at IS NOT NULL AND json_valid(linked_pvp_achievements)
        THEN json_array_length(linked_pvp_achievements) ELSE NULL END;
ALTER TABLE player_profiles ADD COLUMN total_raids INTEGER;
ALTER TABLE player_profiles ADD COLUMN survived INTEGER;
ALTER TABLE player_profiles ADD COLUMN deaths INTEGER;
ALTER TABLE player_profiles ADD COLUMN total_kills INTEGER;
ALTER TABLE player_profiles ADD COLUMN longest_win_streak INTEGER;
ALTER TABLE player_profiles ADD COLUMN level INTEGER;
UPDATE player_profiles SET
    total_raids = COALESCE(total_raids, (SELECT total_raids FROM progression_snapshots s
      WHERE s.mode = player_profiles.mode AND s.cycle_id = player_profiles.cycle_id
        AND s.aid = player_profiles.aid ORDER BY profile_updated_at DESC, id DESC LIMIT 1)),
    survived = COALESCE(survived, (SELECT survived FROM progression_snapshots s
      WHERE s.mode = player_profiles.mode AND s.cycle_id = player_profiles.cycle_id
        AND s.aid = player_profiles.aid ORDER BY profile_updated_at DESC, id DESC LIMIT 1)),
    deaths = COALESCE(deaths, (SELECT deaths FROM progression_snapshots s
      WHERE s.mode = player_profiles.mode AND s.cycle_id = player_profiles.cycle_id
        AND s.aid = player_profiles.aid ORDER BY profile_updated_at DESC, id DESC LIMIT 1)),
    total_kills = COALESCE(total_kills, (SELECT total_kills FROM progression_snapshots s
      WHERE s.mode = player_profiles.mode AND s.cycle_id = player_profiles.cycle_id
        AND s.aid = player_profiles.aid ORDER BY profile_updated_at DESC, id DESC LIMIT 1)),
    longest_win_streak = COALESCE(longest_win_streak, (SELECT longest_win_streak FROM progression_snapshots s
      WHERE s.mode = player_profiles.mode AND s.cycle_id = player_profiles.cycle_id
        AND s.aid = player_profiles.aid ORDER BY profile_updated_at DESC, id DESC LIMIT 1)),
    level = COALESCE(level, (SELECT level FROM progression_snapshots s
      WHERE s.mode = player_profiles.mode AND s.cycle_id = player_profiles.cycle_id
        AND s.aid = player_profiles.aid ORDER BY profile_updated_at DESC, id DESC LIMIT 1))
    WHERE mode = 'seasonal' AND EXISTS (SELECT 1 FROM progression_snapshots s
      WHERE s.mode = player_profiles.mode AND s.cycle_id = player_profiles.cycle_id
        AND s.aid = player_profiles.aid);
ALTER TABLE progression_intervals ADD COLUMN score_sample_n INTEGER;
