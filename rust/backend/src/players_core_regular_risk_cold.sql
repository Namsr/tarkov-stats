-- Exact cold Regular risk storage from the legacy opener. No warm repair.
CREATE TABLE achievement_baseline_publications (
  mode TEXT PRIMARY KEY CHECK (mode IN ('regular', 'pve')),
  generation INTEGER NOT NULL,
  generated_at INTEGER NOT NULL,
  total INTEGER NOT NULL,
  achievements_json TEXT NOT NULL
);

CREATE TABLE regular_risk_achievement_owners (
  aid INTEGER NOT NULL, ach_id TEXT NOT NULL, hours REAL NOT NULL,
  PRIMARY KEY (aid, ach_id)
);

CREATE TABLE regular_risk_owner_revisions (
        ach_id TEXT PRIMARY KEY NOT NULL, revision INTEGER NOT NULL
      ) WITHOUT ROWID;

CREATE TABLE regular_risk_reference_state (
  id INTEGER PRIMARY KEY CHECK (id = 1), generated_at INTEGER NOT NULL, total INTEGER NOT NULL
);

CREATE TABLE risk_population_revisions(scope TEXT PRIMARY KEY, revision INTEGER NOT NULL);

CREATE INDEX idx_players_risk_identity ON players(aid);

CREATE INDEX idx_regular_risk_achievement_hours
  ON regular_risk_achievement_owners(ach_id, hours, aid);

CREATE TRIGGER risk_owner_revisions_excluded_players_delete
AFTER DELETE ON excluded_players

BEGIN
  INSERT INTO regular_risk_owner_revisions(ach_id, revision) SELECT DISTINCT ach_id, 1 FROM regular_risk_achievement_owners WHERE aid IN (OLD.aid)
    ON CONFLICT(ach_id) DO UPDATE SET revision = revision + 1;
END;

CREATE TRIGGER risk_owner_revisions_excluded_players_insert
AFTER INSERT ON excluded_players

BEGIN
  INSERT INTO regular_risk_owner_revisions(ach_id, revision) SELECT DISTINCT ach_id, 1 FROM regular_risk_achievement_owners WHERE aid IN (NEW.aid)
    ON CONFLICT(ach_id) DO UPDATE SET revision = revision + 1;
END;

CREATE TRIGGER risk_owner_revisions_excluded_players_update
AFTER UPDATE ON excluded_players
WHEN OLD.aid IS NOT NEW.aid
BEGIN
  INSERT INTO regular_risk_owner_revisions(ach_id, revision) SELECT DISTINCT ach_id, 1 FROM regular_risk_achievement_owners WHERE aid IN (OLD.aid, NEW.aid)
    ON CONFLICT(ach_id) DO UPDATE SET revision = revision + 1;
END;

CREATE TRIGGER risk_owner_revisions_players_delete
AFTER DELETE ON players

BEGIN
  INSERT INTO regular_risk_owner_revisions(ach_id, revision) SELECT DISTINCT ach_id, 1 FROM regular_risk_achievement_owners WHERE aid IN (OLD.aid)
    ON CONFLICT(ach_id) DO UPDATE SET revision = revision + 1;
END;

CREATE TRIGGER risk_owner_revisions_players_insert
AFTER INSERT ON players

BEGIN
  INSERT INTO regular_risk_owner_revisions(ach_id, revision) SELECT DISTINCT ach_id, 1 FROM regular_risk_achievement_owners WHERE aid IN (NEW.aid)
    ON CONFLICT(ach_id) DO UPDATE SET revision = revision + 1;
END;

CREATE TRIGGER risk_owner_revisions_players_update
AFTER UPDATE ON players
WHEN OLD.aid IS NOT NEW.aid
BEGIN
  INSERT INTO regular_risk_owner_revisions(ach_id, revision) SELECT DISTINCT ach_id, 1 FROM regular_risk_achievement_owners WHERE aid IN (OLD.aid, NEW.aid)
    ON CONFLICT(ach_id) DO UPDATE SET revision = revision + 1;
END;

CREATE TRIGGER risk_owner_revisions_regular_risk_achievement_owners_delete
AFTER DELETE ON regular_risk_achievement_owners

BEGIN
  INSERT INTO regular_risk_owner_revisions(ach_id, revision) SELECT OLD.ach_id, 1 WHERE 1
    ON CONFLICT(ach_id) DO UPDATE SET revision = revision + 1;
END;

CREATE TRIGGER risk_owner_revisions_regular_risk_achievement_owners_insert
AFTER INSERT ON regular_risk_achievement_owners

BEGIN
  INSERT INTO regular_risk_owner_revisions(ach_id, revision) SELECT NEW.ach_id, 1 WHERE 1
    ON CONFLICT(ach_id) DO UPDATE SET revision = revision + 1;
END;

CREATE TRIGGER risk_owner_revisions_regular_risk_achievement_owners_update
AFTER UPDATE ON regular_risk_achievement_owners
WHEN OLD.aid IS NOT NEW.aid OR OLD.ach_id IS NOT NEW.ach_id OR OLD.hours IS NOT NEW.hours
BEGIN
  INSERT INTO regular_risk_owner_revisions(ach_id, revision) SELECT OLD.ach_id, 1 WHERE 1 UNION ALL SELECT NEW.ach_id, 1 WHERE OLD.ach_id IS NOT NEW.ach_id
    ON CONFLICT(ach_id) DO UPDATE SET revision = revision + 1;
END;

CREATE TRIGGER risk_regular_excluded_players_delete
AFTER DELETE ON excluded_players

BEGIN
  UPDATE risk_population_revisions SET revision = revision + 1 WHERE scope = 'regular';
END;

CREATE TRIGGER risk_regular_excluded_players_insert
AFTER INSERT ON excluded_players

BEGIN
  UPDATE risk_population_revisions SET revision = revision + 1 WHERE scope = 'regular';
END;

CREATE TRIGGER risk_regular_excluded_players_update
AFTER UPDATE ON excluded_players
WHEN (OLD.aid IS NOT NEW.aid)
BEGIN
  UPDATE risk_population_revisions SET revision = revision + 1 WHERE scope = 'regular';
END;

CREATE TRIGGER risk_regular_players_delete
AFTER DELETE ON players

BEGIN
  UPDATE risk_population_revisions SET revision = revision + 1 WHERE scope = 'regular';
END;

CREATE TRIGGER risk_regular_players_insert
AFTER INSERT ON players

BEGIN
  UPDATE risk_population_revisions SET revision = revision + 1 WHERE scope = 'regular';
END;

CREATE TRIGGER risk_regular_players_update
AFTER UPDATE ON players
WHEN (OLD.aid IS NOT NEW.aid)
BEGIN
  UPDATE risk_population_revisions SET revision = revision + 1 WHERE scope = 'regular';
END;

CREATE TRIGGER risk_regular_regular_risk_achievement_owners_delete
AFTER DELETE ON regular_risk_achievement_owners

BEGIN
  UPDATE risk_population_revisions SET revision = revision + 1 WHERE scope = 'regular';
END;

CREATE TRIGGER risk_regular_regular_risk_achievement_owners_insert
AFTER INSERT ON regular_risk_achievement_owners

BEGIN
  UPDATE risk_population_revisions SET revision = revision + 1 WHERE scope = 'regular';
END;

CREATE TRIGGER risk_regular_regular_risk_achievement_owners_update
AFTER UPDATE ON regular_risk_achievement_owners
WHEN (OLD.aid IS NOT NEW.aid OR OLD.ach_id IS NOT NEW.ach_id OR OLD.hours IS NOT NEW.hours)
BEGIN
  UPDATE risk_population_revisions SET revision = revision + 1 WHERE scope = 'regular';
END;

INSERT INTO risk_population_revisions(scope,revision) VALUES ('regular',1);
