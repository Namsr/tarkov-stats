CREATE TABLE IF NOT EXISTS progression_population_generations (
  mode TEXT NOT NULL,
  cycle_id TEXT NOT NULL,
  generation INTEGER NOT NULL,
  generated_at INTEGER NOT NULL,
  payload TEXT NOT NULL,
  PRIMARY KEY (mode, cycle_id, generation)
);
CREATE TABLE IF NOT EXISTS progression_population_current (
  mode TEXT NOT NULL,
  cycle_id TEXT NOT NULL,
  generation INTEGER NOT NULL,
  generated_at INTEGER NOT NULL,
  PRIMARY KEY (mode, cycle_id)
);
CREATE TABLE IF NOT EXISTS progression_population_chunks (
  mode TEXT NOT NULL,
  cycle_id TEXT NOT NULL,
  generation INTEGER NOT NULL,
  chunk_index INTEGER NOT NULL,
  payload TEXT NOT NULL,
  PRIMARY KEY (mode, cycle_id, generation, chunk_index)
);
