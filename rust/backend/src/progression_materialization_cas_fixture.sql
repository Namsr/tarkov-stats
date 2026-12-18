INSERT INTO progression_materializations
          (mode, cycle_id, generation, materialized_at, score_version) VALUES (?, ?, ?, ?, ?)
          ON CONFLICT(mode, cycle_id) DO UPDATE SET generation = excluded.generation,
            materialized_at = excluded.materialized_at, score_version = excluded.score_version
          WHERE progression_materializations.generation = ? RETURNING generation;
