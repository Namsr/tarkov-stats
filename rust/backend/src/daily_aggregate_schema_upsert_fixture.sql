INSERT INTO daily_aggregates SELECT * FROM progression_aggregate_stage WHERE true
      ON CONFLICT (mode, cycle_id, local_date, kind, dimension, bucket_min) DO UPDATE SET
        bucket_max = excluded.bucket_max, mean = excluded.mean, p25 = excluded.p25, p75 = excluded.p75, n = excluded.n,
        confidence = excluded.confidence, freshness_at = excluded.freshness_at, score_version = excluded.score_version
      WHERE (daily_aggregates.bucket_max, daily_aggregates.mean, daily_aggregates.p25, daily_aggregates.p75, daily_aggregates.n,
        daily_aggregates.confidence, daily_aggregates.freshness_at, daily_aggregates.score_version)
        IS NOT (excluded.bucket_max, excluded.mean, excluded.p25, excluded.p75, excluded.n, excluded.confidence,
        excluded.freshness_at, excluded.score_version);
