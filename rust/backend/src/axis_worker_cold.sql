CREATE TABLE IF NOT EXISTS axis_match_photos (
      match_number INTEGER PRIMARY KEY, revision TEXT NOT NULL,
      width INTEGER NOT NULL, height INTEGER NOT NULL, data BLOB NOT NULL
    );
    CREATE TABLE IF NOT EXISTS axis_match_rounds (
      match_number INTEGER PRIMARY KEY,
      team_a INTEGER NOT NULL CHECK(team_a BETWEEN 0 AND 9999),
      team_b INTEGER NOT NULL CHECK(team_b BETWEEN 0 AND 9999)
    );
    CREATE TABLE IF NOT EXISTS axis_kda_editors (google_sub TEXT PRIMARY KEY);
    CREATE TABLE IF NOT EXISTS axis_match_roles (
      google_sub TEXT PRIMARY KEY,
      role TEXT NOT NULL CHECK(role IN ('player','moderator'))
    );
    CREATE TABLE IF NOT EXISTS axis_match_submissions (
      match_number INTEGER NOT NULL,
      photo_revision TEXT NOT NULL,
      width INTEGER NOT NULL,
      height INTEGER NOT NULL,
      data BLOB NOT NULL,
      recognized_names TEXT NOT NULL,
      unmatched_names TEXT NOT NULL,
      missing_discord_ids TEXT NOT NULL,
      conflicts TEXT NOT NULL,
      round_conflict TEXT,
      google_sub TEXT NOT NULL,
      uploaded_at INTEGER NOT NULL,
      processing_status TEXT NOT NULL DEFAULT 'processed' CHECK(processing_status IN ('captured','processed')),
      PRIMARY KEY(match_number, photo_revision)
    );
    CREATE INDEX IF NOT EXISTS axis_match_submissions_time ON axis_match_submissions(uploaded_at DESC,match_number);
    CREATE TABLE IF NOT EXISTS axis_match_submission_name_rows (
      match_number INTEGER NOT NULL,
      photo_revision TEXT NOT NULL,
      name_rows TEXT NOT NULL,
      PRIMARY KEY(match_number, photo_revision)
    );
    CREATE TABLE IF NOT EXISTS axis_google_accounts (google_sub TEXT PRIMARY KEY, name TEXT);
    CREATE TABLE IF NOT EXISTS axis_match_edits (
      match_number INTEGER PRIMARY KEY, google_sub TEXT NOT NULL, name TEXT, edited_at INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS axis_match_kda (
      match_number INTEGER NOT NULL, discord_id TEXT NOT NULL,
      kills INTEGER NOT NULL CHECK(kills BETWEEN 0 AND 9999),
      deaths INTEGER NOT NULL CHECK(deaths BETWEEN 0 AND 9999),
      assists INTEGER NOT NULL CHECK(assists BETWEEN 0 AND 9999),
      PRIMARY KEY(match_number, discord_id)
    );
    CREATE TABLE IF NOT EXISTS axis_archive_matches (number INTEGER PRIMARY KEY, payload TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS axis_match_predictions (number INTEGER PRIMARY KEY, a REAL NOT NULL, b REAL NOT NULL);
    CREATE TABLE IF NOT EXISTS axis_prediction_state (id INTEGER PRIMARY KEY CHECK(id=1), version INTEGER NOT NULL DEFAULT 0, revision INTEGER NOT NULL DEFAULT -1);
    INSERT OR IGNORE INTO axis_prediction_state(id) VALUES(1);
    CREATE INDEX IF NOT EXISTS axis_archive_queue_time ON axis_archive_matches(
      json_extract(payload, '$.queueId'), json_extract(payload, '$.time'), number
    );
    CREATE TABLE IF NOT EXISTS axis_archive_seasons (id INTEGER PRIMARY KEY CHECK(id = 1), payload TEXT, version INTEGER NOT NULL DEFAULT 0);
    INSERT OR IGNORE INTO axis_archive_seasons(id) VALUES(1);
    CREATE TABLE IF NOT EXISTS axis_archive_state (
      id INTEGER PRIMARY KEY CHECK(id = 1), next_page INTEGER NOT NULL DEFAULT 2,
      complete INTEGER NOT NULL DEFAULT 0, updated_at INTEGER, attempted_at INTEGER NOT NULL DEFAULT 0,
      last_error INTEGER NOT NULL DEFAULT 0
    );
    INSERT OR IGNORE INTO axis_archive_state(id) VALUES(1);
    CREATE TABLE IF NOT EXISTS axis_league_snapshot (
      id INTEGER PRIMARY KEY CHECK (id = 1), payload TEXT, updated_at INTEGER,
      attempted_at INTEGER NOT NULL DEFAULT 0, last_error INTEGER NOT NULL DEFAULT 0
    );
    INSERT OR IGNORE INTO axis_league_snapshot(id) VALUES(1);
    CREATE TABLE IF NOT EXISTS axis_history_pages (
      page INTEGER PRIMARY KEY, payload TEXT, updated_at INTEGER,
      attempted_at INTEGER NOT NULL DEFAULT 0, last_error INTEGER NOT NULL DEFAULT 0
    );
    CREATE TABLE IF NOT EXISTS axis_league_profiles (
      discord_id TEXT PRIMARY KEY, aid INTEGER NOT NULL, mode TEXT NOT NULL,
      UNIQUE(aid, mode)
    );

UPDATE axis_archive_seasons SET payload=NULL,version=1 WHERE id=1 AND version<1;

CREATE TABLE IF NOT EXISTS axis_preview_state (id INTEGER PRIMARY KEY CHECK(id=1), revision INTEGER NOT NULL DEFAULT 0); INSERT OR IGNORE INTO axis_preview_state(id) VALUES(1);

CREATE TRIGGER IF NOT EXISTS preview_axis_match_kda_INSERT AFTER INSERT ON axis_match_kda
        BEGIN UPDATE axis_preview_state SET revision=revision+1 WHERE id=1; END;

CREATE TRIGGER IF NOT EXISTS preview_axis_match_kda_UPDATE AFTER UPDATE ON axis_match_kda
        BEGIN UPDATE axis_preview_state SET revision=revision+1 WHERE id=1; END;

CREATE TRIGGER IF NOT EXISTS preview_axis_match_kda_DELETE AFTER DELETE ON axis_match_kda
        BEGIN UPDATE axis_preview_state SET revision=revision+1 WHERE id=1; END;

CREATE TRIGGER IF NOT EXISTS preview_axis_archive_matches_INSERT AFTER INSERT ON axis_archive_matches
        BEGIN UPDATE axis_preview_state SET revision=revision+1 WHERE id=1; END;

CREATE TRIGGER IF NOT EXISTS preview_axis_archive_matches_UPDATE AFTER UPDATE ON axis_archive_matches
        BEGIN UPDATE axis_preview_state SET revision=revision+1 WHERE id=1; END;

CREATE TRIGGER IF NOT EXISTS preview_axis_archive_matches_DELETE AFTER DELETE ON axis_archive_matches
        BEGIN UPDATE axis_preview_state SET revision=revision+1 WHERE id=1; END;

CREATE TRIGGER IF NOT EXISTS preview_axis_match_rounds_INSERT AFTER INSERT ON axis_match_rounds
        BEGIN UPDATE axis_preview_state SET revision=revision+1 WHERE id=1; END;

CREATE TRIGGER IF NOT EXISTS preview_axis_match_rounds_UPDATE AFTER UPDATE ON axis_match_rounds
        BEGIN UPDATE axis_preview_state SET revision=revision+1 WHERE id=1; END;

CREATE TRIGGER IF NOT EXISTS preview_axis_match_rounds_DELETE AFTER DELETE ON axis_match_rounds
        BEGIN UPDATE axis_preview_state SET revision=revision+1 WHERE id=1; END;

CREATE TABLE IF NOT EXISTS axis_player_state (id INTEGER PRIMARY KEY CHECK(id=1), revision INTEGER NOT NULL DEFAULT 0); INSERT OR IGNORE INTO axis_player_state(id) VALUES(1);

CREATE TRIGGER IF NOT EXISTS player_axis_match_kda_INSERT AFTER INSERT ON axis_match_kda
        
        BEGIN UPDATE axis_player_state SET revision=revision+1 WHERE id=1; END;

CREATE TRIGGER IF NOT EXISTS player_axis_match_kda_UPDATE AFTER UPDATE ON axis_match_kda
        
        BEGIN UPDATE axis_player_state SET revision=revision+1 WHERE id=1; END;

CREATE TRIGGER IF NOT EXISTS player_axis_match_kda_DELETE AFTER DELETE ON axis_match_kda
        
        BEGIN UPDATE axis_player_state SET revision=revision+1 WHERE id=1; END;

CREATE TRIGGER IF NOT EXISTS player_axis_archive_matches_INSERT AFTER INSERT ON axis_archive_matches
        
        BEGIN UPDATE axis_player_state SET revision=revision+1 WHERE id=1; END;

CREATE TRIGGER IF NOT EXISTS player_axis_archive_matches_UPDATE AFTER UPDATE ON axis_archive_matches
        
        BEGIN UPDATE axis_player_state SET revision=revision+1 WHERE id=1; END;

CREATE TRIGGER IF NOT EXISTS player_axis_archive_matches_DELETE AFTER DELETE ON axis_archive_matches
        
        BEGIN UPDATE axis_player_state SET revision=revision+1 WHERE id=1; END;

CREATE TRIGGER IF NOT EXISTS player_axis_league_profiles_INSERT AFTER INSERT ON axis_league_profiles
        
        BEGIN UPDATE axis_player_state SET revision=revision+1 WHERE id=1; END;

CREATE TRIGGER IF NOT EXISTS player_axis_league_profiles_UPDATE AFTER UPDATE ON axis_league_profiles
        
        BEGIN UPDATE axis_player_state SET revision=revision+1 WHERE id=1; END;

CREATE TRIGGER IF NOT EXISTS player_axis_league_profiles_DELETE AFTER DELETE ON axis_league_profiles
        
        BEGIN UPDATE axis_player_state SET revision=revision+1 WHERE id=1; END;

CREATE TRIGGER IF NOT EXISTS player_axis_league_snapshot_INSERT AFTER INSERT ON axis_league_snapshot
        
        BEGIN UPDATE axis_player_state SET revision=revision+1 WHERE id=1; END;

CREATE TRIGGER IF NOT EXISTS player_axis_league_snapshot_UPDATE AFTER UPDATE OF payload ON axis_league_snapshot
        WHEN NEW.payload IS NOT OLD.payload
        BEGIN UPDATE axis_player_state SET revision=revision+1 WHERE id=1; END;

CREATE TRIGGER IF NOT EXISTS player_axis_league_snapshot_DELETE AFTER DELETE ON axis_league_snapshot
        
        BEGIN UPDATE axis_player_state SET revision=revision+1 WHERE id=1; END;

CREATE TABLE IF NOT EXISTS axis_match_participants (
    match_number INTEGER NOT NULL, discord_id TEXT NOT NULL, team_index INTEGER NOT NULL,
    PRIMARY KEY(match_number,discord_id)
  );
  CREATE INDEX IF NOT EXISTS axis_participant_player ON axis_match_participants(discord_id,match_number DESC);
  CREATE INDEX IF NOT EXISTS axis_kda_player ON axis_match_kda(discord_id,match_number);
  CREATE TABLE IF NOT EXISTS axis_participant_migration (id INTEGER PRIMARY KEY CHECK(id=1), ready INTEGER NOT NULL DEFAULT 0);
  INSERT OR IGNORE INTO axis_participant_migration(id) VALUES(1);
  CREATE TRIGGER IF NOT EXISTS axis_participant_insert AFTER INSERT ON axis_archive_matches BEGIN
    INSERT OR IGNORE INTO axis_match_participants SELECT NEW.number,json_extract(player.value,'$.id'),CAST(team.key AS INTEGER)
      FROM json_each(NEW.payload,'$.teams') team,json_each(team.value,'$.players') player;
  END;
  CREATE TRIGGER IF NOT EXISTS axis_participant_update AFTER UPDATE ON axis_archive_matches BEGIN
    DELETE FROM axis_match_participants WHERE match_number=OLD.number;
    INSERT OR IGNORE INTO axis_match_participants SELECT NEW.number,json_extract(player.value,'$.id'),CAST(team.key AS INTEGER)
      FROM json_each(NEW.payload,'$.teams') team,json_each(team.value,'$.players') player;
  END;
  CREATE TRIGGER IF NOT EXISTS axis_participant_delete AFTER DELETE ON axis_archive_matches BEGIN
    DELETE FROM axis_match_participants WHERE match_number=OLD.number;
  END;

-- Cold equivalent to preparePlayerProfiles on an empty archive only.
UPDATE axis_participant_migration SET ready=1 WHERE id=1 AND ready=0;
UPDATE axis_archive_seasons SET payload='[{"id":"current","startsAt":1792105140000,"endsAt":null,"firstMatch":1,"inferred":false,"current":true,"matches":0}]' WHERE id=1 AND payload IS NULL AND version=1;
